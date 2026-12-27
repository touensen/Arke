// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Fast Recycle Bin (on by default, can be turned off in settings; #9).
//!
//! Sending a big folder to the Recycle Bin through the Windows engine (`IFileOperation`, or the
//! older `SHFileOperation`, the same speed) first visits every file, and with real-time antivirus
//! each one is scanned: about 40 s for 20,000 small files. Yet on the same drive the bin only
//! needs the item renamed into `X:\$Recycle.Bin\<SID>\` plus a small `$I` record next to it,
//! which is what Windows writes too. This does exactly that, and only where it is safe:
//!
//! - A local fixed NTFS drive whose bin folder for this user already exists (Windows creates it
//!   with the right permissions on first use; until then the engine does the work).
//! - That folder is really this user's: not a link, at its own place, and owned by the user or
//!   Windows ([`own_bin`]), which matters on a PC several people use.
//! - The drive's bin is not set to delete right away, and this item fits in its maximum size on
//!   its own (Windows would otherwise ask), as does everything this delete puts there.
//! - No Group Policy turns the bin off or caps its size (the engine applies those).
//! - The `$I` records already in the bin are all version 2, the layout written here.
//! - The item is no link and nothing a sync client (OneDrive, Synology Drive, any Cloud Files
//!   provider) manages, and a folder holds no item whose content is in the cloud ([`kept_back`]):
//!   renaming such an item out of its sync root makes Windows download it first (#1213). The
//!   engine deletes those as File Explorer does, without downloading anything.
//! - The rename succeeds: a file in use inside the folder makes it fail, nothing has moved, and
//!   the item goes through the engine instead. A folder holding read-only items can be refused
//!   by the rename (seen on a CI runner: access denied moving it into the bin, while renaming it
//!   in place works), and then goes to the engine too.
//!
//! Everything else goes to the Windows engine. An item bigger than its drive's bin may hold at
//! all is the exception: Windows would delete it permanently (asking behind Arke's window, or not
//! at all without confirmations), so the caller keeps it and Arke asks instead. So are items that
//! fit one by one but not together. A delete of several items is told apart before any of them
//! moves ([`Limits::sort`]), so that a no leaves all of them (#1132); the sizes read for that are
//! the ones the move then uses. One item alone needs no sorting: the fast path has its size before
//! it moves it, and for what it leaves to the engine unmeasured [`Limits`] sums the size, stopping
//! as soon as it is past the limit. A bin that is merely full is
//! no reason: like Windows, the fast path makes room by deleting the oldest items for good
//! (`windows/bin_evict.rs`). The size is summed from directory listings only, so no file is opened
//! (and scanned). What the bin already holds is kept in memory (`windows/bin_usage.rs`). The `$I`
//! layout (version 2) was checked byte for byte against records Windows wrote (see the tests):
//!
//! | offset | size | value |
//! |---|---|---|
//! | 0 | 8 | version, 2 |
//! | 8 | 8 | size in bytes; a folder's is the sum of its files |
//! | 16 | 8 | deletion time, FILETIME (UTC) |
//! | 24 | 4 | length of the path in UTF-16 units, terminator included |
//! | 28 | .. | original full path, UTF-16, NUL-terminated |
//!
//! Item names are `$I` / `$R`, six random letters or digits, then the original extension.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::windows::bin_evict::{Evicted, Evictor, delete_for_good};
use crate::windows::bin_usage::{Stamp, Usage, tracker};

/// How long a delete waits at most for its drive's bin to be counted the first time
/// (`windows/bin_usage.rs`), and only while the count would be done by then; past that it goes
/// through Windows (#1163). Waiting is only worth it when the fast path saves more than this,
/// which it does for a folder of many files; a few files take Windows a fraction of a second.
/// Tests wait as long as before, so the live ones still find the fast path on a big bin.
const COUNT_PATIENCE: std::time::Duration = if cfg!(any(test, feature = "test-support")) {
    std::time::Duration::from_secs(600)
} else {
    std::time::Duration::from_secs(5)
};

/// The setting, mirrored for the file operation threads.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Follows the "fast recycle" setting: whether deletes to the Recycle Bin take Arke's own path.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Whether the "fast recycle" setting is on.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// What a sync client sets on the items it manages: `OFFLINE`, `RECALL_ON_OPEN`, `PINNED`
/// ("Always keep on this device"), `UNPINNED` (online-only) and `RECALL_ON_DATA_ACCESS` (reading
/// it downloads it). Unlike the reparse point, which Windows hides from a process it disguises
/// placeholders for (#319), these still show in a listing and in an item's own attributes: the
/// listing of the folder in #1213 counted the online-only file by them while every placeholder in
/// it listed as a plain file.
const CLOUD_ATTRIBUTES: u32 = 0x1000 | 0x4_0000 | 0x8_0000 | 0x10_0000 | 0x40_0000;

/// Why [`kept_back`] leaves an item to the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kept {
    /// A symlink, junction, or a placeholder whose reparse point shows.
    Link,
    /// Its attributes say a sync client manages it.
    Cloud,
    /// Its folder is in a sync root, where an item can be a placeholder that shows as a plain one.
    SyncRoot,
}

/// Whether an item with these `attributes` stays with the engine rather than being renamed into
/// the bin, and why. `in_sync_root` says whether its folder is in a sync root; it is asked only
/// when the attributes (already read) don't decide, so items outside the cloud cost one lookup per
/// folder at most.
///
/// Renaming a placeholder out of its sync root makes the cloud filter download it first: the
/// online-only file of #1213 went that way, and the rename then failed with "the cloud operation
/// was aborted" (error 393) before the engine deleted it. The engine knows the item is the sync
/// client's and deletes it as File Explorer does, without downloading.
fn kept_back(attributes: u32, in_sync_root: impl FnOnce() -> bool) -> Option<Kept> {
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        Some(Kept::Link)
    } else if attributes & CLOUD_ATTRIBUTES != 0 {
        Some(Kept::Cloud)
    } else if in_sync_root() {
        Some(Kept::SyncRoot)
    } else {
        None
    }
}

/// Whether the item at `path` (its `attributes`) stays with the engine ([`kept_back`]): logged,
/// and counted in `cloud` when a sync client's. `sync_roots` remembers per folder whether it is
/// in a sync root.
fn keeps_back(
    sync_roots: &mut std::collections::HashMap<PathBuf, bool>,
    cloud: &mut usize,
    path: &Path,
    attributes: u32,
) -> bool {
    let in_sync_root = || {
        path.parent().is_some_and(|dir| {
            *sync_roots
                .entry(dir.to_path_buf())
                .or_insert_with(|| crate::windows::cloud::in_sync_root(dir))
        })
    };
    let Some(why) = kept_back(attributes, in_sync_root) else {
        return false;
    };
    declined(|| format!("{}: {why:?}", path.display()));
    if why != Kept::Link {
        *cloud += 1;
    }
    true
}

/// Whether the item at `path` is a folder, and the bytes it takes in the bin: from `read` where it
/// was read before, else read now. `None` (logged) when it stays with the engine ([`keeps_back`]),
/// is gone or can't be measured ([`item_size`]).
fn measure(
    sync_roots: &mut std::collections::HashMap<PathBuf, bool>,
    cloud: &mut usize,
    path: &Path,
    read: Option<&Read>,
    stop: &dyn Fn() -> bool,
) -> Option<(bool, u64)> {
    if let Some(read) = read {
        if keeps_back(sync_roots, cloud, path, read.meta.file_attributes()) {
            return None;
        }
        return Some((read.meta.is_dir(), read.size?));
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        declined(|| format!("{}: metadata unreadable", path.display()));
        return None;
    };
    if keeps_back(sync_roots, cloud, path, meta.file_attributes()) {
        return None;
    }
    Some((meta.is_dir(), item_size(path, &meta, stop)?))
}

/// The bytes an item takes in the bin: a folder's whole tree. `None` (logged) for a folder that
/// can't be listed through, or that holds a cloud item (a sync root inside it), or once `stop`
/// says so (looked at per folder).
fn item_size(path: &Path, meta: &fs::Metadata, stop: &dyn Fn() -> bool) -> Option<u64> {
    if !meta.is_dir() {
        return Some(meta.len());
    }
    let size = tree_size(path, stop);
    if size.is_none() {
        declined(|| {
            format!(
                "{}: a folder inside can't be listed, or a cloud item is inside",
                path.display()
            )
        });
    }
    size
}

/// `$I` layout version written and accepted.
pub(crate) const VERSION: i64 = 2;
/// `$I` records looked at to check the bin's layout.
const PROBE_RECORDS: usize = 8;

/// Puts `path` in its drive's Recycle Bin directly. Returns where it went (the `$R` item), or
/// `None` when this path isn't eligible or anything failed before it moved, so the Windows
/// engine should handle it. One item as a batch of its own (Arke deletes through [`Batch`]).
#[cfg(test)]
pub(crate) fn recycle(path: &Path) -> Option<PathBuf> {
    let mut batch = Batch::default();
    let item = if let Outcome::Recycled(now) = batch.recycle(path, None) {
        Some(now)
    } else {
        None
    };
    batch.finish();
    item
}

/// What [`Batch::recycle`] did with an item.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// In the bin, as this `$R` item.
    Recycled(PathBuf),
    /// Bigger than the drive's bin may hold: Windows would delete it permanently. Not moved.
    TooBig,
    /// Not moved; the engine should take it, if [`Limits::take`] lets it. `size`: what it takes
    /// in the bin, when that was counted.
    Engine { size: Option<u64> },
}

impl Outcome {
    const UNMEASURED: Self = Self::Engine { size: None };
}

/// One delete of any number of items. What doesn't change from item to item is checked once:
/// Group Policy and the user for the batch; per drive the file system, the bin folder, its `$I`
/// layout and its settings. What the bin holds comes from memory ([`crate::windows::bin_usage`]):
/// `SHQueryRecycleBinW` lists the whole bin, which took tens of seconds per delete on a big one
/// (#379). It is only asked while this version of Windows hasn't been seen counting an item moved
/// to a bin ([`Counted`]). The bytes in the bin are then kept up to date locally.
///
/// When the bin is full, the item goes in first and older items are then deleted for good until
/// it fits, oldest first and never items of this batch, as Windows does ([`crate::windows::bin_evict`]).
///
/// What is left per item is creating its `$I` record and the rename; real-time antivirus sets
/// their cost (0.2 ms each with Defender, about 2 ms with another product, measured). Items go
/// one at a time: on 4 threads they were no faster with one and ten times slower with the other
/// (they all change the same bin folder).
#[derive(Default)]
pub(crate) struct Batch {
    /// This user's SID, if Group Policy leaves the bin to Arke; looked up when first needed.
    user: std::cell::OnceCell<Option<String>>,
    /// Per drive root; `None` for a drive whose bin stays with the engine.
    drives: std::collections::HashMap<PathBuf, Option<Drive>>,
    /// Items moved, and whether each was a folder, for Explorer's change notifications.
    moved: Vec<(PathBuf, bool)>,
    /// The progress of the delete, whose Cancel ends a wait for a bin to be counted.
    progress: Option<std::sync::Arc<crate::types::OpProgress>>,
    /// Per folder items are deleted from, whether it is in a sync root ([`kept_back`]); looked
    /// up once per folder per delete, when first needed.
    sync_roots: std::collections::HashMap<PathBuf, bool>,
    /// Items left to the engine as the sync client's, logged once at the end.
    cloud: usize,
    /// Where the time went, logged once at the end.
    steps: Steps,
}

/// A step of one item that took longer than this is counted as slow ([`Steps`]).
const SLOW_STEP: std::time::Duration = std::time::Duration::from_millis(10);

/// Where a batch's time went, step by step, for one line in the log when it ends: what an item
/// costs is the file system's and the antivirus's, and this says which step a slow delete waited
/// on (20,000 files once took 26 s where the same calls on their own took 8).
#[derive(Default)]
struct Steps {
    /// Items moved.
    items: u32,
    /// Per [`Step`]: the time, and how many took longer than [`SLOW_STEP`].
    spent: [(std::time::Duration, u32); Step::COUNT],
}

/// The steps of one item in [`Steps`].
#[derive(Clone, Copy)]
enum Step {
    /// Its size, and whether a sync client's ([`measure`]).
    Measure,
    /// Free `$I` and `$R` names ([`free_names`]).
    Names,
    /// Creating its `$I` record.
    Create,
    /// Writing the record.
    Write,
    /// Closing it.
    Close,
    /// Checking it is there whole.
    Check,
    /// Renaming it into the bin.
    Rename,
    /// Counting it in the bin's total ([`Drive::add`]).
    Count,
}

impl Step {
    const COUNT: usize = 8;
    const NAMES: [&str; Self::COUNT] = [
        "measure", "names", "create", "write", "close", "check", "rename", "count",
    ];
}

impl Steps {
    /// `step` took from `since` until now; returns now, where the next step starts.
    fn lap(&mut self, step: Step, since: std::time::Instant) -> std::time::Instant {
        let now = std::time::Instant::now();
        let took = now - since;
        let (spent, slow) = &mut self.spent[step as usize];
        *spent += took;
        if took > SLOW_STEP {
            *slow += 1;
        }
        now
    }

    /// The log line: each step's total and its slow ones.
    fn line(&self) -> String {
        let steps: Vec<String> = Step::NAMES
            .iter()
            .zip(&self.spent)
            .map(|(name, (spent, slow))| format!("{name} {spent:.1?} ({slow} slow)"))
            .collect();
        format!(
            "fast recycle: {} items: {} (slow: over {SLOW_STEP:?})",
            self.items,
            steps.join(", ")
        )
    }
}

/// The last batch's [`Steps::line`], for the timing tests.
#[cfg(any(test, feature = "test-support"))]
static LAST_STEPS: parking_lot::Mutex<String> = parking_lot::Mutex::new(String::new());

struct Drive {
    bin: PathBuf,
    /// Keeps `bin` the folder that was checked until the batch is done ([`own_bin`]).
    _hold: fs::File,
    /// The bin's maximum size, MB.
    max_mb: u32,
    /// Bytes in the bin: what its records held at the start, plus what this batch added, minus
    /// what it deleted to make room.
    used: u64,
    /// Items Windows counted at the start, while this version of Windows hasn't been seen
    /// counting an item moved to a bin ([`Counted`]).
    unconfirmed: Option<u64>,
    /// `$I` names of the items this batch moved here: never deleted to make room.
    mine: HashSet<String>,
    /// `$I` names this batch wrote or began to, which the bin's watcher leaves alone until the
    /// batch ends ([`crate::windows::bin_usage::Tracker::writing`]).
    writing: Vec<String>,
    /// Bytes this batch moved here.
    mine_bytes: u64,
    /// Bytes the engine will bring here for the same delete ([`Batch::left_to_engine`]).
    engine_bytes: u64,
    /// Older items to delete for good when the bin is full; made when first needed.
    evictor: Option<Evictor>,
    /// Whether `used` was checked against the bin's folder ([`Self::check_used`]): `None` not
    /// yet, `Some(false)` it couldn't be, and no room is made.
    used_checked: Option<bool>,
    /// What that deleted, logged once at the end.
    evicted: Evicted,
}

impl Batch {
    /// A batch for a delete whose Cancel is `progress.cancel`; `None` with the fast Recycle Bin
    /// off.
    pub(crate) fn tracked(progress: &std::sync::Arc<crate::types::OpProgress>) -> Option<Self> {
        enabled().then(|| Self {
            progress: Some(std::sync::Arc::clone(progress)),
            ..Self::default()
        })
    }

