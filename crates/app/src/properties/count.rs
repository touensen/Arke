// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Counting the space under the items, on a background thread: from the search index, the
//! drive's file table or a walk, with the progress reports cut down to what the window draws.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_core::dirsize::{self, Space, Usage};

use super::{Counting, Msg, Row, on_disk_of};
use crate::explorer::Services;
use crate::shell::FileDetails;

/// Longest wait between two updates of a folder size that is still being counted.
const PROGRESS_EVERY: Duration = Duration::from_millis(120);

/// The faster ways to count a folder than walking it.
pub(super) struct Fast<'a> {
    /// The search index, when it follows the folder's drive live: one pass in memory.
    pub(super) index: Option<&'a arke_core::index_service::IndexSet>,
    /// The index service, which reads a drive's whole file table ($MFT) in seconds, as WizTree
    /// does (admin rights, which it has as a service).
    pub(super) table: Option<&'a dyn arke_core::journal::Journal>,
    /// How long that took before, per drive (`C:\`), with what this window has learned since.
    pub(super) table_times:
        &'a parking_lot::Mutex<std::collections::BTreeMap<String, crate::settings::TableTime>>,
    /// The profiles the service lists without contents (for the index and the file table).
    pub(super) profiles: Option<&'a dirsize::Profiles>,
    /// Whether a drive is a spinning disk (`platform::sys::drive_seeks`), where two reads at once slow each
    /// other down.
    pub(super) seeks: fn(&Path) -> bool,
}

/// The index service, when it is installed, for reading drives' file tables.
pub(super) fn table_reader() -> Option<Arc<dyn arke_core::journal::Journal>> {
    if cfg!(test) || !crate::platform::sys::search_service_installed() {
        return None;
    }
    Some(Arc::new(crate::platform::sys::SearchServiceJournal::new()))
}

/// Whose profile folders the index service lists without contents. None in tests, which don't
/// depend on the machine's profiles.
pub(super) fn service_profiles() -> Option<dirsize::Profiles> {
    if cfg!(test) {
        return None;
    }
    crate::platform::sys::search_service_profiles()
}

/// Whether the drive's file table can count `dir`: not inside a folder its listing doesn't go
/// into (hidden system folders such as `C:\Windows\Installer`, the recycle bin), through a link
/// (a junction, a mount point: not in the listing) or in another user's profile. Otherwise the
/// table is neither asked (a whole read for nothing) nor handed over to. A stat per folder on the
/// way, only when the table would start.
fn table_can_count(
    fs: &dyn arke_core::fs::Fs,
    root: &Path,
    dir: &Path,
    profiles: Option<&dirsize::Profiles>,
) -> bool {
    if profiles.is_some_and(|p| p.hidden(dir)) {
        return false;
    }
    let mut path = root.to_path_buf();
    dir.components().skip(2).all(|part| {
        path.push(part);
        fs.stat(&path)
            .is_ok_and(|entry| arke_core::index::descends_into(&entry))
    })
}

/// The count from the file table, else from `walk` when the table can't give one (not NTFS, an
/// older service, the folder isn't in it, a bug in the read). `None` when cancelled.
fn table_else_walk(
    read: impl FnOnce() -> std::io::Result<Space>,
    walk: impl FnOnce() -> Option<Space>,
) -> Option<Space> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)) {
        Ok(Ok(space)) => Some(space),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => None,
        Ok(Err(_)) => walk(),
        Err(_) => {
            log::warn!("properties: the file table read panicked");
            walk()
        }
    }
}

/// `C:\` for anything on drive C.
fn drive_root(path: &Path) -> Option<PathBuf> {
    let root: PathBuf = path.components().take(2).collect();
    (root.components().count() == 2 && root.to_string_lossy().ends_with('\\')).then_some(root)
}

/// Counts `dir`, reporting as it goes through `progress`:
/// - from the index when it follows the drive live;
/// - a drive itself from its file table (a whole drive in seconds instead of a minute or more);
/// - a folder by walking it, overtaken by a read of the file table once the walk has taken as long
///   as reading the table took on that drive before (or from the start when that isn't known yet).
///   Whichever is done first counts; the other stops at once. Nothing is a fixed time: a small
///   folder is walked in less than the table takes, a big one is not. A read stopped early still
///   tells that the table isn't worth starting before the walk's time, so small folders soon
///   stop starting it. A folder the table can't count (`table_can_count`) is only walked.
///
/// On a spinning disk the table counts alone, from the start: a walk there seeks for every folder,
/// and the two at once would slow each other down. Only what the table can't count is walked.
///
/// Logs which way the count was made and how long it took (info), so a report says it.
fn count_folder(
    fs: &dyn arke_core::fs::Fs,
    fast: &Fast,
    dir: &Path,
    cluster: u64,
    cancel: &AtomicBool,
    tx: &flume::Sender<Msg>,
    progress: &mut dyn FnMut(&Space),
) -> Option<Space> {
    count_folder_marked(fs, fast, dir, cluster, cancel, tx, progress).0
}

/// [`count_folder`], and whether its space on disk is only an estimate: counted from the search
/// index, which knows each file's size and nothing of what the file system stores for it, so a
/// compressed or sparse file counts as whole clusters of its full size ([`refine_on_disk`]).
fn count_folder_marked(
    fs: &dyn arke_core::fs::Fs,
    fast: &Fast,
    dir: &Path,
    cluster: u64,
    cancel: &AtomicBool,
    tx: &flume::Sender<Msg>,
    progress: &mut dyn FnMut(&Space),
) -> (Option<Space>, bool) {
    let began = Instant::now();
    let (space, how) = count_folder_by(fs, fast, dir, cluster, cancel, tx, progress);
    let estimated = how == INDEX;
    let ms = began.elapsed().as_millis();
    match &space {
        Some(space) => log::info!(
            "properties: counted {} from the {how} in {ms} ms: {} files, {} folders, {} bytes{}",
            dir.display(),
            space.usage.files,
            space.usage.folders,
            space.usage.bytes,
            if space.usage.partial { ", partial" } else { "" }
        ),
        None => log::info!(
            "properties: counting {} stopped after {ms} ms (the {how} was at it)",
            dir.display()
        ),
    }
    (space, estimated)
}

/// How a count from the search index is named in [`count_folder_by`].
const INDEX: &str = "search index";

/// The space on disk of `dir` as the file system has it, for a folder counted from the search
/// index: the file table's listing (its attributes say which files are compressed, sparse or
/// compressed by Windows, and only those are asked), else a walk (the same files). Quiet: the
/// numbers shown stay as they are until this is done. `None` when stopped or not counted.
fn refine_on_disk(
    fs: &dyn arke_core::fs::Fs,
    fast: &Fast,
    dir: &Path,
    cluster: u64,
    cancel: &AtomicBool,
    tx: &flume::Sender<Msg>,
) -> Option<u64> {
    let without_index = Fast {
        index: None,
        table: fast.table,
        table_times: fast.table_times,
        profiles: fast.profiles,
        seeks: fast.seeks,
    };
    count_folder(fs, &without_index, dir, cluster, cancel, tx, &mut |_| {})
        .filter(|space| !space.usage.partial)
        .map(|space| space.usage.on_disk)
}

/// `shown` with its space on disk made `before` less than it was counted as plus `after`, when
/// that changes it: the folder's index estimate swapped for the file system's number. Sizes,
/// counts and categories stay what the index said.
fn with_refined_on_disk(shown: &Usage, before: u64, after: u64) -> Option<Usage> {
    (before != after).then(|| Usage {
        on_disk: shown.on_disk.saturating_sub(before).saturating_add(after),
        ..*shown
    })
}