    /// One item of the batch: in the bin, too big for it, or for the engine. `read`: what
    /// [`Limits::sort`] read of it, which isn't read again.
    pub(crate) fn recycle(&mut self, path: &Path, read: Option<&Read>) -> Outcome {
        let Some(sid) = self
            .user
            .get_or_init(|| policy_allows().then(user_sid).flatten())
            .clone()
        else {
            declined(|| format!("{}: policy or user", path.display()));
            return Outcome::UNMEASURED;
        };
        // Windows was seen not counting an item moved to a bin: the engine, until Arke restarts.
        if !counted().allowed() {
            declined(|| format!("{}: Windows was seen not counting", path.display()));
            return Outcome::UNMEASURED;
        }
        let Some(root) = drive_root(path) else {
            declined(|| format!("{}: no drive letter", path.display()));
            return Outcome::UNMEASURED;
        };
        let progress = self.progress.as_deref();
        let stop = || progress.is_some_and(|p| p.cancel.load(Ordering::Relaxed));
        let Some(drive) = self
            .drives
            .entry(root.clone())
            .or_insert_with(|| Drive::check(&root, &sid, &stop))
            .as_mut()
        else {
            declined(|| format!("{}: the drive isn't taken (Drive::check)", path.display()));
            return Outcome::UNMEASURED;
        };
        let started = std::time::Instant::now();
        let measured = measure(&mut self.sync_roots, &mut self.cloud, path, read, &stop);
        self.steps.lap(Step::Measure, started);
        let Some((is_dir, size)) = measured else {
            return Outcome::UNMEASURED;
        };
        let measured = Outcome::Engine { size: Some(size) };
        match drive.room_for(size) {
            Room::Fits => {}
            Room::Full { need } if drive.can_free(need) => {}
            // Deleting every older item wouldn't make room (some aren't version 2 records, or
            // they are this batch's own): nothing is deleted, and the engine decides.
            Room::Full { need } => {
                declined(|| format!("{}: bin full, can't free {need}", path.display()));
                return measured;
            }
            // Windows would delete it permanently: Arke asks instead.
            Room::TooBig => return Outcome::TooBig,
        }
        let Some(placed) = place(path, &drive.bin, size, &mut drive.writing, &mut self.steps)
        else {
            declined(|| format!("{}: left to the engine by place()", path.display()));
            return measured;
        };
        // The first item moved to a bin on this version of Windows: Windows must count it. If it
        // doesn't, put it back, and this item and every later one go to the engine (only this
        // delete's, when the bin was empty and the count proves nothing, see `Count`). Checked
        // before any room is made, so the count can only go up. (A crash between the record and
        // the move leaves the item where it was and an `$I` with no item, which Windows lists as
        // nothing to restore; no data moves without a record.)
        if let Some(count_before) = drive.unconfirmed.take()
            && !counted().confirmed()
        {
            let count = windows_counted(&root, &drive.bin, count_before);
            if count == Count::Up {
                counted().confirm();
            } else {
                if count == Count::Missed {
                    log::warn!(
                        "fast recycle: Windows didn't count {}; put back",
                        path.display()
                    );
                    declined(|| format!("{}: Windows didn't count it", path.display()));
                    counted().fail();
                } else {
                    log::info!(
                        "fast recycle: an empty bin's count didn't change yet for {}; put back, \
                         checked again on the next delete",
                        path.display()
                    );
                    declined(|| format!("{}: count unchanged in an empty bin", path.display()));
                }
                let back = move_no_replace(
                    &arke_core::path::verbatim(&placed.item),
                    &arke_core::path::verbatim(path),
                );
                if back.is_ok() {
                    let _ = fs::remove_file(&placed.info);
                    if count == Count::Unsure {
                        // Still unchecked, so not turned off: the rest of this batch goes to the
                        // engine (checking each item would wait on each), and the next delete
                        // checks again, when the bin holds what the engine put there.
                        self.drives.insert(root, None);
                    }
                    return measured;
                }
                // It stays in the bin: the next item checks again rather than going unchecked.
                if count == Count::Unsure {
                    drive.unconfirmed = Some(count_before);
                }
            }
        }
        let started = std::time::Instant::now();
        drive.add(&placed, size);
        self.steps.lap(Step::Count, started);
        self.steps.items += 1;
        self.moved.push((path.to_path_buf(), is_dir));
        #[cfg(any(test, feature = "test-support"))]
        TAKEN.fetch_add(1, Ordering::Relaxed);
        Outcome::Recycled(placed.item)
    }

    /// The item at `path` goes to the bin by way of the engine, where it takes `bytes`: the room
    /// is gone for what comes after it, or the engine would push this batch's own items out.
    pub(crate) fn left_to_engine(&mut self, path: &Path, bytes: u64) {
        if let Some(drive) = drive_root(path).and_then(|root| self.drives.get_mut(&root)?.as_mut())
        {
            drive.engine_bytes = drive.engine_bytes.saturating_add(bytes);
        }
    }

    /// Tells Explorer windows and the desktop icon what changed. Call once, after the last item.
    pub(crate) fn finish(self) {
        if self.cloud > 0 {
            log::info!(
                "fast recycle: {} items of a sync client left to Windows, which deletes them \
                 without downloading",
                self.cloud
            );
        }
        let now = now_filetime();
        for drive in self.drives.values().flatten() {
            drive.evicted.log(&drive.bin, now);
        }
        if self.steps.items > 0 {
            let line = self.steps.line();
            log::info!("{line}");
            #[cfg(any(test, feature = "test-support"))]
            {
                *LAST_STEPS.lock() = line;
            }
        }
        if self.moved.is_empty() {
            return;
        }
        let bins: Vec<&Path> = self
            .drives
            .values()
            .flatten()
            .filter(|d| !d.mine.is_empty())
            .map(|d| d.bin.as_path())
            .collect();
        notify(&self.moved, &bins);
    }
}

/// However the batch ends, the bin's watcher looks at what it wrote again.
impl Drop for Drive {
    fn drop(&mut self) {
        tracker().settled(&self.bin, &self.writing);
    }
}

impl Drive {
    /// The drive's bin, if it can take items directly; `None` leaves the drive to the engine.
    /// `stop` says the delete was cancelled, which ends a wait for the bin to be counted.
    fn check(root: &Path, sid: &str, stop: &dyn Fn() -> bool) -> Option<Self> {
        if !local_ntfs(root) {
            return None;
        }
        let (bin, hold) = own_bin(root, sid)?;
        if !layout_is_known(&bin) {
            return None;
        }
        let (max_mb, nuke) = bin_settings(root)?;
        if nuke {
            return None;
        }
        // A big bin on a slow disk can take many minutes to be counted the first time (#1163):
        // only waited for while it would be counted soon, else this delete goes through Windows.
        let deadline = std::time::Instant::now() + COUNT_PATIENCE;
        let used = match tracker().usage(&bin, deadline, stop) {
            Usage::Known(used) => used,
            Usage::Counting => {
                log::info!(
                    "fast recycle: {} is still being counted; this delete goes through Windows",
                    bin.display()
                );
                return None;
            }
            Usage::Unknown => return None,
        };
        let unconfirmed = if counted().confirmed() {
            None
        } else {
            Some(bin_state(root)?.1)
        };
        Some(Self {
            bin,
            _hold: hold,
            max_mb,
            used,
            unconfirmed,
            mine: HashSet::new(),
            writing: Vec::new(),
            mine_bytes: 0,
            engine_bytes: 0,
            evictor: None,
            used_checked: None,
            evicted: Evicted::default(),
        })
    }

    /// Where an item of `size` bytes stands with the bin ([`room`]), from a total checked against
    /// the bin's folder once it seems full ([`Self::check_used`]).
    fn room_for(&mut self, size: u64) -> Room {
        let mine = self.mine_bytes.saturating_add(self.engine_bytes);
        let fits = room(self.used, mine, size, self.max_mb);
        if !matches!(fits, Room::Full { .. }) || self.used_checked.is_some() {
            return fits;
        }
        self.check_used();
        room(self.used, mine, size, self.max_mb)
    }

    /// The first time this batch finds the bin full, its total is checked against the bin's
    /// folder before anything is deleted to make room ([`Tracker::reconcile`]): only room that is
    /// really needed is made (#1163). Lists the folder once per batch, and only then.
    ///
    /// [`Tracker::reconcile`]: crate::windows::bin_usage::Tracker::reconcile
    fn check_used(&mut self) {
        if self.used_checked.is_some() {
            return;
        }
        let checked = tracker().reconcile(&self.bin);
        if let Some(total) = checked {
            self.used = total;
        }
        // Made from what the tracker knew before; made again from what is there.
        self.evictor = None;
        self.used_checked = Some(checked.is_some());
    }

    /// Whether deleting older items (none of this batch's) could free `need` bytes. Never when
    /// the bin's total couldn't be checked.
    fn can_free(&mut self, need: u64) -> bool {
        if self.used_checked != Some(true) {
            return false;
        }
        let bin = &self.bin;
        self.evictor
            .get_or_insert_with(|| Evictor::new(tracker().candidates(bin)))
            .can_free(need, &self.mine)
    }

    /// The item [`place`] moved here (`size` bytes) is in the bin: counted, and if that took the
    /// bin over its maximum, older items are deleted for good until it fits.
    fn add(&mut self, placed: &Placed, size: u64) {
        let name = placed
            .info
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let head = Head {
            version: VERSION,
            size,
            deleted: placed.deleted,
        };
        tracker().note_added(&self.bin, &name, head, placed.stamp);
        self.used = self.used.saturating_add(size);
        self.mine_bytes = self.mine_bytes.saturating_add(size);
        self.mine.insert(name);
        let need = self.used.saturating_sub(max_bytes(self.max_mb));
        // Room is made only from a total checked against the bin's folder (#1163).
        if need == 0 || self.used_checked != Some(true) {
            return;
        }
        let bin = &self.bin;
        let evicted = self
            .evictor
            .get_or_insert_with(|| Evictor::new(tracker().candidates(bin)))
            .evict(need, &self.mine, |c| delete_for_good(bin, c));
        self.used = self.used.saturating_sub(evicted.bytes);
        self.evicted.absorb(evicted);
    }
}

/// This user's bin folder on the drive at `root`, if it is really theirs: a folder at that very
/// place (neither it nor `$Recycle.Bin` is a link), owned by the user or by Windows
/// ([`trusted_owner`]). On a PC several people use, another one could otherwise make that folder
/// first, on a drive everyone can write to, and get at or redirect what is deleted here; the
/// engine then deals with it.
///
/// The folder comes with an open handle that doesn't share deleting: while it is held the folder
/// and `$Recycle.Bin` can't be renamed or replaced, so what was checked is what is written to.
fn own_bin(root: &Path, sid: &str) -> Option<(PathBuf, fs::File)> {
    let bin = root.join("$Recycle.Bin").join(sid);
    let hold = hold_folder(&bin)?;
    let owner = owner_of(&hold);
    if !owner.as_deref().is_some_and(|o| trusted_owner(o, sid)) {
        log::warn!(
            "fast recycle: {} isn't this user's own folder (owner {owner:?}); left to Windows",
            bin.display()
        );
        return None;
    }
    Some((bin, hold))
}

/// Opens folder `path`, keeping it from being renamed, deleted or replaced while the handle is
/// open. `None` if it isn't a folder, or if it or a folder above it is a link.
fn hold_folder(path: &Path) -> Option<fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
    };
    // Listing is asked for because Windows looks at sharing only for handles that read, write or
    // delete.
    let file = fs::OpenOptions::new()
        .access_mode((FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)
        .ok()?;
    let attributes = file.metadata().ok()?.file_attributes();
    let plain = attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0;
    // Asked of the handle, so a link above it at the time it was opened shows.
    let there = path_on_drive(&file)?;
    let asked = path.to_string_lossy();
    let asked = asked.get(2..).filter(|_| asked.get(1..2) == Some(":"))?;
    (plain && there.to_lowercase() == asked.to_lowercase()).then_some(file)
}

/// Where the open `file` is on its drive, every link followed (`\$Recycle.Bin\S-1-5-…`).
fn path_on_drive(file: &fs::File) -> Option<String> {
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_NONE};
    let mut buf = vec![0u16; 1024];
    // SAFETY: the handle is open for as long as `file` is borrowed; buf is writable for the
    // length the wrapper passes.
    let len = unsafe {
        GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, VOLUME_NAME_NONE)
    } as usize;
    (len > 0 && len < buf.len()).then(|| String::from_utf16_lossy(&buf[..len]))
}

/// The SID, as text, of the account that owns the open `file`.
fn owner_of(file: &fs::File) -> Option<String> {
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::Foundation::{HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the handle is open with READ_CONTROL for as long as `file` is borrowed; both out
    // pointers are valid.
    let status = unsafe {
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&raw mut owner),
            None,
            None,
            None,
            Some(&raw mut descriptor),
        )
    };
    if status.is_err() {
        return None;
    }
    // SAFETY: GetSecurityInfo allocated the descriptor for this function; LocalFree'd on drop,
    // after the owner inside it is read below.
    let _memory = unsafe { windows::core::Owned::new(HLOCAL(descriptor.0)) };
    // SAFETY: on success owner points to a SID inside the descriptor, or is null.
    (!owner.is_invalid())
        .then(|| unsafe { sid_text(owner) })
        .flatten()
}

/// Whether `owner` may own the bin folder of user `sid`: the user, Windows itself, or the
/// administrators, who own what one of them makes while elevated.
fn trusted_owner(owner: &str, sid: &str) -> bool {
    const SYSTEM: &str = "S-1-5-18";
    const ADMINISTRATORS: &str = "S-1-5-32-544";
    [sid, SYSTEM, ADMINISTRATORS].contains(&owner)
}

/// An item [`place`] moved into the bin.
struct Placed {
    /// Its `$I` record.
    info: PathBuf,
    /// Its `$R` data: the item itself.
    item: PathBuf,
    /// Deletion time in the record, FILETIME.
    deleted: i64,
    stamp: Stamp,
}

/// Writes the `$I` record of `path` (`size` bytes) and renames it into `bin`. `None` when nothing
/// moved; no record is left behind then.
fn place(
    path: &Path,
    bin: &Path,
    size: u64,
    writing: &mut Vec<String>,
    steps: &mut Steps,
) -> Option<Placed> {
    let started = std::time::Instant::now();
    let ext = bin_extension(path);
    let names = free_names(bin, &ext);
    let started = steps.lap(Step::Names, started);
    let Some((info, item)) = names else {
        declined(|| format!("{}: no free name in the bin", path.display()));
        return None;
    };
    // The bin's watcher leaves it alone while it is written ([`Tracker::writing`]).
    if let Some(name) = info.file_name().and_then(|n| n.to_str()) {
        tracker().writing(bin, name);
        writing.push(name.to_owned());
    }
    let deleted = now_filetime();
    let record = encode(VERSION, size, deleted, &arke_core::path::unverbatim(path));
    // The whole record must be in place before anything moves: after it is closed (when
    // antivirus may still take it away) it is still there at full length. Only its metadata
    // is read: reading it back opened it again right after it was written, which real-time
    // antivirus scans before letting the read through (with Defender two thirds of each
    // item), and it only read the cache anyway.
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&info);
    let started = steps.lap(Step::Create, started);
    let written = file.and_then(|mut f| {
        let wrote = f.write_all(&record);
        steps.lap(Step::Write, started);
        let closing = std::time::Instant::now();
        drop(f);
        steps.lap(Step::Close, closing);
        wrote
    });
    let started = std::time::Instant::now();
    let in_place = fs::symlink_metadata(&info)
        .ok()
        .filter(|m| m.len() == record.len() as u64);
    let started = steps.lap(Step::Check, started);
    let (Ok(()), Some(meta)) = (&written, &in_place) else {
        declined(|| {
            format!(
                "{}: record not written ({written:?}, in place: {})",
                path.display(),
                in_place.is_some()
            )
        });
        let _ = fs::remove_file(&info);
        return None;
    };
    let moved = move_no_replace(
        &arke_core::path::verbatim(path),
        &arke_core::path::verbatim(&item),
    );
    steps.lap(Step::Rename, started);
    if let Err(err) = moved {
        declined(|| format!("{}: rename failed: {err}", path.display()));
        log::info!(
            "fast recycle: {} stays with the engine: {err}",
            path.display()
        );
        let _ = fs::remove_file(&info);
        return None;
    }
    Some(Placed {
        info,
        item,
        deleted,
        stamp: Stamp::of(meta),
    })
}