/// [`count_folder`], and which way it was counted (`"index"`, `"file table"`, `"walk"`, ...).
#[expect(
    clippy::too_many_lines,
    reason = "each way of counting, tried in order, read top to bottom"
)]
fn count_folder_by(
    fs: &dyn arke_core::fs::Fs,
    fast: &Fast,
    dir: &Path,
    cluster: u64,
    cancel: &AtomicBool,
    tx: &flume::Sender<Msg>,
    progress: &mut dyn FnMut(&Space),
) -> (Option<Space>, &'static str) {
    use crate::settings::TableTime;
    let (times, profiles) = (fast.table_times, fast.profiles);
    if let Some(space) = fast
        .index
        .and_then(|ix| ix.usage_below(dir, cluster, profiles, cancel, progress))
    {
        return (Some(space), INDEX);
    }
    let table = fast.table.zip(drive_root(dir));
    let Some((table, root)) = table else {
        return (dirsize::usage(fs, dir, cluster, cancel, progress), "walk");
    };
    let key = root.to_string_lossy().into_owned();
    // `since`: when the count began. A read stopped early took less than the table takes, and the
    // count was done first anyway: the table isn't worth starting before that time.
    let read_table = |stop: &AtomicBool, since: Instant| {
        let started = Instant::now();
        let result = dirsize::usage_from_listing(table, fs, dir, cluster, profiles, stop);
        let ms = |from: Instant| u64::try_from(from.elapsed().as_millis()).unwrap_or(u64::MAX);
        // Read to the end, also when for nothing (the folder isn't in it): the table's time.
        let read_all = result.as_ref().err().is_none_or(dirsize::listed_to_end);
        let stopped = matches!(&result, Err(e) if e.kind() == std::io::ErrorKind::Interrupted);
        let time = if read_all {
            Some(TableTime {
                ms: ms(started),
                done: true,
                other: serde_json::Map::new(),
            })
        } else if stopped {
            Some(TableTime {
                ms: ms(since),
                done: false,
                other: serde_json::Map::new(),
            })
        } else {
            None
        };
        if let Some(time) = time {
            TableTime::learn(&mut times.lock(), key.clone(), time.clone());
            let _ = tx.send(Msg::TableTime(key.clone(), time));
        }
        result
    };
    // The drive itself (the table has everything), or a spinning disk: there the table is one
    // sweep over the drive, a walk seeks for every folder, and the two at once slow each other
    // down. The table alone, a walk only when it can't count it.
    if dir == root || ((fast.seeks)(&root) && table_can_count(fs, &root, dir, profiles)) {
        let how = Cell::new("file table");
        let space = table_else_walk(
            || read_table(cancel, Instant::now()),
            || {
                how.set("walk, the file table could not count it");
                dirsize::usage(fs, dir, cluster, cancel, progress)
            },
        );
        return (space, how.get());
    }
    let overtake = times
        .lock()
        .get(&key)
        .map(|t| std::time::Duration::from_millis(t.ms));
    let stop_walk = AtomicBool::new(false);
    let stop_table = AtomicBool::new(false);
    let (done_tx, done_rx) = flume::bounded::<std::io::Result<Space>>(1);
    // Moved into the table's thread, so the channel closes when it ends whatever way (a panic).
    let mut done_tx = Some(done_tx);
    let started = Instant::now();
    std::thread::scope(|scope| {
        let mut asked = false;
        let mut reading = None;
        let mut from_table: Option<Space> = None;
        let walked = dirsize::usage(fs, dir, cluster, &stop_walk, &mut |so_far| {
            if cancel.load(Ordering::Relaxed) {
                stop_walk.store(true, Ordering::Relaxed);
                return;
            }
            if !asked && overtake.is_none_or(|after| started.elapsed() >= after) {
                asked = true;
                if table_can_count(fs, &root, dir, profiles)
                    && let Some(done_tx) = done_tx.take()
                {
                    let (read_table, stop_table) = (&read_table, &stop_table);
                    reading = Some(scope.spawn(move || {
                        let _ = done_tx.send(read_table(stop_table, started));
                    }));
                }
            }
            // The table can't count it (or its thread failed): the walk just goes on.
            if let Ok(Ok(space)) = done_rx.try_recv() {
                from_table = Some(space);
                stop_walk.store(true, Ordering::Relaxed);
                return;
            }
            progress(so_far);
        });
        stop_table.store(true, Ordering::Relaxed);
        // Joined here so a panic in the table's thread doesn't take the count down with it.
        if let Some(reading) = reading
            && reading.join().is_err()
        {
            log::warn!("properties: the file table read panicked");
        }
        if cancel.load(Ordering::Relaxed) {
            return (None, "walk");
        }
        match walked {
            Some(space) => (Some(space), "walk"),
            None => (from_table, "file table, started after the walk had"),
        }
    })
}

/// Lets a report through at most once per `every`: a count reports far more often than the window
/// needs to draw, and every report is a copy of everything counted so far.
struct Throttle {
    every: Duration,
    last: Option<Instant>,
}

impl Throttle {
    const fn new(every: Duration) -> Self {
        Self { every, last: None }
    }

    /// Whether a report at `now` goes through (the first one always does).
    fn ready(&mut self, now: Instant) -> bool {
        let due = self
            .last
            .is_none_or(|at| now.saturating_duration_since(at) >= self.every);
        if due {
            self.last = Some(now);
        }
        due
    }
}

/// What a window handles of a batch of messages: of several counts (or checksum percents) only
/// the last one, which holds all the earlier ones had. Everything else stays, in order.
pub(super) fn coalesce(batch: Vec<Msg>) -> Vec<Msg> {
    let last_space = batch.iter().rposition(|m| matches!(m, Msg::Space(..)));
    let last_hash = batch.iter().rposition(|m| matches!(m, Msg::Hash(_)));
    batch
        .into_iter()
        .enumerate()
        .filter(|(i, msg)| match msg {
            Msg::Space(..) => Some(*i) == last_space,
            Msg::Hash(_) => Some(*i) == last_hash,
            _ => true,
        })
        .map(|(_, msg)| msg)
        .collect()
}

/// Counts the files and folders under the items and reports as it goes. Background thread.
pub(super) fn count_space(
    services: &Services,
    fast: &Fast,
    rows: &[Row],
    details: FileDetails,
    cluster: u64,
    cancel: &AtomicBool,
    tx: &flume::Sender<Msg>,
) {
    let single = rows.len() == 1;
    // Files in the selection itself are known from the listing.
    let mut base = Usage::default();
    for row in rows.iter().filter(|r| !r.entry.is_dir_like()) {
        let before = base.on_disk;
        // The folder it is in: a compressed file takes what the file system stores for it.
        let dir = row
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new(""));
        dirsize::count_file_in(&mut base, &row.entry, dir, cluster);
        if single {
            base.on_disk = before + on_disk_of(&row.entry, details, cluster);
        }
    }
    let mut done = Space {
        usage: base,
        children: Vec::new(),
    };
    let mut throttle = Throttle::new(PROGRESS_EVERY);
    // Folders counted from the search index, with the space on disk it estimated for each.
    let mut from_index: Vec<(PathBuf, u64)> = Vec::new();
    for row in rows.iter().filter(|r| r.entry.is_dir_like()) {
        let before = done.clone();
        let (walked, estimated) = count_folder_marked(
            &*services.fs,
            fast,
            &row.path,
            cluster,
            cancel,
            tx,
            &mut |so_far| {
                if throttle.ready(Instant::now()) {
                    let mut shown = before.clone();
                    shown.usage += so_far.usage;
                    if single {
                        shown.children.clone_from(&so_far.children);
                    } else {
                        shown.children.push((row.path.clone(), so_far.usage.bytes));
                    }
                    let _ = tx.send(Msg::Space(shown, Counting::Running));
                }
            },
        );
        match walked {
            Some(space) => {
                if estimated && space.usage.files > 0 {
                    from_index.push((row.path.clone(), space.usage.on_disk));
                }
                done.usage += space.usage;
                if single {
                    done.children = space.children;
                } else {
                    done.children.push((row.path.clone(), space.usage.bytes));
                }
            }
            // Stopped: the window already knows.
            None => return,
        }
    }
    // What the index said is shown at once; its space on disk is the cluster estimate.
    let _ = tx.send(Msg::Space(done.clone(), Counting::Done));
    // Then the file system's number replaces it, when it differs (compressed or sparse files).
    // Nothing changes on screen otherwise.
    for (path, estimate) in from_index {
        let Some(real) = refine_on_disk(&*services.fs, fast, &path, cluster, cancel, tx) else {
            continue;
        };
        if let Some(better) = with_refined_on_disk(&done.usage, estimate, real) {
            done.usage = better;
            let _ = tx.send(Msg::Space(done.clone(), Counting::Done));
        }
    }
}