/// Where an item stands with its drive's bin.
#[derive(Debug, PartialEq, Eq)]
enum Room {
    /// It fits with what is there.
    Fits,
    /// It fits once older items holding `need` bytes are deleted for good, as Windows does.
    Full { need: u64 },
    /// It can't go to the bin without it, or this batch's own items, being deleted for good.
    TooBig,
}

/// Where an item of `size` bytes stands with a bin of at most `max_mb` MB that holds `used`
/// bytes, `mine` of them put there by this batch.
fn room(used: u64, mine: u64, size: u64, max_mb: u32) -> Room {
    let max = max_bytes(max_mb);
    if size > max {
        return Room::TooBig;
    }
    // This batch alone is over the maximum: making room would mean deleting its own first items,
    // which is never done. Windows asks once about a selection bigger than the bin ("These items
    // are too big to recycle") and then deletes all of it for good (seen on Windows 11, #1132).
    // Arke recycles what fits: only the items past the maximum count as too big, like a single
    // item that doesn't fit, and Arke asks before deleting those for good.
    if mine.saturating_add(size) > max {
        return Room::TooBig;
    }
    match used.saturating_add(size).saturating_sub(max) {
        0 => Room::Fits,
        need => Room::Full { need },
    }
}

/// A bin's maximum size in bytes, from `MaxCapacity` (MB).
fn max_bytes(max_mb: u32) -> u64 {
    u64::from(max_mb).saturating_mul(1024 * 1024)
}

/// The part of the name the bin item keeps: from the last dot on, as Windows takes it, so a name
/// that only starts with a dot (`.gitignore`) keeps all of it.
fn bin_extension(path: &Path) -> String {
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    name.rfind('.').map_or_default(|at| name[at..].to_owned())
}

/// Renames `from` to `to` on the same volume, never replacing anything at `to` (unlike
/// `fs::rename`) and never copying.
fn move_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    let from = windows::core::HSTRING::from(from.as_os_str());
    let to = windows::core::HSTRING::from(to.as_os_str());
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { MoveFileExW(&from, &to, MOVE_FILE_FLAGS(0)) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

/// `X:\` of a drive-letter path; `None` for anything else (shares, device paths).
fn drive_root(path: &Path) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(PathBuf::from(format!(r"{}:\", char::from(letter))))
            }
            _ => None,
        },
        _ => None,
    }
}

/// A fixed drive formatted NTFS. Local mount information only, no network.
fn local_ntfs(root: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
    if !fixed_drive(root) {
        return false;
    }
    let root = windows::core::HSTRING::from(root.as_os_str());
    let mut fs_name = [0u16; 32];
    // SAFETY: root is NUL-terminated; the name buffer outlives the call.
    let named =
        unsafe { GetVolumeInformationW(&root, None, None, None, None, Some(&mut fs_name)) }.is_ok();
    named
        && String::from_utf16_lossy(&fs_name)
            .trim_end_matches('\0')
            .eq_ignore_ascii_case("NTFS")
}

/// A fixed drive (not a network, removable or optical one). Local mount information only.
fn fixed_drive(root: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_FIXED: u32 = 3;
    let root = windows::core::HSTRING::from(root.as_os_str());
    // SAFETY: root is NUL-terminated.
    unsafe { GetDriveTypeW(&root) == DRIVE_FIXED }
}

/// This user's SID as text, the name of their bin folder.
pub(crate) fn user_sid() -> Option<String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::Owned;
    let mut token = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: token is a valid out pointer.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) }.ok()?;
    // SAFETY: OpenProcessToken returned a new handle that only this function holds.
    let token = unsafe { Owned::new(token) };
    let mut len = 0u32;
    // Ignored: without a buffer this call fails by design; it only reports the size needed.
    // SAFETY: the first call only asks for the required size.
    let _ = unsafe { GetTokenInformation(*token, TokenUser, None, 0, &raw mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: buf holds at least `len` bytes, aligned for the TOKEN_USER the call writes.
    let got = unsafe {
        GetTokenInformation(
            *token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &raw mut len,
        )
    };
    drop(token);
    got.ok()?;
    // SAFETY: on success buf starts with a TOKEN_USER whose pointers point into buf.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    // SAFETY: user.User.Sid is a valid SID in buf.
    unsafe { sid_text(user.User.Sid) }
}

/// `sid` as text (`S-1-5-…`).
///
/// # Safety
/// `sid` must point to a valid SID.
unsafe fn sid_text(sid: windows::Win32::Security::PSID) -> Option<String> {
    use windows::Win32::Foundation::HLOCAL;
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::core::Owned;
    let mut text = windows::core::PWSTR::null();
    // SAFETY: sid is valid (the function contract); text is a valid out pointer.
    unsafe { ConvertSidToStringSidW(sid, &raw mut text) }.ok()?;
    // SAFETY: ConvertSidToStringSidW allocated the string for this function; LocalFree'd on drop,
    // after it is copied below.
    let _text_memory = unsafe { Owned::new(HLOCAL(text.0.cast())) };
    // SAFETY: text is a system-allocated NUL-terminated string.
    unsafe { text.to_string() }.ok()
}

/// What the `$I` records already in a bin say about their layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// No records yet: nothing to compare with.
    Empty,
    /// Every record looked at is the version written here.
    Current,
    /// A record of another version (1 is Vista to 8.1, 2 is Windows 10 and later) is there.
    Other,
    /// A record couldn't be read or isn't well formed.
    Unreadable,
}

impl Layout {
    /// The verdict for the versions of the records looked at (`None`: not readable).
    /// A foreign version outweighs an unreadable record.
    fn judge(versions: impl IntoIterator<Item = Option<i64>>) -> Self {
        let mut verdict = Self::Empty;
        for version in versions {
            match version {
                Some(v) if v != VERSION => return Self::Other,
                Some(_) if verdict == Self::Empty => verdict = Self::Current,
                Some(_) => {}
                None => verdict = Self::Unreadable,
            }
        }
        verdict
    }

    /// Whether items may be written here directly: nothing seen says the layout differs.
    const fn allows(self) -> bool {
        matches!(self, Self::Empty | Self::Current)
    }

    /// Whether the verdict rests on records actually seen, so it can be remembered.
    const fn settled(self) -> bool {
        matches!(self, Self::Current | Self::Other)
    }
}

/// Verdicts per bin folder for this run of Arke.
static LAYOUTS: LazyLock<parking_lot::Mutex<std::collections::HashMap<PathBuf, bool>>> =
    LazyLock::new(Default::default);

/// The `$I` records already there are all the version written here (or there are none yet).
/// A verdict based on records is remembered per bin, so later deletes don't read any; an empty
/// bin or an unreadable record is looked at again next time.
fn layout_is_known(bin: &Path) -> bool {
    layout_allowed(&LAYOUTS, bin, || probe_bin(bin, |p| fs::read(p).ok()))
}

/// [`Layout::allows`] for `bin`, asking `probe` only when `cache` has no verdict for it.
fn layout_allowed(
    cache: &parking_lot::Mutex<std::collections::HashMap<PathBuf, bool>>,
    bin: &Path,
    probe: impl FnOnce() -> Layout,
) -> bool {
    if let Some(&known) = cache.lock().get(bin) {
        return known;
    }
    let layout = probe();
    if layout.settled() {
        cache.lock().insert(bin.to_path_buf(), layout.allows());
    }
    layout.allows()
}

/// Looks at the first [`PROBE_RECORDS`] `$I` records of `bin`, read with `read`.
fn probe_bin(bin: &Path, read: impl Fn(&Path) -> Option<Vec<u8>>) -> Layout {
    let Ok(entries) = fs::read_dir(bin) else {
        return Layout::Unreadable;
    };
    let versions = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("$I"))
        .take(PROBE_RECORDS)
        .map(|e| {
            read(&e.path())
                .and_then(|bytes| decode(&bytes))
                .map(|r| r.version)
        });
    Layout::judge(versions)
}

/// Total size of the files below `dir`, from directory listings (no file is opened). Links are
/// not followed. `None` if part of the tree can't be listed, or holds an item a sync client
/// manages (the engine's then, see [`kept_back`]), or once `stop` says so.
fn tree_size(dir: &Path, stop: &dyn Fn() -> bool) -> Option<u64> {
    let mut total = 0u64;
    let mut pending = vec![arke_core::path::verbatim(dir)];
    while let Some(dir) = pending.pop() {
        if stop() {
            return None;
        }
        for entry in fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            let meta = entry.metadata().ok()?;
            // From the listing, like the size: a sync root inside the folder (#1213).
            if meta.file_attributes() & CLOUD_ATTRIBUTES != 0 {
                return None;
            }
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                total = total.saturating_add(meta.file_size());
            }
        }
    }
    Some(total)
}

/// What an item would take in its drive's bin ([`weigh`]).
#[derive(Debug, PartialEq, Eq)]
struct Weight {
    /// The bytes counted.
    bytes: u64,
    /// All of it is plain files on this drive. A sync client's item is counted by its full size,
    /// but whether Windows counts it isn't known.
    plain: bool,
    /// Nothing was left out, so it takes no more than `bytes`.
    whole: bool,
}

impl Weight {
    /// Counts an item by its listing's `meta`; true for a folder still to be listed.
    fn add(&mut self, meta: &fs::Metadata) -> bool {
        /// A folder a sync client hasn't filled yet: listing it could go online.
        const UNFILLED: u32 = 0x4_0000;
        let attributes = meta.file_attributes();
        if attributes & CLOUD_ATTRIBUTES != 0 {
            self.plain = false;
        } else if meta.file_type().is_symlink() {
            // Links (junctions too) aren't followed, and take nothing. Other reparse points are
            // files and folders like any other, as in [`tree_size`].
            return false;
        }
        if !meta.is_dir() {
            self.bytes = self.bytes.saturating_add(meta.len());
            return false;
        }
        if attributes & UNFILLED != 0 {
            self.whole = false;
            return false;
        }
        true
    }
}

/// What the item at `path` would take in the bin: from its metadata and, for a folder, the
/// listings below it (no file is opened), up to the first file past `room`, or until `stop` says
/// so (looked at per folder).
fn weigh(path: &Path, meta: &fs::Metadata, room: u64, stop: &dyn Fn() -> bool) -> Weight {
    let mut weight = Weight {
        bytes: 0,
        plain: true,
        whole: true,
    };
    let mut pending = Vec::new();
    if weight.add(meta) {
        pending.push(arke_core::path::verbatim(path));
    }
    while let Some(dir) = pending.pop() {
        if stop() {
            weight.whole = false;
            return weight;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            weight.whole = false;
            continue;
        };
        for entry in entries {
            let Ok((entry, meta)) = entry.and_then(|e| e.metadata().map(|meta| (e, meta))) else {
                weight.whole = false;
                continue;
            };
            if weight.add(&meta) {
                pending.push(entry.path());
            }
            if weight.bytes > room {
                return weight;
            }
        }
    }
    weight
}

/// Where an item left to the engine stands with its drive's bin ([`Limits::take`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// It goes to the bin, with everything taken before it; it takes this many bytes there.
    Bin(u64),
    /// Windows would delete it for good: alone or with what was taken before it, it is more than
    /// the bin may hold.
    TooBig,
    /// That can't be told: Windows may have to ask.
    Unsure,
}

/// What weighing an item read of it, for the move that follows ([`Batch::recycle`]).
#[derive(Debug)]
pub(crate) struct Read {
    meta: fs::Metadata,
    /// The bytes it takes in the bin, when all of it is plain files that could be listed: what
    /// [`item_size`] says of it.
    size: Option<u64>,
}

/// An item that goes to the bin ([`Limits::sort`]).
#[derive(Debug)]
pub(crate) struct Item {
    pub(crate) path: PathBuf,
    /// What it takes there, at most.
    pub(crate) bytes: u64,
    /// What was read of it; `None` for one that has gone meanwhile.
    pub(crate) read: Option<Read>,
}

/// The items of a delete, told apart before any of them moves ([`Limits::sort`]).
#[derive(Debug, Default)]
pub(crate) struct Sorted {
    /// Don't fit their drive's bin, alone or with the items before them: Arke asks.
    pub(crate) over: Vec<PathBuf>,
    /// Windows takes these in one go and asks if it must: the rest of every drive with an item
    /// that can't be weighed. Together, since what Windows may let through there isn't known, and
    /// anything moved beside it could push it, or be pushed, out of the bin.
    pub(crate) windows: Vec<PathBuf>,
    /// Fit, all of them together.
    pub(crate) fits: Vec<Item>,
}

/// What one delete hands to the engine, against what each drive's bin may hold.
///
/// The engine adds up everything it is given for a drive. When that is more than the bin may
/// hold, it deletes **all** of it for good after a single question, even items that would fit
/// one by one (#1132); what the bin held before doesn't matter, as older items make room. So
/// only as much as fits is handed over, and Arke asks about the rest.
///
/// Registry and volume information are read once per drive; then a file costs its metadata and a
/// folder the listings up to the limit.
#[derive(Default)]
pub(crate) struct Limits {
    /// "Maximum allowed Recycle Bin size" policy (percent of the drive), looked up when needed.
    policy: std::cell::OnceCell<Option<u32>>,
    /// Per drive root.
    drives: std::collections::HashMap<PathBuf, Taken>,
}

/// What [`Limits`] has let through for one drive.
struct Taken {
    /// What its bin may hold; `None` when it isn't known (no bin settings, not a fixed drive).
    limit: Option<u64>,
    /// Bytes surely taken.
    bytes: u64,
    /// Bytes taken at most: with the items Windows may or may not count.
    at_most: u64,
}

impl Taken {
    const fn new(limit: Option<u64>) -> Self {
        Self {
            limit,
            bytes: 0,
            at_most: 0,
        }
    }
}

impl Limits {
    /// Tells the items of a delete apart by what their drives' bins may hold, in their order, and
    /// touches none of them. `None` once the delete is cancelled, which is looked at before each
    /// item and each folder inside one; paused, it waits before the next item. Reads each item
    /// once, and keeps what the move needs of it ([`Read`]).
    pub(crate) fn sort(
        &mut self,
        paths: &[PathBuf],
        progress: &crate::types::OpProgress,
    ) -> Option<Sorted> {
        let stop = || progress.cancel.load(Ordering::Relaxed);
        let mut over = Vec::new();
        let mut unsure = HashSet::new();
        let mut rest = Vec::with_capacity(paths.len());
        for path in paths {
            progress.wait_if_paused();
            if stop() {
                return None;
            }
            let (fit, read) = self.weigh_in(path, None, &stop);
            let bytes = match fit {
                Fit::TooBig => {
                    over.push(path.clone());
                    continue;
                }
                Fit::Bin(bytes) => bytes,
                Fit::Unsure => {
                    unsure.insert(drive_root(path));
                    0
                }
            };
            rest.push(Item {
                path: path.clone(),
                bytes,
                read,
            });
        }
        // Cancelled inside the last one, which wasn't read to its end.
        if stop() {
            return None;
        }
        let (windows, fits): (Vec<Item>, Vec<Item>) = rest
            .into_iter()
            .partition(|item| !unsure.is_empty() && unsure.contains(&drive_root(&item.path)));
        Some(Sorted {
            over,
            windows: windows.into_iter().map(|item| item.path).collect(),
            fits,
        })
    }