#[cfg(test)]
mod count_folder_tests {
    use super::*;
    use crate::properties::HashState;
    use crate::settings::TableTime;
    use arke_core::entry::{Entry, EntryKind};
    use arke_core::fake::FakeFs;
    use arke_core::journal::{
        Cursor, FakeJournal, Journal, JournalCallback, LISTED_ROOT, ListSink, Listed,
    };
    use std::collections::BTreeMap;
    use std::time::Duration;

    /// A file table that takes `wait` before its first batch, asking the sink meanwhile whether
    /// to go on, as the service's client does.
    struct Slow {
        inner: Arc<FakeJournal>,
        wait: Duration,
    }

    impl Journal for Slow {
        fn cursor(&self, root: &Path) -> Option<Cursor> {
            self.inner.cursor(root)
        }
        fn follow(
            &self,
            root: &Path,
            from: Cursor,
            on_event: JournalCallback,
        ) -> std::io::Result<Box<dyn Send>> {
            self.inner.follow(root, from, on_event)
        }
        fn list(&self, root: &Path, sink: ListSink) -> std::io::Result<()> {
            let started = Instant::now();
            while started.elapsed() < self.wait {
                if !sink(Vec::new()) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            self.inner.list(root, sink)
        }
    }

    /// C:\w holds a.txt (100 bytes) and an empty folder; the file table also has big.bin (a
    /// million), so a count tells which way it was made. C:\x is on the disk but not in the
    /// table.
    fn setup() -> (Arc<FakeFs>, Arc<FakeJournal>) {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\",
            vec![
                Entry::new("w", EntryKind::Dir, 0, None, 0x10),
                Entry::new("x", EntryKind::Dir, 0, None, 0x10),
            ],
        );
        fs.insert_dir(
            r"C:\w",
            vec![
                Entry::new("a.txt", EntryKind::File, 100, None, 0x20),
                Entry::new("sub", EntryKind::Dir, 0, None, 0x10),
            ],
        );
        fs.insert_dir(r"C:\w\sub", vec![]);
        fs.insert_dir(
            r"C:\x",
            vec![
                Entry::new("b.txt", EntryKind::File, 7, None, 0x20),
                Entry::new("sub", EntryKind::Dir, 0, None, 0x10),
            ],
        );
        fs.insert_dir(r"C:\x\sub", vec![]);
        let item = |parent, name: &str, dir: bool, size| Listed {
            parent,
            name: name.into(),
            attributes: if dir { 0x10 } else { 0x20 },
            size,
            mtime: 0,
            link: false,
        };
        let journal = FakeJournal::new(1);
        journal.set_listing(
            r"C:\",
            vec![
                item(LISTED_ROOT, "w", true, 0),
                item(0, "a.txt", false, 100),
                item(0, "big.bin", false, 1_000_000),
                item(0, "sub", true, 0),
            ],
        );
        (fs, journal)
    }

    /// Counts `dir` with what is known in `times` (and learned on the way, as in one window).
    fn count_with(
        fs: &FakeFs,
        table: &dyn Journal,
        times: &parking_lot::Mutex<BTreeMap<String, TableTime>>,
        seeks: fn(&Path) -> bool,
        dir: &str,
    ) -> (u64, Vec<TableTime>) {
        let fast = Fast {
            index: None,
            table: Some(table),
            table_times: times,
            profiles: None,
            seeks,
        };
        let (tx, rx) = flume::unbounded();
        let cancel = AtomicBool::new(false);
        let space = count_folder(fs, &fast, Path::new(dir), 4096, &cancel, &tx, &mut |_| {})
            .expect("counted");
        drop(tx);
        let learned = rx
            .iter()
            .filter_map(|m| match m {
                Msg::TableTime(_, t) => Some(t),
                _ => None,
            })
            .collect();
        (space.usage.bytes, learned)
    }

    fn count(
        fs: &FakeFs,
        table: &dyn Journal,
        times: &BTreeMap<String, TableTime>,
        seeks: fn(&Path) -> bool,
        dir: &str,
    ) -> (u64, Vec<TableTime>) {
        count_with(
            fs,
            table,
            &parking_lot::Mutex::new(times.clone()),
            seeks,
            dir,
        )
    }

    /// #1995: a folder counted from the search index shows its estimate at once (whole clusters of
    /// each file's size); the file system's number replaces only the space on disk, and only when
    /// it differs.
    #[test]
    fn the_index_estimate_of_the_space_on_disk_is_swapped_for_the_real_one() {
        let shown = Usage {
            bytes: 13_600_000,
            on_disk: 13_926_400 + 4096,
            files: 201,
            ..Usage::default()
        };
        // 200 compressed files stored in 2,457,600 bytes took 13,926,400 as estimated; one more
        // file elsewhere in the selection (4096) isn't part of it.
        let better = with_refined_on_disk(&shown, 13_926_400, 2_457_600).unwrap();
        assert_eq!(better.on_disk, 2_457_600 + 4096);
        assert_eq!((better.bytes, better.files), (13_600_000, 201));
        assert!(
            with_refined_on_disk(&shown, 13_926_400, 13_926_400).is_none(),
            "nothing changes on screen when the estimate was right"
        );
    }