    /// Whether the item at `path` may be handed to the engine, after those taken before it.
    /// `size`: what it takes in the bin, when that was already counted.
    pub(crate) fn take(&mut self, path: &Path, size: Option<u64>, stop: &dyn Fn() -> bool) -> Fit {
        self.weigh_in(path, size, stop).0
    }

    /// [`Self::take`], with what was read of the item to tell.
    fn weigh_in(
        &mut self,
        path: &Path,
        size: Option<u64>,
        stop: &dyn Fn() -> bool,
    ) -> (Fit, Option<Read>) {
        let Some(root) = drive_root(path) else {
            return (Fit::Unsure, None);
        };
        let policy = *self.policy.get_or_init(policy_size_percent);
        let drive = self
            .drives
            .entry(root)
            .or_insert_with_key(|root| Taken::new(drive_limit(root, policy)));
        let Some(limit) = drive.limit else {
            return (Fit::Unsure, None);
        };
        let free = limit.saturating_sub(drive.bytes);
        let (weight, meta) = if let Some(bytes) = size {
            let counted = Weight {
                bytes,
                plain: true,
                whole: true,
            };
            (counted, None)
        } else if let Ok(meta) = fs::symlink_metadata(path) {
            (weigh(path, &meta, free, stop), Some(meta))
        } else {
            // Gone meanwhile, or the engine says why it can't be deleted.
            return (Fit::Bin(0), None);
        };
        if weight.plain && weight.bytes > free {
            return (Fit::TooBig, None);
        }
        let size = (weight.plain && weight.whole).then_some(weight.bytes);
        let read = meta.map(|meta| Read { meta, size });
        if weight.plain {
            drive.bytes = drive.bytes.saturating_add(weight.bytes);
        }
        drive.at_most = drive.at_most.saturating_add(weight.bytes);
        let fit = if weight.whole && drive.at_most <= limit {
            Fit::Bin(weight.bytes)
        } else {
            Fit::Unsure
        };
        (fit, read)
    }

    /// The limits of a delete from the drive of `dir`, whose bin may hold `limit` bytes.
    #[cfg(test)]
    pub(crate) fn fixed(dir: &Path, limit: Option<u64>) -> Self {
        let drive = drive_root(dir).map(|root| (root, Taken::new(limit)));
        Self {
            policy: std::cell::OnceCell::from(None),
            drives: drive.into_iter().collect(),
        }
    }
}

/// The bin limit of the drive at `root` (see [`bin_limit`]); `None` for a drive that isn't fixed
/// or whose bin deletes everything anyway. Registry and local volume information only.
fn drive_limit(root: &Path, policy_percent: Option<u32>) -> Option<u64> {
    if !fixed_drive(root) {
        return None;
    }
    let max_mb = match bin_settings(root) {
        Some((_, true)) => return None,
        Some((max_mb, false)) => Some(max_mb),
        None => None,
    };
    let volume = policy_percent.and_then(|_| volume_bytes(root));
    bin_limit(max_mb, policy_percent, volume)
}

/// Bytes above which an item can't go to the bin: the policy's share of the volume when the
/// "Maximum allowed Recycle Bin size" policy is set (it replaces each drive's own setting), else
/// the bin's own maximum (`MaxCapacity`, MB). `None` when that isn't known.
fn bin_limit(max_mb: Option<u32>, policy_percent: Option<u32>, volume: Option<u64>) -> Option<u64> {
    match policy_percent {
        Some(percent) => volume.map(|total| total / 100 * u64::from(percent.min(100))),
        None => max_mb.map(|mb| u64::from(mb).saturating_mul(1024 * 1024)),
    }
}

/// The "Maximum allowed Recycle Bin size" policy (`RecycleBinSize`, percent), the smaller of the
/// user's and the machine's. Read only.
fn policy_size_percent() -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .filter_map(|hive| read_dword_in(hive, KEY, "RecycleBinSize"))
        .min()
}

/// Size of the volume at `root`, bytes. Local mount information (fixed drives only).
fn volume_bytes(root: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root = windows::core::HSTRING::from(root.as_os_str());
    let mut total = 0u64;
    // SAFETY: root is NUL-terminated; the out pointer is valid for the call.
    unsafe { GetDiskFreeSpaceExW(&root, None, Some(&raw mut total), None) }.ok()?;
    (total > 0).then_some(total)
}

/// `MaxCapacity` (MB) and `NukeOnDelete` of the drive's bin, from
/// `HKCU\...\Explorer\BitBucket\Volume\{volume GUID}`. Read only.
fn bin_settings(root: &Path) -> Option<(u32, bool)> {
    use windows::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    let mount = windows::core::HSTRING::from(root.as_os_str());
    let mut name = [0u16; 64];
    // SAFETY: mount is NUL-terminated; the buffer outlives the call.
    unsafe { GetVolumeNameForVolumeMountPointW(&mount, &mut name) }.ok()?;
    let name = String::from_utf16_lossy(&name);
    // `\\?\Volume{GUID}\` → `{GUID}`
    let guid = &name[name.find('{')?..=name.find('}')?];
    let key =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
    let max = read_dword(&key, "MaxCapacity")?;
    let nuke = read_dword(&key, "NukeOnDelete").unwrap_or(0) != 0;
    Some((max, nuke))
}

fn read_dword(key: &str, value: &str) -> Option<u32> {
    read_dword_in(
        windows::Win32::System::Registry::HKEY_CURRENT_USER,
        key,
        value,
    )
}

fn read_dword_in(
    hive: windows::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<u32> {
    use windows::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};
    let key = windows::core::HSTRING::from(key);
    let value = windows::core::HSTRING::from(value);
    let mut data = 0u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: a read of one DWORD into `data`; strings are NUL-terminated.
    unsafe {
        RegGetValueW(
            hive,
            &key,
            &value,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast()),
            Some(&raw mut len),
        )
    }
    .ok()
    .ok()?;
    Some(data)
}

/// Deleting on the drive of `root` (`C:\`) never goes to the Recycle Bin: the user turned it off
/// for that drive ("Don't move files to the Recycle Bin"), or a policy did for every drive.
/// Registry reads only.
pub(crate) fn recycling_off(root: &Path) -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let policy = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .any(|hive| read_dword_in(hive, KEY, "NoRecycleFiles").is_some_and(|v| v != 0));
    policy || bin_settings(root).is_some_and(|(_, nuke)| nuke)
}

/// Group Policy over the bin, user and machine: "Do not move deleted files to the Recycle Bin"
/// (`NoRecycleFiles`) and "Maximum allowed Recycle Bin size" (`RecycleBinSize`, a share of the
/// drive), both under `...\CurrentVersion\Policies\Explorer`. Read only.
fn policy_allows() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .all(|hive| {
            !policy_blocks(
                read_dword_in(hive, KEY, "NoRecycleFiles"),
                read_dword_in(hive, KEY, "RecycleBinSize"),
            )
        })
}

/// Whether these policy values leave the bin to the engine: no bin at all, or a size cap the
/// engine applies (the bin's own maximum, which the fast path checks, may not reflect it).
fn policy_blocks(no_recycle_files: Option<u32>, recycle_bin_size: Option<u32>) -> bool {
    no_recycle_files.is_some_and(|v| v != 0) || recycle_bin_size.is_some()
}

/// Bytes and items in the drive's bin, as Windows counts them.
fn bin_state(root: &Path) -> Option<(u64, u64)> {
    use windows::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    let root = windows::core::HSTRING::from(root.as_os_str());
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    #[cfg(any(test, feature = "test-support"))]
    BIN_QUERIES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: root is NUL-terminated; info is a properly sized out struct.
    unsafe { SHQueryRecycleBinW(&root, &raw mut info) }.ok()?;
    Some((
        u64::try_from(info.i64Size).ok()?,
        u64::try_from(info.i64NumItems).ok()?,
    ))
}

/// Notes why an item is left to the engine; only recorded in tests, for their messages.
fn declined(why: impl FnOnce() -> String) {
    #[cfg(any(test, feature = "test-support"))]
    DECLINES.lock().push(why());
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = why;
}

/// Every reason [`declined`] was given, for the messages of failing live tests.
#[cfg(any(test, feature = "test-support"))]
static DECLINES: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

/// What Windows' item count for a bin said after the first item was moved in
/// ([`windows_counted`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Count {
    /// It went up: Windows counts the items moved in.
    Up,
    /// It didn't, though the bin held items before: Windows doesn't count them.
    Missed,
    /// It didn't, but the bin was empty before. The shell may not have noticed its first item
    /// yet (seen: still none after 0.3 s), so this says nothing either way.
    Unsure,
}

/// Whether Windows' item count for the bin at `root` (folder `bin`) went above `before` after an
/// item was moved in. The shell is told the bin changed first (as the batch does at its end),
/// and may still take a moment to notice what was renamed into it, so the count is asked again
/// a few times: at most ~0.3 s, or ~0.9 s for a bin that was empty, whose first item the shell
/// was seen to notice late. Only while a version of Windows is unconfirmed, on a file operation
/// thread; a count that goes up ends the wait at once.
fn windows_counted(root: &Path, bin: &Path, before: u64) -> Count {
    const TRIES: u32 = 6;
    const TRIES_EMPTY: u32 = 16;
    const WAIT: std::time::Duration = std::time::Duration::from_millis(60);
    notify_bins(&[bin]);
    let tries = if before == 0 { TRIES_EMPTY } else { TRIES };
    let counts = (0..tries).map(|attempt| {
        if attempt > 0 {
            std::thread::sleep(WAIT);
        }
        let state = bin_state(root);
        #[cfg(any(test, feature = "test-support"))]
        COUNT_CHECKS.lock().push(format!(
            "attempt {attempt}: before {before} items, now (bytes, items) {state:?}"
        ));
        state.map(|(_, count)| count)
    });
    judge_count(before, counts)
}

/// The verdict on the counts Windows gave (`None`: not asked successfully), asked one after the
/// other until one is above `before`.
fn judge_count(before: u64, counts: impl IntoIterator<Item = Option<u64>>) -> Count {
    if counts.into_iter().flatten().any(|count| count > before) {
        Count::Up
    } else if before == 0 {
        Count::Unsure
    } else {
        Count::Missed
    }
}

/// What each count check saw, for the messages of failing live tests.
#[cfg(any(test, feature = "test-support"))]
static COUNT_CHECKS: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

/// Names handed out so far: set apart from each other, whatever the clock says.
static NAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Unused `$I`/`$R` names in `bin` for an item with extension `ext`.
fn free_names(bin: &Path, ext: &str) -> Option<(PathBuf, PathBuf)> {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64
        ^ u64::from(std::process::id()).rotate_left(32)
        // The clock ticks every millisecond or so: threads asking within one tick (two deletes
        // at once) would get the same names and one of them would lose the race to create them.
        ^ NAMES.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for _ in 0..32 {
        let mut tag = String::with_capacity(6);
        for _ in 0..6 {
            // xorshift: names only need to differ, not be unpredictable.
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            tag.push(char::from(CHARS[(seed % CHARS.len() as u64) as usize]));
        }
        let info = bin.join(format!("$I{tag}{ext}"));
        let item = bin.join(format!("$R{tag}{ext}"));
        if !info.exists() && !item.exists() {
            return Some((info, item));
        }
    }
    None
}

fn now_filetime() -> i64 {
    // SAFETY: no preconditions.
    let ft = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
}

/// Lets Explorer windows and the desktop icon catch up: the items left their folders and the bins
/// changed ([`shell_notify`](crate::windows::shell_notify): each item up to its limit, else each
/// folder they left once).
fn notify(moved: &[(PathBuf, bool)], bins: &[&Path]) {
    use crate::windows::shell_notify::{Change, tell};
    let changes: Vec<Change> = moved
        .iter()
        .map(|(path, is_dir)| Change::Removed {
            path: path.clone(),
            is_dir: *is_dir,
        })
        .collect();
    tell(&changes);
    notify_bins(bins);
}

/// Tells Explorer windows that these bin folders (`X:\$Recycle.Bin\<SID>`) changed and has the
/// desktop's Recycle Bin icon redrawn (full or empty).
pub(crate) fn notify_bins(bins: &[&Path]) {
    // shellapi.h; not in the windows crate.
    windows_core::link!("shell32.dll" "system" fn SHUpdateRecycleBinIcon());
    crate::windows::shell_notify::tell_folders(bins.iter().copied());
    // SAFETY: no arguments.
    unsafe { SHUpdateRecycleBinIcon() };
}

/// A `$I` record.
#[derive(Debug, PartialEq, Eq)]
struct Record {
    version: i64,
    size: u64,
    deleted: i64,
    path: String,
}

/// The start of a `$I` record, the same in versions 1 (Vista to 8.1) and 2: all the bin's
/// size and age need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Head {
    pub(crate) version: i64,
    /// Bytes the item holds; a folder's is the sum of its files.
    pub(crate) size: u64,
    /// Deletion time, FILETIME (UTC).
    pub(crate) deleted: i64,
}

/// Bytes [`head`] reads.
pub(crate) const HEAD_LEN: usize = 24;

/// The start of a `$I` record of any version; `None` if it is too short.
pub(crate) fn head(bytes: &[u8]) -> Option<Head> {
    let (version, rest) = bytes.split_first_chunk::<8>()?;
    let (size, rest) = rest.split_first_chunk::<8>()?;
    let (deleted, _) = rest.split_first_chunk::<8>()?;
    Some(Head {
        version: i64::from_le_bytes(*version),
        size: u64::from_le_bytes(*size),
        deleted: i64::from_le_bytes(*deleted),
    })
}

/// The `$I` bytes for an item of `size` bytes deleted at `deleted` (FILETIME) from `path`.
pub(crate) fn encode(version: i64, size: u64, deleted: i64, path: &Path) -> Vec<u8> {
    let path = arke_core::wide(path);
    let mut out = Vec::with_capacity(28 + path.len() * 2);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&deleted.to_le_bytes());
    out.extend_from_slice(&(path.len() as u32).to_le_bytes());
    for unit in path {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Reads a version 2 `$I` record; `None` for anything else.
fn decode(bytes: &[u8]) -> Option<Record> {
    let int = |at: usize| -> Option<[u8; 8]> { bytes.get(at..at + 8)?.try_into().ok() };
    let version = i64::from_le_bytes(int(0)?);
    if version != VERSION {
        return Some(Record {
            version,
            size: 0,
            deleted: 0,
            path: String::new(),
        });
    }
    let len = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
    let units: Vec<u16> = bytes
        .get(28..28 + len * 2)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(Record {
        version,
        size: u64::from_le_bytes(int(8)?),
        deleted: i64::from_le_bytes(int(16)?),
        path: String::from_utf16(units.strip_suffix(&[0])?).ok()?,
    })
}

/// Whether Windows counts the items the fast path moves into a bin, checked once per version of
/// Windows instead of on every delete (#379).
///
/// On a version not seen before, the first item moved to a bin is checked: Windows' item count
/// for that drive (`SHQueryRecycleBinW`, which lists the whole bin, so it is slow on a big one)
/// must go up. The version is then noted in `%LOCALAPPDATA%\Arke\bin-usage\counted.txt` and never
/// checked again. If Windows didn't count it, the item is put back and every later one goes to
/// the engine until Arke restarts; that isn't noted, since it may have been a one-off (the bin
/// emptied at the same moment). A bin that was empty proves nothing that way (the shell may not
/// have noticed its first item yet): the item is put back and the rest of that delete goes to
/// the engine, but the fast path stays on and the next delete checks again.
struct Counted {
    /// Where confirmed versions are noted; `None` notes nothing.
    file: Option<PathBuf>,
    /// This version of Windows, as noted there (`10.0.19045`).
    version: String,
    state: parking_lot::Mutex<Check>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    /// The file isn't read yet.
    Unread,
    Unchecked,
    Confirmed,
    /// Windows didn't count an item moved to a bin.
    Failed,
}

impl Counted {
    const fn new(file: Option<PathBuf>, version: String) -> Self {
        Self {
            file,
            version,
            state: parking_lot::Mutex::new(Check::Unread),
        }
    }

    fn check(&self) -> Check {
        let mut state = self.state.lock();
        if *state == Check::Unread {
            let noted = self
                .file
                .as_deref()
                .and_then(|file| fs::read_to_string(file).ok())
                .is_some_and(|text| lists(&text, &self.version));
            *state = if noted {
                Check::Confirmed
            } else {
                Check::Unchecked
            };
        }
        *state
    }

    /// Windows was seen counting an item moved to a bin on this version: no need to ask it.
    fn confirmed(&self) -> bool {
        self.check() == Check::Confirmed
    }

    /// The fast path may be used: Windows wasn't seen failing to count an item since Arke started.
    fn allowed(&self) -> bool {
        self.check() != Check::Failed
    }

    fn confirm(&self) {
        *self.state.lock() = Check::Confirmed;
        log::info!(
            "fast recycle: Windows {} counts items moved to the Recycle Bin; not checked again",
            self.version
        );
        let Some(file) = &self.file else {
            return;
        };
        let text = fs::read_to_string(file).unwrap_or_default();
        if lists(&text, &self.version) {
            return;
        }
        if let Some(dir) = file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Err(e) = fs::write(file, with_version(&text, &self.version)) {
            log::warn!("fast recycle: {} not saved: {e}", file.display());
        }
    }

    fn fail(&self) {
        *self.state.lock() = Check::Failed;
    }
}

/// Whether a list of versions, one per line, has `version`.
fn lists(text: &str, version: &str) -> bool {
    text.lines().any(|line| line.trim() == version)
}

/// The list with `version` added at the end.
fn with_version(text: &str, version: &str) -> String {
    let mut out = String::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(version);
    out.push('\n');
    out
}

/// The check for this version of Windows. When the version can't be read, nothing is noted, so
/// it is checked again on each start.
fn counted() -> &'static Counted {
    static COUNTED: LazyLock<Counted> = LazyLock::new(|| {
        let version = crate::windows::windows_version();
        let file = if cfg!(any(test, feature = "test-support")) {
            None
        } else {
            version.and_then(|_| crate::paths::bin_usage_dir().map(|d| d.join("counted.txt")))
        };
        let version = version.map_or_else(
            || "unknown".to_owned(),
            |(major, minor, build)| format!("{major}.{minor}.{build}"),
        );
        Counted::new(file, version)
    });
    &COUNTED
}

/// Starts summing the system drive's bin in the background a little after Arke starts, so the
/// first delete there doesn't wait for it. Other drives start on their first delete (their disks
/// may be asleep). Nothing happens with the fast Recycle Bin off.
pub fn warm_up() {
    let _ = std::thread::Builder::new()
        .name("bin-usage-warm".into())
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            if !enabled() || !policy_allows() {
                return;
            }
            let Some(sid) = user_sid() else {
                return;
            };
            let Some(drive) = std::env::var_os("SystemDrive") else {
                return;
            };
            let root = PathBuf::from(format!(r"{}\", drive.to_string_lossy()));
            if !local_ntfs(&root) {
                return;
            }
            if let Some((bin, _hold)) = own_bin(&root, &sid) {
                tracker().track(&bin);
            }
        });
}