    /// The refinement counts without the index, quietly, and keeps the file system's number.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn the_refinement_counts_the_folder_without_the_index() {
        let (fs, journal) = setup();
        let times = parking_lot::Mutex::new(BTreeMap::new());
        let fast = Fast {
            index: None,
            table: Some(&*journal),
            table_times: &times,
            profiles: None,
            seeks: ssd,
        };
        let (tx, _rx) = flume::unbounded();
        let cancel = AtomicBool::new(false);
        let real = refine_on_disk(&*fs, &fast, Path::new(r"C:\x"), 4096, &cancel, &tx);
        // b.txt (7 bytes) takes a cluster.
        assert_eq!(real, Some(4096));
    }

    /// A file table whose read panics, as a bug in it would.
    struct Crashing;

    impl Journal for Crashing {
        fn cursor(&self, _: &Path) -> Option<Cursor> {
            None
        }
        fn follow(
            &self,
            _: &Path,
            _: Cursor,
            _: JournalCallback,
        ) -> std::io::Result<Box<dyn Send>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
        fn list(&self, _: &Path, _: ListSink) -> std::io::Result<()> {
            panic!("simulated bug in the file table read");
        }
    }

    const fn ssd(_: &Path) -> bool {
        false
    }

    const fn hdd(_: &Path) -> bool {
        true
    }

    fn known(ms: u64, done: bool) -> BTreeMap<String, TableTime> {
        BTreeMap::from([(
            r"C:\".to_owned(),
            TableTime {
                ms,
                done,
                other: serde_json::Map::new(),
            },
        )])
    }

    /// A drive is counted from its file table, and how long that took is remembered.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_drive_comes_from_the_file_table() {
        let (fs, journal) = setup();
        let (bytes, learned) = count(&fs, &*journal, &BTreeMap::new(), ssd, r"C:\");
        assert_eq!(bytes, 1_000_100);
        assert_eq!(journal.list_calls(), 1);
        assert!(matches!(learned[..], [TableTime { done: true, .. }]));
    }

    /// A folder walked in less time than the table takes on that drive never starts the table.
    #[test]
    fn a_quick_walk_leaves_the_table_alone() {
        let (fs, journal) = setup();
        let (bytes, learned) = count(&fs, &*journal, &known(60_000, true), ssd, r"C:\w");
        assert_eq!(bytes, 100);
        assert_eq!(journal.list_calls(), 0);
        assert!(learned.is_empty());
    }

    /// Not known yet: the table starts with the walk. The walk is done first: its count shows at
    /// once (the table stops instead of being waited for), and the table is known to take at
    /// least that long.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn the_walk_does_not_wait_for_the_table_it_beat() {
        let (fs, journal) = setup();
        let slow = Slow {
            inner: journal,
            wait: Duration::from_secs(5),
        };
        let started = Instant::now();
        let (bytes, learned) = count(&fs, &slow, &BTreeMap::new(), ssd, r"C:\w");
        assert_eq!(bytes, 100);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(
            matches!(learned[..], [TableTime { done: false, .. }]),
            "{learned:?}"
        );
    }

    /// A read stopped because the walk was done first tells that the table isn't worth starting
    /// before the walk's whole time, not just the part the table ran: the next count of the same
    /// folder doesn't start it again.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_stopped_read_learns_the_whole_walk() {
        let (fs, journal) = setup();
        fs.set_delay(r"C:\w", Duration::from_millis(60));
        fs.set_delay(r"C:\w\sub", Duration::from_millis(60));
        let slow = Slow {
            inner: journal,
            wait: Duration::from_secs(5),
        };
        // The table starts after the first folder (60 ms), the walk ends after the second.
        let (bytes, learned) = count(&fs, &slow, &known(1, false), ssd, r"C:\w");
        assert_eq!(bytes, 100);
        assert!(
            matches!(learned[..], [TableTime { ms, done: false, .. }] if ms >= 120),
            "{learned:?}"
        );
    }

    /// What one folder teaches is used by the next in the same window: the times the window
    /// counts with have the drive's time as soon as it is read.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn folders_in_one_window_share_what_they_learn() {
        let (fs, journal) = setup();
        let times = parking_lot::Mutex::new(BTreeMap::new());
        let (_, learned) = count_with(&fs, &*journal, &times, ssd, r"C:\");
        assert!(matches!(learned[..], [TableTime { done: true, .. }]));
        assert!(
            times.lock().get(r"C:\").is_some_and(|t| t.done),
            "the next folder starts with it"
        );
    }

    /// On a spinning disk the table goes first and hasn't the folder: it is walked, each folder
    /// listed once, and the read still tells how long the table takes.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_walk_handed_over_for_nothing_goes_on() {
        let (fs, journal) = setup();
        let (bytes, learned) = count(&fs, &*journal, &known(0, true), hdd, r"C:\x");
        assert_eq!(bytes, 7, "walked");
        assert_eq!(fs.read_dir_calls(), 2, "C:\\x and its folder, once each");
        assert_eq!(journal.list_calls(), 1);
        assert!(
            matches!(learned[..], [TableTime { done: true, .. }]),
            "{learned:?}"
        );
    }

    /// A folder the table can't count (inside a hidden system folder, through a junction) is
    /// only walked: the table is never read for it.
    #[test]
    fn folders_the_table_cannot_count_are_only_walked() {
        let (fs, journal) = setup();
        fs.insert_dir(
            r"C:\",
            vec![
                Entry::new("sys", EntryKind::Dir, 0, None, 0x10 | 0x2 | 0x4),
                Entry::new(
                    "jl",
                    EntryKind::Link { is_dir: true },
                    0,
                    None,
                    0x10 | 0x400,
                ),
            ],
        );
        fs.insert_dir(
            r"C:\sys",
            vec![Entry::new("i.msi", EntryKind::File, 30, None, 0x20)],
        );
        fs.insert_dir(
            r"C:\jl",
            vec![Entry::new("j.txt", EntryKind::File, 40, None, 0x20)],
        );
        for (dir, want) in [(r"C:\sys", 30), (r"C:\jl", 40)] {
            for seeks in [ssd, hdd] {
                let (bytes, learned) = count(&fs, &*journal, &known(0, true), seeks, dir);
                assert_eq!(bytes, want, "{dir}");
                assert!(learned.is_empty());
            }
        }
        assert_eq!(journal.list_calls(), 0);
    }

    /// A panic in the table's read doesn't stop the count: a walk handed over to it goes on.
    #[test]
    fn a_failing_table_read_leaves_the_walk() {
        let (fs, _) = setup();
        let (bytes, learned) = count(&fs, &Crashing, &known(0, true), hdd, r"C:\w");
        assert_eq!(bytes, 100);
        assert!(learned.is_empty());
    }

    /// On a spinning disk the table counts alone from the start, whatever is known about its
    /// time: nothing is walked (a walk there seeks for every folder).
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_spinning_disk_counts_from_the_table() {
        for times in [known(0, true), known(60_000, false), BTreeMap::new()] {
            let (fs, journal) = setup();
            let (bytes, _) = count(&fs, &*journal, &times, hdd, r"C:\w");
            assert_eq!(bytes, 1_000_000 + 100, "from the table");
            assert_eq!(fs.read_dir_calls(), 0, "nothing walked");
        }
    }

    fn space_of(bytes: u64) -> Space {
        Space {
            usage: Usage {
                bytes,
                ..Usage::default()
            },
            children: Vec::new(),
        }
    }

    /// A drive whose table fails is walked, from the first moment (not after a time-out).
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_drive_whose_table_fails_is_walked() {
        let (fs, _) = setup();
        let started = Instant::now();
        let (bytes, learned) = count(&fs, &Crashing, &BTreeMap::new(), ssd, r"C:\");
        assert_eq!(bytes, 107, "C:\\w and C:\\x, as the disk has them");
        assert!(learned.is_empty());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// Reports go through a few times a second, however often the count makes them.
    #[test]
    fn progress_is_let_through_a_few_times_a_second() {
        let t0 = Instant::now();
        let mut throttle = Throttle::new(Duration::from_millis(100));
        assert!(throttle.ready(t0), "the first one");
        assert!(!throttle.ready(t0 + Duration::from_millis(50)));
        assert!(!throttle.ready(t0 + Duration::from_millis(99)));
        assert!(throttle.ready(t0 + Duration::from_millis(100)));
        assert!(
            !throttle.ready(t0 + Duration::from_millis(150)),
            "from the last one let through"
        );
        let sent = (0..1000)
            .filter(|i| throttle.ready(t0 + Duration::from_millis(1000 + i)))
            .count();
        assert_eq!(sent, 10, "a thousand reports in a second");
        assert!(
            PROGRESS_EVERY >= Duration::from_millis(100),
            "ten a second at most"
        );
    }

    /// Of a pile of messages only the last count and the last checksum percent are handled; the
    /// rest stay, in order.
    #[test]
    fn a_pile_of_progress_is_handled_as_one() {
        let counted = |bytes, counting| Msg::Space(space_of(bytes), counting);
        let kept = coalesce(vec![
            counted(1, Counting::Running),
            Msg::TableTime(
                r"C:\".to_owned(),
                TableTime {
                    ms: 5,
                    done: true,
                    other: serde_json::Map::new(),
                },
            ),
            counted(2, Counting::Running),
            Msg::Hash(HashState::Running(10)),
            counted(3, Counting::Done),
            Msg::Hash(HashState::Done("ab".to_owned())),
            Msg::Action(Ok(())),
        ]);
        assert_eq!(kept.len(), 4);
        assert!(matches!(kept[0], Msg::TableTime(..)));
        assert!(
            matches!(&kept[1], Msg::Space(s, Counting::Done) if s.usage.bytes == 3),
            "the last count"
        );
        assert!(matches!(&kept[2], Msg::Hash(HashState::Done(_))));
        assert!(matches!(kept[3], Msg::Action(_)));
        assert!(coalesce(Vec::new()).is_empty());
    }

    /// A read to the end replaces what was known; a stopped one only raises a lower bound.
    #[test]
    fn table_times_keep_what_is_known_best() {
        let mut times = BTreeMap::new();
        let c = || r"C:\".to_owned();
        let at_least = |ms| TableTime {
            ms,
            done: false,
            other: serde_json::Map::new(),
        };
        let took = |ms| TableTime {
            ms,
            done: true,
            other: serde_json::Map::new(),
        };
        TableTime::learn(&mut times, c(), at_least(30));
        TableTime::learn(&mut times, c(), at_least(10));
        assert_eq!(times[r"C:\"], at_least(30));
        TableTime::learn(&mut times, c(), took(7000));
        TableTime::learn(&mut times, c(), at_least(9000));
        assert_eq!(times[r"C:\"], took(7000));
        TableTime::learn(&mut times, c(), took(5000));
        assert_eq!(times[r"C:\"], took(5000));
    }
}