/// Calls to `SHQueryRecycleBinW`, which lists the whole bin each time.
#[cfg(any(test, feature = "test-support"))]
pub(crate) static BIN_QUERIES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Items the fast path took (tests tell it from the engine with this).
#[cfg(any(test, feature = "test-support"))]
pub static TAKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Temp sandboxes and bin lookups for the live tests here and in the app's
/// `tests/live_recycle.rs`.
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "tests only: a sandbox that can't be set up stops the test"
)]
pub mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};

    use crate::types::OpOutcome;

    /// A folder under %TEMP% named for this test and process; only it is ever touched.
    pub struct Sandbox(
        pub PathBuf,
        Vec<crate::types::RecycledItem>,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl Sandbox {
        /// A new sandbox for the test `tag`, after the leftovers of earlier runs are purged from
        /// the bin.
        pub fn new(tag: &str) -> Self {
            purge_leftovers(tag);
            let guard = crate::windows::long_tempdir(&format!("arke-test-fastbin-{tag}-"));
            let primed = prime_bin();
            Self(guard.path().to_path_buf(), primed, guard)
        }

        /// Writes the file `rel` (its folders made) holding `body`.
        pub fn file(&self, rel: &str, body: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        }
    }

    /// Puts one throwaway file of its own in the bin through the engine and returns it, to be
    /// purged when the sandbox is dropped. The fast path leaves a drive to the engine until its
    /// bin has a folder for this user, an `$I` record to check the layout against, and a count
    /// Windows keeps up to date; on a PC that has deleted something that is so, but a fresh
    /// machine such as a CI runner has an empty bin. The file comes from a folder of its own, so
    /// it never shows among what a test finds from its sandbox.
    fn prime_bin() -> Vec<crate::types::RecycledItem> {
        let dir = crate::windows::long_temp_dir()
            .join(format!("arke-test-fastbin-prime-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        if fs::create_dir_all(&dir).is_err() {
            return Vec::new();
        }
        let file = dir.join("prime-the-bin.tmp");
        let primed = fs::write(&file, "prime").is_ok()
            && crate::windows::fileops::perform(
                &crate::types::FileOp::Delete {
                    paths: vec![file],
                    recycle: true,
                },
                None,
                true,
            )
            .is_ok();
        let here = fs::canonicalize(&dir).ok();
        let items = if primed {
            crate::windows::recycle::list()
                .unwrap_or_default()
                .into_iter()
                .filter(|item| fs::canonicalize(&item.from).ok() == here)
                .collect()
        } else {
            Vec::new()
        };
        let _ = fs::remove_dir_all(&dir);
        items
    }

    /// Waits until `folder` can be moved: right after a test fills it, antivirus may still hold
    /// a file inside open, and the rename into the bin is then refused (the real path leaves
    /// such a folder to the engine, which is right). Renames it to a sibling name and back until
    /// both succeed; panics if something outside the test keeps it open.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used by this crate's own tests only")
    )]
    pub(crate) fn settle(folder: &Path) {
        let mut aside = folder.as_os_str().to_owned();
        aside.push(".settle");
        let aside = PathBuf::from(aside);
        let started = std::time::Instant::now();
        let mut last = None;
        while started.elapsed() < std::time::Duration::from_secs(5) {
            match fs::rename(folder, &aside) {
                Ok(()) => {
                    // Back where it was; it can't be held now unless the check itself raced.
                    while let Err(e) = fs::rename(&aside, folder) {
                        assert!(
                            started.elapsed() < std::time::Duration::from_secs(10),
                            "{} couldn't be moved back: {e}",
                            aside.display()
                        );
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    return;
                }
                Err(e) => last = Some(e),
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!(
            "something outside the test kept {} open for 5 s: {:?}",
            folder.display(),
            last
        );
    }

    /// Why items were left to the engine so far in this process (see `declined`).
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used by this crate's own tests only")
    )]
    pub(crate) fn declines() -> Vec<String> {
        super::DECLINES.lock().clone()
    }

    /// Why the fast path would leave `path` to the engine, one line per condition `Drive::check`
    /// tests with its value. For the messages of failing live tests only.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used by this crate's own tests only")
    )]
    pub(crate) fn diagnose(path: &Path) -> String {
        use std::fmt::Write as _;
        use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
        let mut out = format!("\n  path: {}", path.display());
        let Some(root) = super::drive_root(path) else {
            return out + "\n  drive_root: none";
        };
        let host = windows::core::HSTRING::from(root.as_os_str());
        let mut fs_name = [0u16; 32];
        let mut flags = 0u32;
        // SAFETY: root is NUL-terminated; the out buffers outlive the call.
        let info = unsafe {
            GetVolumeInformationW(
                &host,
                None,
                None,
                None,
                Some(&raw mut flags),
                Some(&mut fs_name),
            )
        };
        let _ = write!(
            out,
            "\n  root: {}\n  temp dir: {}\n  file system: {:?} (query ok: {}, flags {flags:#x})\n  fixed drive: {}\n  local_ntfs: {}",
            root.display(),
            crate::windows::long_temp_dir().display(),
            String::from_utf16_lossy(&fs_name).trim_end_matches('\0'),
            info.is_ok(),
            super::fixed_drive(&root),
            super::local_ntfs(&root),
        );
        let _ = write!(
            out,
            "\n  policy_allows: {}\n  counted().allowed: {}",
            super::policy_allows(),
            super::counted().allowed()
        );
        let Some(sid) = super::user_sid() else {
            return out + "\n  user_sid: none";
        };
        let bin = root.join("$Recycle.Bin").join(&sid);
        let _ = write!(
            out,
            "\n  sid: {sid}\n  bin: {} (is_dir: {})",
            bin.display(),
            bin.is_dir()
        );
        let _ = write!(
            out,
            "\n  bin entries: {:?}",
            fs::read_dir(&bin).map(|d| d
                .flatten()
                .map(|e| e.file_name())
                .take(12)
                .collect::<Vec<_>>())
        );
        let _ = write!(
            out,
            "\n  layout (probe): {:?}",
            super::probe_bin(&bin, |p| fs::read(p).ok())
        );
        let guid = {
            use windows::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
            let mut name = [0u16; 64];
            // SAFETY: host is NUL-terminated; the buffer outlives the call.
            let got = unsafe { GetVolumeNameForVolumeMountPointW(&host, &mut name) };
            format!(
                "{:?}: {}",
                got,
                String::from_utf16_lossy(&name).trim_end_matches('\0')
            )
        };
        let _ = write!(
            out,
            "\n  volume name: {guid}\n  bin_settings (MaxCapacity MB, NukeOnDelete): {:?}",
            super::bin_settings(&root)
        );
        let _ = write!(out, "\n  declined: {:#?}", super::DECLINES.lock());
        let _ = write!(out, "\n  count checks: {:#?}", super::COUNT_CHECKS.lock());
        let usage = super::tracker().usage(
            &bin,
            std::time::Instant::now() + super::COUNT_PATIENCE,
            &|| false,
        );
        let _ = write!(
            out,
            "\n  tracker usage: {:?}\n  bin_state (SHQueryRecycleBin bytes, items): {:?}\n  counted confirmed: {}",
            usage,
            super::bin_state(&root),
            super::counted().confirmed()
        );
        out
    }

    /// Attributes and size of every item below `dir`, for a failing test's message.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used by this crate's own tests only")
    )]
    pub(crate) fn describe_tree(dir: &Path) -> String {
        use std::fmt::Write as _;
        use std::os::windows::fs::MetadataExt as _;
        let mut out = String::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(d) = pending.pop() {
            let Ok(entries) = fs::read_dir(&d) else {
                let _ = write!(out, "\n  {}: can't list", d.display());
                continue;
            };
            for e in entries.flatten() {
                match e.metadata() {
                    Ok(m) => {
                        let _ = write!(
                            out,
                            "\n  {} attributes {:#x}, {} bytes",
                            e.path().display(),
                            m.file_attributes(),
                            m.len()
                        );
                        if m.is_dir() {
                            pending.push(e.path());
                        }
                    }
                    Err(err) => {
                        let _ = write!(out, "\n  {}: {err}", e.path().display());
                    }
                }
            }
        }
        out
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
            if !self.1.is_empty() {
                let _ = crate::windows::fileops::purge_recycled(
                    &self.1,
                    &crate::types::OpProgress::default(),
                );
            }
        }
    }

    /// Bin items an earlier, interrupted run of the test `tag` left: their origin is one of its
    /// sandboxes (which may be gone by now). Long paths come back from the bin with `\\?\`.
    pub(crate) fn purge_leftovers(tag: &str) {
        let prefix = format!("arke-test-fastbin-{tag}-");
        let Ok(items) = crate::windows::recycle::list() else {
            return;
        };
        let stale: Vec<crate::types::RecycledItem> = items
            .into_iter()
            .filter(|item| {
                let from = arke_core::path::unverbatim(&item.from);
                from.starts_with(crate::windows::long_temp_dir())
                    && from
                        .components()
                        .any(|c| c.as_os_str().to_string_lossy().starts_with(&prefix))
            })
            .collect();
        if !stale.is_empty() {
            purge(&stale);
        }
    }

    /// Items in the bin that came from `dir`.
    pub fn recycled_from(dir: &Path) -> Vec<crate::types::RecycledItem> {
        let here = fs::canonicalize(dir).unwrap();
        crate::windows::recycle::list()
            .unwrap()
            .into_iter()
            .filter(|item| fs::canonicalize(&item.from).ok().as_ref() == Some(&here))
            .collect()
    }

    pub(crate) fn purge(items: &[crate::types::RecycledItem]) {
        assert_eq!(
            crate::windows::fileops::purge_recycled(items, &crate::types::OpProgress::default())
                .map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{Sandbox, purge, recycled_from};
    use super::*;
    use crate::types::{FileOp, OpOutcome, PutBack, Undo};

    /// A bin folder is only used at its own place: not when it is a link, nor when the folder
    /// above it is one. While it is held, neither can be renamed away, and files still go in.
    #[test]
    fn a_held_folder_is_no_link_and_stays_put() {
        let tmp = crate::windows::long_tempdir("arke-test-hold-");
        let root = tmp.path();
        let bin = root.join(r"bin\me");
        fs::create_dir_all(&bin).unwrap();
        let junction = |link: &Path, target: &Path| {
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(made.status.success(), "junction");
        };
        junction(&root.join(r"bin\linked"), &bin);
        junction(&root.join("other"), &root.join("bin"));
        assert!(
            hold_folder(&root.join(r"bin\linked")).is_none(),
            "itself a link"
        );
        assert!(
            hold_folder(&root.join(r"other\me")).is_none(),
            "below a link"
        );
        assert!(hold_folder(&root.join(r"bin\none")).is_none());

        let hold = hold_folder(&bin).expect("a plain folder");
        let owner = owner_of(&hold).expect("an owner");
        assert!(trusted_owner(&owner, &user_sid().unwrap()), "{owner}");
        assert!(fs::rename(&bin, root.join(r"bin\gone")).is_err());
        assert!(fs::rename(root.join("bin"), root.join("away")).is_err());
        fs::write(bin.join("a.txt"), "a").unwrap();
        fs::remove_file(bin.join("a.txt")).unwrap();
        drop(hold);
        fs::rename(&bin, root.join(r"bin\gone")).unwrap();
    }

    #[test]
    fn a_bin_belongs_to_its_user_or_to_windows() {
        let me = "S-1-5-21-1-2-3-1001";
        assert!(trusted_owner(me, me));
        assert!(trusted_owner("S-1-5-18", me));
        assert!(trusted_owner("S-1-5-32-544", me));
        for other in ["S-1-5-21-1-2-3-1002", "S-1-5-32-545", "S-1-1-0", ""] {
            assert!(!trusted_owner(other, me), "{other}");
        }
    }

    #[test]
    fn bin_names_keep_the_name_from_the_last_dot() {
        for (name, kept) in [
            ("a.b.c.txt", ".txt"),
            (".gitignore", ".gitignore"),
            ("noext", ""),
            ("中文 資料夾", ""),
            ("photos.v2", ".v2"),
        ] {
            assert_eq!(bin_extension(Path::new(name)), kept, "{name}");
        }
    }

    #[test]
    fn group_policy_over_the_bin_leaves_it_to_the_engine() {
        assert!(!policy_blocks(None, None), "no policy");
        assert!(!policy_blocks(Some(0), None), "explicitly allowed");
        assert!(policy_blocks(Some(1), None), "bin turned off");
        assert!(policy_blocks(None, Some(5)), "size capped");
        assert!(policy_blocks(None, Some(0)), "capped at nothing");
    }

    #[test]
    fn a_full_bin_makes_room_but_a_batch_never_pushes_out_its_own() {
        let mb = 1024 * 1024;
        assert_eq!(room(0, 0, 10 * mb, 10), Room::Fits, "exactly the maximum");
        assert_eq!(
            room(1, 0, 10 * mb, 10),
            Room::Full { need: 1 },
            "one byte over: older items make room"
        );
        assert_eq!(room(5 * mb, 0, 6 * mb, 10), Room::Full { need: mb });
        assert_eq!(room(0, 0, 10 * mb + 1, 10), Room::TooBig, "over on its own");
        assert_eq!(
            room(0, 0, 1, 0),
            Room::TooBig,
            "a bin of size 0 takes nothing"
        );
        assert_eq!(
            room(9 * mb, 4 * mb, 3 * mb, 10),
            Room::Full { need: 2 * mb },
            "room from items older than this batch"
        );
        assert_eq!(
            room(8 * mb, 8 * mb, 3 * mb, 10),
            Room::TooBig,
            "room would mean pushing out this batch's own items"
        );
        assert_eq!(
            room(u64::MAX, 0, 1, u32::MAX),
            Room::Full {
                need: u64::MAX - u64::from(u32::MAX) * mb
            },
            "no overflow"
        );
    }

    #[test]
    fn record_heads_read_any_version() {
        let path = Path::new(r"C:\x.txt");
        let bytes = encode(2, 10, 0x01DD_735E_EFCE_2ED0, path);
        assert_eq!(
            head(&bytes),
            Some(Head {
                version: 2,
                size: 10,
                deleted: 0x01DD_735E_EFCE_2ED0
            })
        );
        let mut v1 = bytes.clone();
        v1[..8].copy_from_slice(&1i64.to_le_bytes());
        assert_eq!(head(&v1).map(|h| (h.version, h.size)), Some((1, 10)));
        assert_eq!(head(&bytes[..HEAD_LEN]).map(|h| h.size), Some(10));
        assert_eq!(head(&bytes[..HEAD_LEN - 1]), None, "too short");
    }

    #[test]
    fn windows_counting_moved_items_is_checked_once_per_version() {
        let dir = Scratch::new("counted");
        let file = dir.0.join("counted.txt");
        let first = Counted::new(Some(file.clone()), "10.0.19045".into());
        assert!(!first.confirmed() && first.allowed(), "not checked yet");
        first.confirm();
        assert!(first.confirmed());
        let later = Counted::new(Some(file.clone()), "10.0.19045".into());
        assert!(later.confirmed(), "remembered: not checked again");
        let updated = Counted::new(Some(file.clone()), "10.0.26100".into());
        assert!(
            !updated.confirmed(),
            "a new version of Windows is checked again"
        );
        updated.confirm();
        let text = fs::read_to_string(&file).unwrap();
        assert!(lists(&text, "10.0.19045") && lists(&text, "10.0.26100"));

        let failing = Counted::new(Some(file.clone()), "10.0.22631".into());
        failing.fail();
        assert!(
            !failing.allowed() && !failing.confirmed(),
            "off until Arke restarts"
        );
        assert!(
            Counted::new(Some(file), "10.0.22631".into()).allowed(),
            "a failure isn't remembered"
        );
        assert!(!Counted::new(None, "10.0.19045".into()).confirmed());
    }

    /// A count that goes up confirms; one that doesn't is a failure, unless the bin was empty:
    /// the shell may not have noticed its first item yet, which proves nothing.
    #[test]
    fn an_empty_bin_that_counts_nothing_yet_is_unsure() {
        assert_eq!(judge_count(3, [Some(3), None, Some(4)]), Count::Up);
        assert_eq!(judge_count(0, [Some(0), Some(1)]), Count::Up);
        assert_eq!(judge_count(3, [Some(3), Some(3)]), Count::Missed);
        assert_eq!(judge_count(3, [None]), Count::Missed);
        assert_eq!(judge_count(0, [Some(0), Some(0)]), Count::Unsure);
        assert_eq!(judge_count(0, [None, None]), Count::Unsure);
        // Asked lazily: no more once the count went up.
        let mut asked = 0;
        let counts = (1..=5u64).map(|n| {
            asked += 1;
            Some(n)
        });
        assert_eq!(judge_count(1, counts), Count::Up);
        assert_eq!(asked, 2);
    }

    #[test]
    fn version_lists_ignore_blank_lines_and_spaces() {
        assert!(lists(" 10.0.19045 \r\n", "10.0.19045"));
        assert!(!lists("10.0.190451", "10.0.19045"));
        assert!(!lists("", "10.0.19045"));
        assert_eq!(with_version("a\n\n b \n", "c"), "a\nb\nc\n");
        assert_eq!(with_version("", "c"), "c\n");
    }

    #[test]
    fn the_policy_share_replaces_the_bins_own_maximum() {
        let mb = 1024 * 1024;
        assert_eq!(bin_limit(None, None, None), None, "nothing known");
        assert_eq!(bin_limit(Some(10), None, None), Some(10 * mb));
        assert_eq!(bin_limit(Some(0), None, None), Some(0), "a bin of size 0");
        assert_eq!(
            bin_limit(Some(10), Some(5), None),
            None,
            "the policy decides, and the volume size is unknown"
        );
        assert_eq!(bin_limit(None, Some(5), None), None);
        assert_eq!(
            bin_limit(Some(10), Some(5), Some(100 * mb)),
            Some(5 * mb),
            "the policy's share, though smaller"
        );
        assert_eq!(
            bin_limit(Some(1), Some(5), Some(100 * mb)),
            Some(5 * mb),
            "the policy's share, though the bin's own maximum is smaller"
        );
        assert_eq!(
            bin_limit(None, Some(10), Some(1000)),
            Some(100),
            "policy alone"
        );
        assert_eq!(
            bin_limit(None, Some(250), Some(1000)),
            Some(1000),
            "at most the whole drive"
        );
        assert_eq!(
            bin_limit(Some(u32::MAX), None, None),
            Some(u64::from(u32::MAX) * mb),
            "no overflow"
        );
    }

    /// A folder under %TEMP% for tests that only write and list their own files; removed after.
    struct Scratch(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl Scratch {
        fn new(tag: &str) -> Self {
            let guard = crate::windows::long_tempdir(&format!("arke-test-binlimit-{tag}-"));
            Self(guard.path().to_path_buf(), guard)
        }
    }

    #[test]
    fn only_records_of_the_written_version_allow_direct_writes() {
        let judge = |v: &[Option<i64>]| Layout::judge(v.iter().copied());
        assert_eq!(judge(&[]), Layout::Empty);
        assert_eq!(judge(&[Some(2), Some(2)]), Layout::Current);
        assert_eq!(judge(&[Some(2), Some(1)]), Layout::Other);
        assert_eq!(judge(&[Some(3)]), Layout::Other);
        assert_eq!(judge(&[Some(2), None]), Layout::Unreadable);
        assert_eq!(judge(&[None, Some(1)]), Layout::Other, "foreign wins");
        let allowed: Vec<bool> = [
            Layout::Empty,
            Layout::Current,
            Layout::Other,
            Layout::Unreadable,
        ]
        .map(Layout::allows)
        .to_vec();
        assert_eq!(allowed, [true, true, false, false]);
    }

    #[test]
    fn records_are_probed_through_the_injected_read() {
        let sb = Scratch::new("layout-probe");
        let bin = &sb.0;
        for name in ["$IAAAAAA.txt", "$RAAAAAA.txt", "desktop.ini"] {
            fs::write(bin.join(name), "x").unwrap();
        }
        let record = |version: i64| encode(version, 1, 0, Path::new(r"C:\a.txt"));
        assert_eq!(probe_bin(bin, |_| Some(record(2))), Layout::Current);
        assert_eq!(probe_bin(bin, |_| Some(record(1))), Layout::Other);
        assert_eq!(probe_bin(bin, |_| None), Layout::Unreadable);
        assert_eq!(
            probe_bin(bin, |_| Some(vec![2, 0])),
            Layout::Unreadable,
            "too short"
        );
        assert_eq!(
            probe_bin(&bin.join("missing"), |_| Some(record(2))),
            Layout::Unreadable
        );
    }

    #[test]
    fn a_settled_verdict_is_remembered_and_others_are_asked_again() {
        let cache = parking_lot::Mutex::new(std::collections::HashMap::new());
        let asked = std::cell::Cell::new(0);
        let ask = |bin: &str, layout: Layout| {
            layout_allowed(&cache, Path::new(bin), || {
                asked.set(asked.get() + 1);
                layout
            })
        };
        // A foreign version: the engine, and no second read of the bin.
        assert!(!ask(r"C:\bin", Layout::Other));
        assert!(!ask(r"C:\bin", Layout::Current), "cached, not asked");
        assert_eq!(asked.get(), 1);
        // The version written here is remembered per bin.
        assert!(ask(r"D:\bin", Layout::Current));
        assert!(ask(r"D:\bin", Layout::Other), "cached, not asked");
        assert_eq!(asked.get(), 2);
        // Nothing to compare with, or unreadable: asked again each time.
        assert!(ask(r"E:\bin", Layout::Empty));
        assert!(ask(r"E:\bin", Layout::Empty));
        assert!(!ask(r"F:\bin", Layout::Unreadable));
        assert!(!ask(r"F:\bin", Layout::Unreadable));
        assert_eq!(asked.get(), 6);
    }

    /// Ten files of 100 bytes and a subfolder with 500 more.
    fn sized_tree(dir: &Path) {
        for i in 0..10 {
            fs::write(dir.join(format!("f{i}.bin")), [0u8; 100]).unwrap();
        }
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join(r"sub\deep.bin"), [0u8; 500]).unwrap();
    }

    /// Nothing is cancelled.
    const GO_ON: &dyn Fn() -> bool = &|| false;

    #[test]
    fn folder_sizes_stop_listing_once_past_the_limit() {
        let sb = Scratch::new("treesize");
        sized_tree(&sb.0);
        assert_eq!(tree_size(&sb.0, GO_ON), Some(1500));
        let weigh = |room: u64| {
            let weight = weigh(&sb.0, &fs::symlink_metadata(&sb.0).unwrap(), room, GO_ON);
            assert!(weight.plain && weight.whole, "{weight:?}");
            weight.bytes
        };
        assert_eq!(weigh(1500), 1500);
        // Past the limit at the third file of the top folder: no more of its files are counted,
        // and the subfolder (listed after it) never is.
        assert_eq!(weigh(250), 300);
    }

    /// A cancel is looked at before each folder inside an item, and what was counted by then isn't
    /// taken for its size.
    #[test]
    fn a_cancel_ends_the_count_of_a_big_folder() {
        let sb = Scratch::new("stopped");
        sized_tree(&sb.0);
        // Asked for the folder itself, then for `sub`.
        let looks = std::cell::Cell::new(0);
        let stop = || {
            looks.set(looks.get() + 1);
            looks.get() > 1
        };
        let meta = fs::symlink_metadata(&sb.0).unwrap();
        let weight = weigh(&sb.0, &meta, u64::MAX, &stop);
        assert_eq!((weight.bytes, weight.whole), (1000, false));
        assert_eq!(looks.replace(0), 2);
        assert_eq!(item_size(&sb.0, &meta, &stop), None);
        assert_eq!(looks.get(), 2);
    }

    /// What sorting a delete read of its items is what the move would have read: the same size for
    /// a file and a folder, none where the fast path measures none.
    #[test]
    fn sorting_reads_what_the_move_needs() {
        let sb = Scratch::new("sorted");
        sized_tree(&sb.0);
        let cloud = sb.0.join("cloud");
        fs::create_dir(&cloud).unwrap();
        fs::write(cloud.join("online.bin"), [0u8; 50]).unwrap();
        set_attributes(&cloud.join("online.bin"), 0x20 | 0x1000);
        let paths = ["f0.bin", "sub", "cloud", "gone"].map(|name| sb.0.join(name));
        let sorted = Limits::fixed(&sb.0, Some(10_000))
            .sort(&paths, &crate::types::OpProgress::default())
            .unwrap();
        assert!(sorted.over.is_empty() && sorted.windows.is_empty());
        for (item, path) in sorted.fits.iter().zip(&paths) {
            assert_eq!(item.path, *path);
            let now = fs::symlink_metadata(path)
                .ok()
                .map(|meta| item_size(path, &meta, GO_ON));
            assert_eq!(item.read.as_ref().map(|read| read.size), now, "{path:?}");
        }
        let bytes: Vec<u64> = sorted.fits.iter().map(|item| item.bytes).collect();
        assert_eq!(bytes, [100, 500, 50, 0]);
    }

    /// A drive with an item that can't be weighed is Windows' altogether, also for what comes
    /// before that item; what is too big for its bin by itself isn't.
    #[test]
    fn one_item_that_cant_be_weighed_hands_its_drive_to_windows() {
        let sb = Scratch::new("unsure");
        sized_tree(&sb.0);
        // A sync client's, 500 bytes: whether Windows counts them isn't known.
        set_attributes(&sb.0.join(r"sub\deep.bin"), 0x20 | 0x1000);
        fs::write(sb.0.join("big.bin"), [0u8; 600]).unwrap();
        let paths = ["f0.bin", "big.bin", "sub", "f1.bin"].map(|name| sb.0.join(name));
        let sorted = Limits::fixed(&sb.0, Some(550))
            .sort(&paths, &crate::types::OpProgress::default())
            .unwrap();
        assert_eq!(sorted.over, [paths[1].clone()]);
        assert_eq!(
            sorted.windows,
            [paths[0].clone(), paths[2].clone(), paths[3].clone()]
        );
        assert!(sorted.fits.is_empty());
    }

    #[test]
    fn items_over_the_drive_limit_are_too_big_for_the_bin() {
        let sb = Scratch::new("exceeds");
        sized_tree(&sb.0);
        let alone = |limit: Option<u64>, item: &str| {
            Limits::fixed(&sb.0, limit).take(&sb.0.join(item), None, GO_ON)
        };
        assert_eq!(alone(Some(1499), ""), Fit::TooBig, "the folder's total");
        assert_eq!(alone(Some(1500), ""), Fit::Bin(1500), "exactly the limit");
        assert_eq!(alone(Some(1000), "sub"), Fit::Bin(500));
        assert_eq!(alone(Some(99), "f0.bin"), Fit::TooBig, "a file");
        assert_eq!(alone(None, "f0.bin"), Fit::Unsure, "an unknown limit");
        assert_eq!(alone(Some(1000), "missing"), Fit::Bin(0), "gone");
    }

    /// #1132: Windows adds up what one delete gives it, and deletes all of it for good when that
    /// is more than the bin holds, though each item would fit. Only what fits together is given
    /// to it.
    #[test]
    fn items_that_fit_one_by_one_are_held_to_the_limit_together() {
        let sb = Scratch::new("together");
        sized_tree(&sb.0);
        let file = |i: usize| sb.0.join(format!("f{i}.bin"));
        let mut batch = Limits::fixed(&sb.0, Some(350));
        for i in 0..3 {
            assert_eq!(batch.take(&file(i), None, GO_ON), Fit::Bin(100), "{i}");
        }
        assert_eq!(batch.take(&file(3), None, GO_ON), Fit::TooBig);
        // A size counted before is held to it the same.
        assert_eq!(batch.take(&file(5), Some(50), GO_ON), Fit::Bin(50));
        assert_eq!(batch.take(&file(6), Some(1), GO_ON), Fit::TooBig);
    }

    /// #1213: whatever a sync client manages stays with the engine, also when the reparse point is
    /// hidden; the sync root is looked up only when the attributes don't tell, and plain items
    /// outside it still take the fast path.
    #[test]
    fn cloud_items_are_left_to_the_engine_without_a_reparse_point() {
        const ARCHIVE: u32 = 0x20;
        const UNPINNED: u32 = 0x10_0000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
        const RECALL_ON_OPEN: u32 = 0x4_0000;
        const PINNED: u32 = 0x8_0000;
        const OFFLINE: u32 = 0x1000;
        let asked = std::cell::Cell::new(0);
        let ask = |attributes: u32, in_root: bool| {
            kept_back(attributes, || {
                asked.set(asked.get() + 1);
                in_root
            })
        };
        let cloud = [
            ("online-only", ARCHIVE | RECALL_ON_DATA_ACCESS | UNPINNED),
            ("online-only, no pin state", ARCHIVE | RECALL_ON_DATA_ACCESS),
            ("always kept", ARCHIVE | PINNED),
            ("freed up", ARCHIVE | UNPINNED),
            ("offline", ARCHIVE | OFFLINE),
            (
                "folder not filled in",
                FILE_ATTRIBUTE_DIRECTORY | RECALL_ON_OPEN,
            ),
        ];
        for (what, attributes) in cloud {
            assert_eq!(ask(attributes, false), Some(Kept::Cloud), "{what}");
        }
        assert_eq!(
            ask(
                ARCHIVE | FILE_ATTRIBUTE_REPARSE_POINT | RECALL_ON_DATA_ACCESS,
                false
            ),
            Some(Kept::Link),
            "an online-only file whose reparse point shows"
        );
        assert_eq!(ask(FILE_ATTRIBUTE_REPARSE_POINT, false), Some(Kept::Link));
        assert_eq!(asked.get(), 0, "the attributes decided");

        assert_eq!(
            ask(ARCHIVE, true),
            Some(Kept::SyncRoot),
            "a local placeholder"
        );
        assert_eq!(ask(FILE_ATTRIBUTE_DIRECTORY, true), Some(Kept::SyncRoot));
        // Read-only, hidden, system, archive, compressed, not indexed: nothing of the cloud.
        let plain = 0x1 | 0x2 | 0x4 | ARCHIVE | 0x800 | 0x2000;
        assert_eq!(ask(plain, false), None);
        assert_eq!(ask(FILE_ATTRIBUTE_DIRECTORY, false), None);
        assert_eq!(asked.get(), 4);
    }

    /// Sets the attributes of `path` to `attributes`.
    fn set_attributes(path: &Path, attributes: u32) {
        use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
        let wide = windows::core::HSTRING::from(path.as_os_str());
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        unsafe { SetFileAttributesW(&wide, FILE_FLAGS_AND_ATTRIBUTES(attributes)) }.unwrap();
    }

    /// #1213: a folder with a cloud item somewhere inside (here a file marked offline, as a sync
    /// root inside it would hold) isn't measured for the fast path or the bin's limit: the engine
    /// takes it. The same item on its own isn't held against the limit either.
    #[test]
    fn a_folder_holding_a_cloud_item_is_left_to_the_engine() {
        const OFFLINE: u32 = 0x1000;
        let sb = Scratch::new("cloud");
        sized_tree(&sb.0);
        let offline = sb.0.join(r"sub\deep.bin");
        set_attributes(&offline, 0x20 | OFFLINE);
        assert_eq!(tree_size(&sb.0, GO_ON), None);
        assert_eq!(tree_size(&sb.0.join("sub"), GO_ON), None);

        let take =
            |limit: u64, path: &Path| Limits::fixed(&sb.0, Some(limit)).take(path, None, GO_ON);
        let plain = sb.0.join("f0.bin");
        assert_eq!(take(99, &offline), Fit::Unsure, "Windows asks if it must");
        assert_eq!(take(99, &plain), Fit::TooBig);
        // The top folder's files make 1000 bytes, not past the limit yet, so `sub` is listed.
        assert_eq!(take(1000, &sb.0), Fit::Unsure, "Windows asks if it must");
        assert_eq!(
            take(1500, &sb.0),
            Fit::Bin(1500),
            "fits whatever is counted"
        );
        // With plain items after it too, which are never refused for its sake.
        let mut batch = Limits::fixed(&sb.0, Some(550));
        assert_eq!(batch.take(&offline, None, GO_ON), Fit::Bin(500));
        assert_eq!(batch.take(&plain, None, GO_ON), Fit::Unsure);

        // Without the mark it is measured as before.
        set_attributes(&offline, 0x20);
        assert_eq!(tree_size(&sb.0, GO_ON), Some(1500));
        assert_eq!(take(1000, &sb.0), Fit::TooBig);
    }

    /// #1213: a file marked as a sync client's (offline here, with no reparse point, as an
    /// online-only file looks to a process placeholders are disguised for) is never renamed into
    /// the bin: it stays where it is, for the engine.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn an_offline_file_is_left_to_the_engine() {
        let sb = Sandbox::new("offline");
        let file = sb.file("cloud.bin", "1234");
        set_attributes(&file, 0x20 | 0x1000);
        assert_eq!(recycle(&file), None);
        assert!(file.exists());
        assert!(recycled_from(&sb.0).is_empty());
        let declines = test_support::declines();
        assert!(
            declines.iter().any(|d| d.contains("cloud.bin")),
            "{declines:?}"
        );
    }

    /// Against this PC's own OneDrive (`ARKE_LIVE_ONEDRIVE_FILE`, an online-only file in it):
    /// fast recycle leaves it where it is, still online-only, for the engine (#1213).
    #[test]
    #[ignore = "needs a signed-in OneDrive and ARKE_LIVE_ONEDRIVE_FILE"]
    fn a_real_online_only_file_is_left_to_the_engine() {
        use std::os::windows::fs::MetadataExt as _;
        const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        // CI runs this module's ignored tests too, with no OneDrive.
        let Some(file) = std::env::var_os("ARKE_LIVE_ONEDRIVE_FILE").map(PathBuf::from) else {
            return;
        };
        let online_only =
            || std::fs::metadata(&file).unwrap().file_attributes() & RECALL_ON_DATA_ACCESS != 0;
        assert!(online_only(), "not online-only to begin with");
        assert_eq!(recycle(&file), None);
        assert!(file.exists());
        assert!(online_only(), "downloaded");
    }

    #[test]
    fn records_read_back_as_written() {
        let path = Path::new(r"C:\Users\someone\Downloads\big folder.v1");
        let bytes = encode(2, 10, 0x01DD_735E_EFCE_2ED0, path);
        assert_eq!(bytes.len(), 28 + (path.as_os_str().len() + 1) * 2);
        assert_eq!(
            decode(&bytes),
            Some(Record {
                version: 2,
                size: 10,
                deleted: 0x01DD_735E_EFCE_2ED0,
                path: path.display().to_string(),
            })
        );
        assert_eq!(decode(&bytes[..20]), None, "too short");
    }

    /// The layout is checked against what Windows itself writes: a file and a folder recycled
    /// through the engine, their `$I` records decoded and written again, byte for byte.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn records_match_what_windows_writes() {
        let sb = Sandbox::new("layout");
        let file = sb.file("note.txt", "hello");
        sb.file(r"folder.v1\a.bin", "1234567");
        sb.file(r"folder.v1\sub\b.bin", "123");
        let folder = sb.0.join("folder.v1");
        assert_eq!(
            crate::windows::fileops::perform(
                &FileOp::Delete {
                    paths: vec![file, folder],
                    recycle: true,
                },
                None,
                true,
            )
            .map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        let items = recycled_from(&sb.0);
        assert_eq!(items.len(), 2);
        for item in &items {
            let now = Path::new(&item.now);
            let name = now.file_name().unwrap().to_string_lossy();
            let info = now.with_file_name(format!("$I{}", &name[2..]));
            let bytes = fs::read(&info).unwrap();
            let record = decode(&bytes).expect("a version 2 record");
            assert_eq!(record.size, if item.is_dir { 10 } else { 5 });
            assert_eq!(
                encode(
                    record.version,
                    record.size,
                    record.deleted,
                    Path::new(&record.path)
                ),
                bytes,
                "{}",
                item.name
            );
        }
        purge(&items);
    }

    /// The fast path end to end: the folder (a file and a subfolder inside) is in the bin with
    /// the right name, origin and size, then comes back where it was with everything in it, and
    /// leaves no record behind.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn a_folder_goes_to_the_bin_and_comes_back() {
        let sb = Sandbox::new("roundtrip");
        sb.file(r"photos.v2\a.bin", "1234567");
        sb.file(r"photos.v2\sub\b.bin", "123");
        let folder = sb.0.join("photos.v2");
        test_support::settle(&folder);

        let Some(now) = recycle(&folder) else {
            panic!(
                "this drive should take the fast path (fixed NTFS, bin folder present){}",
                test_support::diagnose(&folder)
            );
        };
        assert!(!folder.exists());
        assert!(now.file_name().unwrap().to_string_lossy().starts_with("$R"));
        assert!(now.to_string_lossy().ends_with(".v2"));
        let items = recycled_from(&sb.0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "photos.v2");
        assert!(items[0].is_dir);
        assert_eq!(items[0].size, 10);
        assert_eq!(Path::new(&items[0].now), now);

        let back = Undo::PutBack(vec![PutBack {
            now: items[0].now.clone(),
            parent: sb.0.clone(),
            name: "photos.v2".into(),
        }]);
        assert_eq!(
            crate::windows::fileops::undo(&back, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(
            fs::read_to_string(folder.join(r"sub\b.bin")).unwrap(),
            "123"
        );
        assert!(recycled_from(&sb.0).is_empty(), "no record left behind");
    }

    /// A folder holding a read-only file goes to the bin and comes back with the flag. The rename
    /// into the bin may be refused (then the engine takes it), so only the outcome is checked,
    /// not which of the two did it.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn a_folder_with_a_read_only_file_goes_to_the_bin_and_comes_back() {
        let sb = Sandbox::new("readonly");
        sb.file(r"docs.v2\a.bin", "1234567");
        sb.file(r"docs.v2\sub\b.bin", "123");
        let ro = sb.0.join(r"docs.v2\a.bin");
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();
        let folder = sb.0.join("docs.v2");
        test_support::settle(&folder);

        if recycle(&folder).is_none() {
            assert_eq!(
                engine(vec![folder.clone()]),
                Ok(OpOutcome::Done),
                "the fast path declined it ({:?}) and the engine failed too",
                test_support::declines()
            );
        }
        assert!(!folder.exists());
        let items = recycled_from(&sb.0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "docs.v2");
        assert!(items[0].is_dir);
        assert_eq!(items[0].size, 10);

        let back = Undo::PutBack(vec![PutBack {
            now: items[0].now.clone(),
            parent: sb.0.clone(),
            name: "docs.v2".into(),
        }]);
        assert_eq!(
            crate::windows::fileops::undo(&back, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(
            fs::read_to_string(folder.join(r"sub\b.bin")).unwrap(),
            "123"
        );
        assert!(fs::metadata(&ro).unwrap().permissions().readonly());
        assert!(recycled_from(&sb.0).is_empty(), "no record left behind");
    }

    /// Recycles `path` through the Windows engine (silent), like Arke does without the fast path.
    fn engine(paths: Vec<PathBuf>) -> Result<OpOutcome, String> {
        crate::windows::fileops::perform(
            &FileOp::Delete {
                paths,
                recycle: true,
            },
            None,
            true,
        )
        .map_err(|e| format!("{e} / {e:?}"))
    }

    /// The `$R` name past the six random characters: what Windows keeps of the original name.
    fn suffix(now: &str) -> String {
        Path::new(now).file_name().unwrap().to_string_lossy()[8..].to_owned()
    }

    fn record_of(now: &str) -> Record {
        let now = Path::new(now);
        let name = now.file_name().unwrap().to_string_lossy();
        decode(&fs::read(now.with_file_name(format!("$I{}", &name[2..]))).unwrap()).unwrap()
    }

    /// Builds the same item twice, under `engine` and `fast`, with `build(dir)`.
    fn twin(sb: &Sandbox, build: impl Fn(&Path) -> PathBuf) -> (PathBuf, PathBuf) {
        let engine_dir = sb.0.join("engine");
        let fast_dir = sb.0.join("fast");
        fs::create_dir_all(&engine_dir).unwrap();
        fs::create_dir_all(&fast_dir).unwrap();
        (build(&engine_dir), build(&fast_dir))
    }

    /// Odd names: the bin item keeps the same part of the name, the record the same size and
    /// path as when Windows recycles the same item, and each comes back intact.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn odd_names_end_up_like_windows_puts_them() {
        let sb = Sandbox::new("names");
        let names = [
            ".gitignore",
            "noext",
            "a.b.c.txt",
            "中文 資料夾",
            "emoji 😀.md",
            "UPPER.TXT",
        ];
        for name in names {
            let (engine_item, fast_item) = twin(&sb, |dir| {
                let path = dir.join(name);
                if name.contains('.') {
                    fs::write(&path, "12345").unwrap();
                } else {
                    fs::create_dir_all(path.join("inner")).unwrap();
                    fs::write(path.join("inner").join("x.bin"), "1234567").unwrap();
                }
                path
            });
            assert_eq!(
                engine(vec![engine_item.clone()]),
                Ok(OpOutcome::Done),
                "{name}"
            );
            test_support::settle(&fast_item);
            let fast_now = recycle(&fast_item).unwrap_or_else(|| panic!("{name}: not taken"));
            let by_engine = recycled_from(engine_item.parent().unwrap());
            let by_fast = recycled_from(fast_item.parent().unwrap());
            assert_eq!((by_engine.len(), by_fast.len()), (1, 1), "{name}");
            let (e, f) = (&by_engine[0], &by_fast[0]);
            assert_eq!(suffix(&e.now), suffix(&f.now), "{name}: bin name");
            assert_eq!(
                (e.name.as_str(), e.is_dir, e.size),
                (f.name.as_str(), f.is_dir, f.size)
            );
            let (re, rf) = (record_of(&e.now), record_of(&f.now));
            assert_eq!(re.size, rf.size, "{name}: recorded size");
            assert_eq!(
                re.path.replace(r"\engine\", r"\fast\"),
                rf.path,
                "{name}: recorded path"
            );
            assert_eq!(Path::new(&f.now), fast_now);
            purge(&by_engine);
            let back = Undo::PutBack(vec![PutBack {
                now: f.now.clone(),
                parent: f.from.clone(),
                name: f.name.clone(),
            }]);
            assert_eq!(
                crate::windows::fileops::undo(&back, None, true)
                    .map_err(|e| format!("{e} / {e:?}")),
                Ok(OpOutcome::Done),
                "{name}: restore"
            );
            assert!(fast_item.exists(), "{name}: back in place");
            let _ = fs::remove_dir_all(&fast_item);
            let _ = fs::remove_file(&fast_item);
        }
    }

    /// Items something holds: whatever the engine does with them (move or leave), the fast path
    /// does too, and when it leaves one it leaves no record behind.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    #[expect(
        clippy::print_stderr,
        reason = "a live test run by hand reports what it saw"
    )]
    fn items_in_use_are_treated_like_the_engine_treats_them() {
        use crate::windows::inuse::test_support::lock_in_other_process;
        type Build = fn(&Path) -> PathBuf;
        let sb = Sandbox::new("inuse");
        let cases: [(&str, Build); 2] = [
            ("open file", |dir| {
                let file = dir.join("open.txt");
                fs::write(&file, "x").unwrap();
                file
            }),
            ("folder with an open file", |dir| {
                let folder = dir.join("holder");
                fs::create_dir_all(&folder).unwrap();
                fs::write(folder.join("open.txt"), "x").unwrap();
                folder
            }),
        ];
        for (label, build) in cases {
            let (engine_item, fast_item) = twin(&sb, build);
            let lock = |item: &Path| {
                let target = if item.is_dir() {
                    item.join("open.txt")
                } else {
                    item.to_path_buf()
                };
                lock_in_other_process(&target)
            };
            let engine_lock = lock(&engine_item);
            let _ = engine(vec![engine_item.clone()]);
            let engine_moved = !engine_item.exists();
            drop(engine_lock);

            let fast_lock = lock(&fast_item);
            let records_before = recycled_from(fast_item.parent().unwrap()).len();
            let fast_moved = recycle(&fast_item).is_some();
            drop(fast_lock);
            eprintln!("{label}: engine moved it {engine_moved}, fast path moved it {fast_moved}");
            assert_eq!(
                fast_moved,
                !fast_item.exists(),
                "{label}: answer matches the disk"
            );
            assert_eq!(
                fast_moved, engine_moved,
                "{label}: same outcome as the engine"
            );
            if !fast_moved {
                assert_eq!(
                    recycled_from(fast_item.parent().unwrap()).len(),
                    records_before,
                    "{label}: no record left behind"
                );
            }
            purge(&recycled_from(engine_item.parent().unwrap()));
            purge(&recycled_from(fast_item.parent().unwrap()));
        }
    }

    /// A folder with a junction to somewhere else goes to the bin with the junction, and the
    /// place it points to keeps its files; a junction on its own is left to the engine.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn links_go_with_their_folder_and_their_targets_stay() {
        let sb = Sandbox::new("links");
        let outside = sb.file(r"outside\keep.txt", "keep");
        let folder = sb.0.join("project");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();
        let junction = |link: &Path, target: &Path| {
            let ok = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "junction");
        };
        junction(&folder.join("linked"), outside.parent().unwrap());
        let alone = sb.0.join("alone");
        junction(&alone, outside.parent().unwrap());

        assert_eq!(
            recycle(&alone),
            None,
            "a junction itself stays with the engine"
        );
        assert!(alone.exists());
        test_support::settle(&folder);
        let now = recycle(&folder).expect("the folder is taken");
        assert_eq!(
            fs::read_to_string(&outside).unwrap(),
            "keep",
            "target untouched"
        );
        let items = recycled_from(&sb.0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].size, 1, "the link's target isn't counted");
        assert_eq!(Path::new(&items[0].now), now);
        let back = Undo::PutBack(vec![PutBack {
            now: items[0].now.clone(),
            parent: sb.0.clone(),
            name: "project".into(),
        }]);
        assert_eq!(
            crate::windows::fileops::undo(&back, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(
            fs::read_to_string(folder.join(r"linked\keep.txt")).unwrap(),
            "keep",
            "the link still points where it did"
        );
        let _ = fs::remove_dir(folder.join("linked"));
        let _ = fs::remove_dir(&alone);
    }

    /// Sizes Windows records for files with an alternate data stream, and hidden and system
    /// ones (not read-only: the engine in silent mode refuses read-only system files, where a
    /// real delete asks), match what the fast path records.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn recorded_sizes_match_windows_for_streams_and_attributes() {
        let sb = Sandbox::new("sizes");
        let (engine_item, fast_item) = twin(&sb, |dir| {
            let folder = dir.join("mixed");
            fs::create_dir_all(&folder).unwrap();
            let plain = folder.join("plain.txt");
            fs::write(&plain, "12345").unwrap();
            fs::write(folder.join("plain.txt:extra"), vec![b'x'; 1000]).unwrap();
            let flagged = folder.join("flagged.txt");
            fs::write(&flagged, "123").unwrap();
            let ok = std::process::Command::new("attrib")
                .args(["+h", "+s"])
                .arg(&flagged)
                .status()
                .unwrap()
                .success();
            assert!(ok, "attrib");
            folder
        });
        assert_eq!(
            engine(vec![engine_item.clone()]),
            Ok(OpOutcome::Done),
            "the engine refused the folder; what is in it:{}{}",
            test_support::describe_tree(&engine_item),
            test_support::diagnose(&engine_item)
        );
        test_support::settle(&fast_item);
        recycle(&fast_item).expect("taken");
        let e = &recycled_from(engine_item.parent().unwrap())[0];
        let f = &recycled_from(fast_item.parent().unwrap())[0];
        assert_eq!(record_of(&e.now).size, record_of(&f.now).size);
        purge(&recycled_from(engine_item.parent().unwrap()));
        purge(&recycled_from(fast_item.parent().unwrap()));
    }

    /// A folder whose own path is longer than MAX_PATH: the fast path takes it only if the engine
    /// can too, and then it comes back.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    #[expect(
        clippy::print_stderr,
        reason = "a live test run by hand reports what it saw"
    )]
    fn long_paths_follow_the_engine() {
        let sb = Sandbox::new("long");
        let deep = |dir: &Path| -> PathBuf {
            let mut path = arke_core::path::verbatim(dir);
            for _ in 0..6 {
                path.push("a".repeat(45));
            }
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("x.txt"), "x").unwrap();
            path
        };
        let (engine_item, fast_item) = twin(&sb, deep);
        assert!(arke_core::path::unverbatim(&fast_item).as_os_str().len() > 260);
        let engine_result = engine(vec![arke_core::path::unverbatim(&engine_item)]);
        let engine_moved = !engine_item.exists();
        let fast_now = recycle(&arke_core::path::unverbatim(&fast_item));
        eprintln!("engine: {engine_result:?}, moved {engine_moved}; fast: {fast_now:?}");
        assert_eq!(
            fast_now.is_some(),
            engine_moved,
            "same outcome as the engine"
        );
        if let Some(now) = fast_now {
            let back = Undo::PutBack(vec![PutBack {
                now: now.to_string_lossy().into_owned(),
                parent: arke_core::path::unverbatim(fast_item.parent().unwrap()),
                name: "a".repeat(45),
            }]);
            assert_eq!(
                crate::windows::fileops::undo(&back, None, true).map_err(|e| e.to_string()),
                Ok(OpOutcome::Done),
                "restores"
            );
            assert!(fast_item.join("x.txt").exists());
        }
        purge(&recycled_from(engine_item.parent().unwrap()));
    }

    /// Many items at once from several threads (as with two windows deleting together): each gets
    /// its own names in the bin, nothing overwrites anything, and every one comes back.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn many_at_once_each_get_their_own_place() {
        const ITEMS: usize = 40;
        let sb = Sandbox::new("together");
        let items: Vec<PathBuf> = (0..ITEMS)
            .map(|i| {
                let dir = sb.0.join(format!("item{i:02}.dat"));
                fs::create_dir_all(&dir).unwrap();
                fs::write(dir.join("body.txt"), format!("item {i}")).unwrap();
                dir
            })
            .collect();
        for item in &items {
            test_support::settle(item);
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let done = parking_lot::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let now = recycle(item);
                        done.lock().push((item.clone(), now));
                    }
                });
            }
        });
        let done = done.into_inner();
        assert!(
            done.iter().all(|(_, now)| now.is_some()),
            "all taken ({} of {ITEMS} were){}",
            done.iter().filter(|(_, now)| now.is_some()).count(),
            test_support::diagnose(&sb.0)
        );
        let mut places: Vec<&PathBuf> = done.iter().filter_map(|(_, now)| now.as_ref()).collect();
        places.sort();
        places.dedup();
        assert_eq!(places.len(), ITEMS, "every item has its own place");
        assert_eq!(
            recycled_from(&sb.0).len(),
            ITEMS,
            "and Windows lists them all"
        );

        let back = Undo::PutBack(
            recycled_from(&sb.0)
                .into_iter()
                .map(|item| PutBack {
                    now: item.now,
                    parent: sb.0.clone(),
                    name: item.name,
                })
                .collect(),
        );
        assert_eq!(
            crate::windows::fileops::undo(&back, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        for (i, item) in items.iter().enumerate() {
            assert_eq!(
                fs::read_to_string(item.join("body.txt")).unwrap(),
                format!("item {i}"),
                "each back with its own contents"
            );
        }
        assert!(recycled_from(&sb.0).is_empty());
    }

    /// Timing against the engine on the same kind of folder. Run with
    /// `cargo test -p arke-app --bin arke fast_recycle_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark: writes 20,000 files to %TEMP% and uses the Recycle Bin"]
    #[expect(
        clippy::print_stderr,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn fast_recycle_timing() {
        let sb = Sandbox::new("timing");
        let dir = sb.0.join("many");
        fs::create_dir_all(&dir).unwrap();
        for i in 0..20_000 {
            fs::write(dir.join(format!("f{i:05}.txt")), b"x").unwrap();
        }
        let started = std::time::Instant::now();
        let now = recycle(&dir);
        eprintln!(
            "fast recycle of 20,000 files: {:?} (to {now:?})",
            started.elapsed()
        );
        assert!(now.is_some());
        purge(&recycled_from(&sb.0));
    }

    /// `count` small files named `arke-test-<tag>-NNNNN.txt` directly in the sandbox.
    fn loose_files(sb: &Sandbox, tag: &str, count: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|i| {
                let path = sb.0.join(format!("arke-test-{tag}-{i:05}.txt"));
                fs::write(&path, b"x").unwrap();
                path
            })
            .collect()
    }

    /// Deletes `paths` to the bin the way Arke's own progress does it.
    fn delete_tracked(
        paths: Vec<PathBuf>,
        progress: &std::sync::Arc<crate::types::OpProgress>,
    ) -> (Result<OpOutcome, String>, Option<Undo>) {
        set_enabled(true);
        let (result, undo) = crate::windows::fileops::perform_tracked(
            &FileOp::Delete {
                paths,
                recycle: true,
            },
            None,
            progress,
        );
        (result.map_err(|e| e.to_string()), undo)
    }

    /// Many loose files in one delete: what Windows reports about the bin (a call that lists the
    /// whole bin) is asked for once per drive, not three times per file.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn loose_files_ask_about_the_bin_once() {
        const FILES: usize = 30;
        let sb = Sandbox::new("batch");
        let files = loose_files(&sb, "batch", FILES);
        let progress = std::sync::Arc::default();
        let before = BIN_QUERIES.load(Ordering::Relaxed);
        let (result, undo) = delete_tracked(files.clone(), &progress);
        let queries = BIN_QUERIES.load(Ordering::Relaxed) - before;
        let binned = recycled_from(&sb.0);
        purge(&binned);
        assert_eq!(result, Ok(OpOutcome::Done));
        assert_eq!(binned.len(), FILES, "all of them in the bin");
        assert!(files.iter().all(|f| !f.exists()));
        assert!(matches!(undo, Some(Undo::PutBack(items)) if items.len() == FILES));
        assert!(queries <= 2, "{queries} bin queries for {FILES} files");
    }

    /// Cancel stops the fast path before the next item, like it stops the engine.
    #[test]
    #[ignore = "uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    fn cancel_stops_the_fast_path() {
        let sb = Sandbox::new("cancel");
        let files = loose_files(&sb, "cancel", 5);
        let progress = std::sync::Arc::<crate::types::OpProgress>::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let (result, _) = delete_tracked(files.clone(), &progress);
        let binned = recycled_from(&sb.0);
        purge(&binned);
        assert_eq!(result, Ok(OpOutcome::Cancelled));
        assert!(binned.is_empty(), "{} went to the bin", binned.len());
        assert!(files.iter().all(|f| f.exists()));
    }

    /// Timing for 20,000 loose files in one delete. Run with
    /// `cargo test -p arke-app --bin arke loose_files_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark: writes 20,000 files to %TEMP% and uses the Recycle Bin"]
    #[expect(
        clippy::print_stderr,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn loose_files_timing() {
        const FILES: usize = 20_000;
        let sb = Sandbox::new("loose");
        let files = loose_files(&sb, "loose", FILES);
        let progress = std::sync::Arc::default();
        let before = BIN_QUERIES.load(Ordering::Relaxed);
        let started = std::time::Instant::now();
        let (result, _) = delete_tracked(files, &progress);
        let took = started.elapsed();
        let queries = BIN_QUERIES.load(Ordering::Relaxed) - before;
        eprintln!(
            "fast recycle of {FILES} loose files: {took:?}, {queries} bin queries, {result:?}"
        );
        eprintln!("{}", LAST_STEPS.lock());
        let binned = recycled_from(&sb.0);
        eprintln!("{} in the bin; purging them", binned.len());
        purge(&binned);
        assert_eq!(result, Ok(OpOutcome::Done));
    }

    /// What a delete costs where everything fits the bin: one file, 1,000 files, a folder of 20,000
    /// files on its own and with a file beside it (#1132: several items are sized before any of
    /// them moves). Run alone, with fast recycle on and off, before and after a change:
    /// `cargo nextest run -p arke-platform --run-ignored only --no-capture
    /// -E "test(everything_fits_timing)"`.
    #[test]
    #[ignore = "benchmark: writes files to %TEMP% and uses the Recycle Bin"]
    #[expect(
        clippy::print_stderr,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn everything_fits_timing() {
        const ROUNDS: usize = 5;
        // Folders of 200 files each.
        let tree = |sb: &Sandbox, name: &str| {
            let top = sb.0.join(name);
            for folder in 0..100 {
                let dir = top.join(format!("d{folder:03}"));
                fs::create_dir_all(&dir).unwrap();
                for i in 0..200 {
                    fs::write(dir.join(format!("f{i:03}.txt")), b"x").unwrap();
                }
            }
            top
        };
        let timed =
            |what: &str, rounds: usize, fast: bool, make: &dyn Fn(&Sandbox) -> Vec<PathBuf>| {
                let mut took = Vec::new();
                for _ in 0..rounds {
                    let sb = Sandbox::new("fits");
                    let paths = make(&sb);
                    set_enabled(fast);
                    let progress = std::sync::Arc::default();
                    let started = std::time::Instant::now();
                    let (result, _) = crate::windows::fileops::perform_tracked(
                        &FileOp::Delete {
                            paths,
                            recycle: true,
                        },
                        None,
                        &progress,
                    );
                    took.push(started.elapsed());
                    assert!(matches!(result, Ok(OpOutcome::Done)));
                    purge(&recycled_from(&sb.0));
                }
                took.sort();
                eprintln!(
                    "{what}, fast recycle {}: median {:?}, best {:?}",
                    if fast { "on" } else { "off" },
                    took[took.len() / 2],
                    took[0]
                );
            };
        for fast in [true, false] {
            timed("1 file", ROUNDS, fast, &|sb| loose_files(sb, "fits", 1));
            timed("1,000 files", ROUNDS, fast, &|sb| {
                loose_files(sb, "fits", 1_000)
            });
        }
        // The engine visits every file itself, which is what fast recycle is there to avoid.
        timed("a folder of 20,000 files", 3, true, &|sb| {
            vec![tree(sb, "arke-test-many")]
        });
        timed("that folder and a file", 3, true, &|sb| {
            let mut paths = loose_files(sb, "fits", 1);
            paths.push(tree(sb, "arke-test-many"));
            paths
        });
    }

    /// The same kind of delete through the Windows engine, for comparison (fewer files: the
    /// engine is slower). Run alone, like `loose_files_timing`: it turns fast recycle off.
    #[test]
    #[ignore = "benchmark: uses the real Recycle Bin (only this test's own temp items, purged at the end)"]
    #[expect(
        clippy::print_stderr,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn engine_loose_files_timing() {
        const FILES: usize = 2_000;
        let sb = Sandbox::new("engine-loose");
        let files = loose_files(&sb, "engine-loose", FILES);
        let progress = std::sync::Arc::default();
        set_enabled(false);
        let started = std::time::Instant::now();
        let (result, _) = crate::windows::fileops::perform_tracked(
            &FileOp::Delete {
                paths: files,
                recycle: true,
            },
            None,
            &progress,
        );
        let took = started.elapsed();
        eprintln!(
            "engine recycle of {FILES} loose files: {took:?}, {:?}",
            result.as_ref().map_err(ToString::to_string)
        );
        let binned = recycled_from(&sb.0);
        eprintln!("{} in the bin; purging them", binned.len());
        purge(&binned);
        assert!(result.is_ok());
    }
}
