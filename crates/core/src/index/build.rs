// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Building an index: walking the roots or adding a whole-volume listing, and refreshing an old
//! index by listing again only the folders that may have changed.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use super::storage::{Column, NAME_CHUNK, Names, entry_name};
use super::{
    ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_NOT_HERE, ATTR_SYSTEM, BuildProgress, BuildRules, FLAG_CLOUD,
    FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_PRUNED, IN_SKIPPED, Index, Lister, NO_PARENT, Node,
    RULE_SKIPPED, RootDrive, RootFailure, SKIPPED_CLUSTER, SKIPPED_UNKNOWN, SKIPPED_WORDS,
    attr_byte, cloud_file, descends_into, is_skipped_dir, lists_into, path_key, roots_label,
    unix_secs,
};
use crate::entry::{Entry, EntryKind};
use crate::fs::Fs;
use crate::journal::{LISTED_ROOT, Listed};

/// Folder listings at most waiting for the walk's collector (#1242): more than the listers have in
/// flight at once, so they rarely wait, but a slow collector doesn't let a whole drive pile up.
const LISTINGS_WAITING: usize = 256;

/// What a folder path waiting to be listed holds, as counted against the memory budget.
fn path_bytes(path: &Path) -> usize {
    path.as_os_str().len() + size_of::<PathBuf>() + size_of::<u32>()
}

/// A folder to list: its node id and path.
type Folder = (u32, PathBuf);

/// The lane of the threads shared by every root without a seek penalty ([`RootDrive::Parallel`]).
pub(super) const SHARED_LANE: usize = 0;

/// Which lane lists each of `roots` roots' folders during a walk, given their `drives` (same
/// order; a root past their end is [`RootDrive::Parallel`]): [`SHARED_LANE`], or one lane per
/// hard disk, numbered from 1 in the order the disks first come up, so roots on the same disk
/// share one. Also returns the disks, lane `k` being disk `k - 1`.
pub(super) fn plan_lanes(drives: &[RootDrive], roots: usize) -> (Vec<usize>, Vec<String>) {
    let mut disks: Vec<String> = Vec::new();
    let lanes = (0..roots)
        .map(|i| match drives.get(i) {
            Some(RootDrive::Seeking(disk)) => {
                let k = disks.iter().position(|d| d == disk).unwrap_or_else(|| {
                    disks.push(disk.clone());
                    disks.len() - 1
                });
                k + 1
            }
            Some(RootDrive::Parallel) | None => SHARED_LANE,
        })
        .collect();
    (lanes, disks)
}

/// How many threads list `lane`'s folders: `threads` for the shared lane, one for a hard disk
/// (two reads at once make its heads seek back and forth between them).
pub(super) fn lane_threads(lane: usize, threads: usize) -> usize {
    if lane == SHARED_LANE {
        threads.max(1)
    } else {
        1
    }
}

/// Where the folders still to list wait during a walk (#1329).
struct Lanes {
    /// The shared lane: its threads take folders in the order they were found, several at once.
    shared: flume::Sender<Folder>,
    /// One per hard disk, lane `k + 1` being `disks[k]`.
    disks: Vec<DiskLane>,
}

/// A hard disk's folders, listed one at a time by a thread of its own.
struct DiskLane {
    /// To its thread, one folder at a time.
    tx: flume::Sender<Folder>,
    /// Folders waiting, the next one last: a stack, so the walk goes depth first, through one
    /// folder's subfolders before the next folder's, and through one root before the next.
    waiting: Vec<Folder>,
    /// Its thread is listing a folder.
    busy: bool,
}

impl Lanes {
    /// The lanes for `disks` hard disks, with the receiving end of each lane and how many
    /// threads take from it ([`lane_threads`]).
    fn new(disks: usize, threads: usize) -> (Self, Vec<(usize, flume::Receiver<Folder>, usize)>) {
        let (shared, rx) = flume::unbounded();
        let mut receivers = vec![(SHARED_LANE, rx, lane_threads(SHARED_LANE, threads))];
        let disks = (1..=disks)
            .map(|lane| {
                let (tx, rx) = flume::unbounded();
                receivers.push((lane, rx, lane_threads(lane, threads)));
                DiskLane {
                    tx,
                    waiting: Vec::new(),
                    busy: false,
                }
            })
            .collect();
        (Self { shared, disks }, receivers)
    }

    /// Queues `found` on `lane`, in the order they were found (a listing's subfolders, or the
    /// roots of the lane): the first of them is listed first.
    fn add(&mut self, lane: usize, found: Vec<Folder>) {
        match lane.checked_sub(1).and_then(|k| self.disks.get_mut(k)) {
            Some(disk) => disk.waiting.extend(found.into_iter().rev()),
            None => {
                for folder in found {
                    let _ = self.shared.send(folder);
                }
            }
        }
    }

    /// `lane`'s thread is done with the folder it was listing.
    fn done(&mut self, lane: usize) {
        if let Some(disk) = lane.checked_sub(1).and_then(|k| self.disks.get_mut(k)) {
            disk.busy = false;
        }
    }

    /// Hands each hard disk's thread that is free its next folder. With `stop` (cancelled, or
    /// past the item limit or the memory budget) the folders waiting are dropped instead, as the
    /// shared threads would list them as empty. Returns how many folders were dropped and their
    /// [`path_bytes`].
    fn dispatch(&mut self, stop: bool) -> (usize, usize) {
        let mut dropped = (0, 0);
        for disk in &mut self.disks {
            if stop {
                dropped.0 += disk.waiting.len();
                dropped.1 += disk
                    .waiting
                    .iter()
                    .map(|(_, path)| path_bytes(path))
                    .sum::<usize>();
                disk.waiting.clear();
                continue;
            }
            if disk.busy {
                continue;
            }
            if let Some(next) = disk.waiting.pop() {
                let bytes = path_bytes(&next.1);
                if disk.tx.send(next).is_ok() {
                    disk.busy = true;
                } else {
                    dropped.0 += 1;
                    dropped.1 += bytes;
                }
            }
        }
        dropped
    }
}

/// Where a walk stays inside its roots. On Unix a root's folders on another file system (a disk
/// mounted below it, `/proc`, `/sys`) are not entered, and never `/proc`, `/sys`, `/dev` or
/// `/run`, whatever they are mounted from; on Windows nothing is held back. The exception is a
/// btrfs file system, whose subvolumes each have a device number of their own: the subvolumes of
/// the root's file system that are mounted below the root are entered (once each, never
/// snapshots or the top level), see `mounts::Mounts::walk_plan`. Linux's tree watcher
/// keeps to the same folders (`tree_watch.rs`).
pub(crate) struct Boundary {
    /// Each root with what is on it; roots that can't be read are left out.
    #[cfg(unix)]
    roots: Vec<Scope>,
}

/// One root of a [`Boundary`].
#[cfg(unix)]
struct Scope {
    root: PathBuf,
    /// The devices (`st_dev`) the walk may be on: the root's, and those of the subvolumes mounted
    /// below it that it enters.
    devs: Vec<u64>,
    /// Mount points below the root that show what the walk reaches anyway, or must stay out
    /// (see `mounts::WalkPlan::skip`). Usually empty.
    skip: std::collections::HashSet<PathBuf>,
}

#[cfg(unix)]
impl Boundary {
    /// Reads the mount table once for all the folders the walk will ask about.
    pub(crate) fn of(roots: &[PathBuf]) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        let table = crate::mounts::Mounts::read().unwrap_or_default();
        let dev_of = |dir: &Path| std::fs::metadata(dir).ok().map(|m| m.dev());
        let roots = roots
            .iter()
            .filter_map(|root| {
                let mut devs = vec![dev_of(root.as_path())?];
                let plan = table.walk_plan(root);
                devs.extend(
                    plan.enter
                        .iter()
                        .filter_map(|point| dev_of(point.as_path())),
                );
                Some(Scope {
                    root: root.clone(),
                    devs,
                    skip: plan.skip.into_iter().collect(),
                })
            })
            .collect();
        Self { roots }
    }

    /// Whether the folder at `dir` is not listed: it is one of the system's own, or on another
    /// file system than the root holding it. A path that doesn't exist on disk (a fake file
    /// system in tests) is entered.
    pub(crate) fn stops(&self, dir: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let Some(scope) = self
            .roots
            .iter()
            .filter(|s| dir.starts_with(&s.root))
            .max_by_key(|s| s.root.as_os_str().len())
        else {
            return false;
        };
        if dir == scope.root {
            return false;
        }
        crate::mounts::SYSTEM_FOLDERS
            .iter()
            .any(|system| dir == Path::new(system))
            || (!scope.skip.is_empty() && scope.skip.contains(dir))
            || std::fs::symlink_metadata(dir).is_ok_and(|m| !scope.devs.contains(&m.dev()))
    }
}

#[cfg(not(unix))]
impl Boundary {
    fn of(_roots: &[PathBuf]) -> Self {
        Self {}
    }

    #[expect(
        clippy::unused_self,
        reason = "called as on Unix, where the roots decide"
    )]
    fn stops(&self, _dir: &Path) -> bool {
        false
    }
}

/// One folder's listing during a walk.
enum Listing {
    Complete(Vec<Entry>),
    /// The listing ended with an error partway (the connection dropped): what came before.
    Incomplete(Vec<Entry>),
    /// The folder couldn't be listed at all, and why.
    Failed(RootFailure),
}

impl Listing {
    fn of(listed: io::Result<crate::fs::DirIter>) -> Self {
        let iter = match listed {
            Ok(iter) => iter,
            Err(err) => return Self::Failed(RootFailure::of(&err)),
        };
        let mut entries = Vec::new();
        let mut failed = None;
        for item in iter {
            match item {
                Ok(entry) => entries.push(entry),
                Err(err) => failed = Some(RootFailure::of(&err)),
            }
        }
        match failed {
            None => Self::Complete(entries),
            // Not one item before the error: that is no empty folder.
            Some(why) if entries.is_empty() => Self::Failed(why),
            Some(_) => Self::Incomplete(entries),
        }
    }
}

/// The previous index during [`Index::refresh`]: which of its folders each new folder is, and
/// what they held.
struct Reuse<'a> {
    old: &'a Index,
    /// Children of old node `p`: `kids[offsets[p]..offsets[p + 1]]` (a merged index appends
    /// changed items at the end, so children aren't always next to each other).
    offsets: Vec<u32>,
    kids: Vec<u32>,
    /// New folder id -> the same folder in `old`.
    old_of: HashMap<u32, u32>,
    /// Folder times (Unix seconds) from this on aren't trusted: the folder may have changed in
    /// the same second `old` listed it, by the server's clock, which may be off from this one
    /// (see [`CLOCK_MARGIN`]).
    trusted_before: u32,
    /// Folders (lowercase full paths) listed again whatever their time says: changes were seen
    /// in them since `old` was built.
    relist: HashSet<String>,
}

/// How far a file server's clock may be off from this one: folders changed this close to the
/// last walk are listed again.
const CLOCK_MARGIN: u64 = 60 * 60;
/// `FILE_ATTRIBUTE_REPARSE_POINT`: such a folder (a DFS link, a mount point) may show another
/// folder's contents without its own time ever changing.
const ATTR_REPARSE_POINT: u32 = 0x400;

impl<'a> Reuse<'a> {
    fn new(old: &'a Index, relist: &[PathBuf]) -> Self {
        let n = old.nodes.len();
        let mut offsets = vec![0u32; n + 1];
        for node in old.nodes.iter() {
            if let Some(slot) = offsets.get_mut(node.parent() as usize + 1) {
                *slot += 1;
            }
        }
        for i in 1..=n {
            offsets[i] += offsets[i - 1];
        }
        let mut fill = offsets.clone();
        let mut kids = vec![0u32; offsets[n] as usize];
        for (i, node) in old.nodes.iter().enumerate() {
            if let Some(at) = fill.get_mut(node.parent() as usize) {
                kids[*at as usize] = u32::try_from(i).unwrap_or(NO_PARENT);
                *at += 1;
            }
        }
        Self {
            old,
            offsets,
            kids,
            old_of: HashMap::new(),
            trusted_before: u32::try_from(old.built_at.saturating_sub(CLOCK_MARGIN))
                .unwrap_or(u32::MAX),
            relist: relist.iter().map(|p| path_key(p)).collect(),
        }
    }

    fn children(&self, old: u32) -> &[u32] {
        let i = old as usize;
        &self.kids[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    /// New root `id` is `old`'s root of the same name.
    fn add_root(&mut self, id: u32, name: &str) {
        let old = self.old;
        if let Some(was) = old
            .nodes
            .iter()
            .position(|n| n.parent() == NO_PARENT && old.name(n) == name)
        {
            self.old_of
                .insert(id, u32::try_from(was).unwrap_or(NO_PARENT));
        }
    }

    /// What the old copy of new folder `parent` held, by name (empty if it had none).
    fn children_by_name(&self, parent: u32) -> HashMap<&'a str, u32> {
        let old = self.old;
        self.old_of.get(&parent).map_or_default(|&was| {
            self.children(was)
                .iter()
                .map(|&c| (old.name(&old.nodes[c as usize]), c))
                .collect()
        })
    }

    /// New folders (id, old id) that are being listed again.
    fn listing(&mut self, listed: &[(u32, u32)]) {
        self.old_of.extend(listed.iter().copied());
    }

    /// Whether folder `entry`, just listed in its parent, still holds what old node `was` holds:
    /// a plain folder there too, its time unchanged (and from before `old` was walked), with no
    /// subfolders that were walked into, and not empty (a folder that couldn't be listed looks
    /// empty, so empty ones are always listed again).
    fn unchanged_leaf(&self, was: u32, entry: &Entry, path: &Path) -> bool {
        let old = self.old;
        let i = was as usize;
        let mtime = entry
            .modified
            .map_or(0, |t| u32::try_from(unix_secs(t)).unwrap_or(u32::MAX));
        let walked = |n: &Node| n.flags() & (FLAG_DIR | FLAG_LINK | FLAG_PRUNED) == FLAG_DIR;
        let kids = self.children(was);
        entry.kind == EntryKind::Dir
            && entry.attributes & ATTR_REPARSE_POINT == 0
            && walked(&old.nodes[i])
            && mtime != 0
            && mtime < self.trusted_before
            && old.mtimes[i] == mtime
            && !kids.is_empty()
            && !kids.iter().any(|&c| walked(&old.nodes[c as usize]))
            && (self.relist.is_empty() || !self.relist.contains(&path_key(path)))
    }

    /// The old copy of new folder `id`, if there is one.
    fn old_of(&self, id: u32) -> Option<u32> {
        self.old_of.get(&id).copied()
    }

    /// Copies everything below old folder `was` (any depth) under new folder `id`, for a folder
    /// that couldn't be listed this time; returns how many. Folders `rules` exclude by now come
    /// without their contents.
    fn copy_subtree(&self, was: u32, id: u32, index: &mut Index, rules: &BuildRules) -> usize {
        let old = self.old;
        let mut queue = std::collections::VecDeque::from([(was, id)]);
        let mut copied = 0;
        while let Some((was, id)) = queue.pop_front() {
            for &c in self.children(was) {
                let node = old.nodes[c as usize];
                let i = c as usize;
                let Some(new) = index.push_item(
                    id,
                    old.name(&node),
                    node.flags(),
                    old.size(i),
                    old.mtimes[i],
                    old.attrs[i],
                ) else {
                    continue;
                };
                copied += 1;
                if node.flags() & (FLAG_DIR | FLAG_LINK | FLAG_PRUNED) == FLAG_DIR {
                    let skipped = rules.skips_folder(
                        &old.name(&node).to_lowercase(),
                        || index.path_of(new),
                        |marks| {
                            self.children(was).iter().any(|&s| {
                                let sibling = old.nodes[s as usize];
                                sibling.flags() & FLAG_DIR == 0
                                    && marks(&old.name(&sibling).to_lowercase())
                            })
                        },
                    );
                    if skipped {
                        index.nodes.owned()[new as usize].add_flags(FLAG_PRUNED);
                    } else {
                        queue.push_back((c, new));
                    }
                }
            }
        }
        copied
    }

    /// Copies old folder `was`'s contents under new folder `id`; returns how many.
    fn copy_children(&self, was: u32, id: u32, index: &mut Index) -> usize {
        let old = self.old;
        let kids = self.children(was);
        for &c in kids {
            let c = c as usize;
            let node = old.nodes[c];
            index.push_item(
                id,
                old.name(&node),
                node.flags(),
                old.size(c),
                old.mtimes[c],
                old.attrs[c],
            );
        }
        kids.len()
    }
}

impl Index {
    /// Walks `roots` to build the index with `threads` listing in parallel. Setting `cancel` stops
    /// early and returns what was gathered. `thread_init` runs at the start of each walker thread
    /// (the app lowers I/O priority there).
    pub fn build(
        fs: &dyn Fs,
        roots: &[PathBuf],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        skip_build_dirs: bool,
    ) -> Self {
        Self::build_listed(
            fs,
            roots,
            threads,
            cancel,
            progress,
            thread_init,
            &BuildRules {
                skip_build_dirs,
                ..BuildRules::default()
            },
            &|_, _| Err(io::ErrorKind::Unsupported.into()),
        )
    }

    /// Like [`Index::build`], but each root is first offered to `list` (the background service
    /// reads the MFT and lists a whole drive in seconds). Roots it can't list (no service, not
    /// NTFS, failure midway) are walked.
    pub fn build_listed(
        fs: &dyn Fs,
        roots: &[PathBuf],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        rules: &BuildRules,
        list: Lister,
    ) -> Self {
        Self::walk(
            fs,
            roots,
            &[],
            threads,
            cancel,
            progress,
            thread_init,
            rules,
            list,
            None,
            None,
        )
    }

    /// Like [`Index::build_listed`], but the roots it walks on a hard disk (`drives`, in the
    /// order of `roots`) are walked by one thread per disk, depth first and one root of a disk
    /// after the other ([`RootDrive::Seeking`]); the others share the `threads` as before. A root
    /// that is away ([`RootFailure::Away`]) gets what `keep`, the index this one replaces, has
    /// below it; one that is denied stays empty.
    #[expect(
        clippy::too_many_arguments,
        reason = "build_listed's inputs, the drives the roots are on and the index it replaces"
    )]
    pub fn build_on_drives(
        fs: &dyn Fs,
        roots: &[PathBuf],
        drives: &[RootDrive],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        rules: &BuildRules,
        list: Lister,
        keep: Option<&Self>,
    ) -> Self {
        Self::walk(
            fs,
            roots,
            drives,
            threads,
            cancel,
            progress,
            thread_init,
            rules,
            list,
            None,
            keep,
        )
    }

    /// Whether the walk behind `progress` couldn't list one of its roots
    /// ([`BuildProgress::failed_roots`] says which and why).
    pub fn roots_failed(progress: &BuildProgress) -> bool {
        !progress.failed_roots.lock().is_empty()
    }

    /// Walks `old`'s roots again, but takes a folder's contents from `old` instead of listing it
    /// when they can't have changed: a folder without subfolders whose modified time is the same
    /// as when `old` listed it (adding, removing or renaming an item inside a folder changes its
    /// time; that is all a folder's time says). Every other folder is listed: a change deep
    /// inside a folder doesn't change the folder's own time, so only the bottom level can be
    /// trusted. Taken over as they were, in folders not listed again: sizes and times of files
    /// changed in place, and changed attributes. Folders reused are counted in
    /// [`BuildProgress::reused`]. Folders in `relist` (changes were seen there) are listed again
    /// whatever their time; a folder that can't be listed keeps what `old` had below it.
    pub fn refresh(
        fs: &dyn Fs,
        old: &Self,
        relist: &[PathBuf],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        rules: &BuildRules,
    ) -> Self {
        Self::walk(
            fs,
            &old.roots,
            &[],
            threads,
            cancel,
            progress,
            thread_init,
            rules,
            &|_, _| Err(io::ErrorKind::Unsupported.into()),
            Some((old, relist)),
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "one entry point for every build input; the walk reads best in one place"
    )]
    fn walk(
        fs: &dyn Fs,
        roots: &[PathBuf],
        drives: &[RootDrive],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        rules: &BuildRules,
        list: Lister,
        old: Option<(&Self, &[PathBuf])>,
        keep: Option<&Self>,
    ) -> Self {
        let mut reuse = old.map(|(old, relist)| Reuse::new(old, relist));
        let mut index = Self {
            roots: roots.to_vec(),
            built_at: unix_secs(SystemTime::now()),
            skipped_build_dirs: rules.skip_build_dirs,
            excluded_hash: rules.fingerprint(),
            ..Self::default()
        };
        index.reserve(
            progress.expected.0.load(Ordering::Relaxed),
            progress.expected.1.load(Ordering::Relaxed),
        );
        // Work: folders to list (node id, path), in the lane of their root's drive (#1329).
        // Results: the lane, their contents, and the bytes of the path they were asked for.
        // Listings waiting for the collector are few: the listers wait for it rather than piling
        // them up (#1242).
        let (root_lanes, disks) = plan_lanes(drives, roots.len());
        let (mut lanes, receivers) = Lanes::new(disks.len(), threads);
        let (done_tx, done_rx) = flume::bounded::<(usize, u32, Listing, usize)>(LISTINGS_WAITING);
        let mut pending = 0usize;
        // Bytes of the folder paths waiting to be listed, counted with the index against the
        // memory budget.
        let mut queued = 0usize;
        // Roots to walk, with their lanes: queued once all are known, so the roots of one hard
        // disk are walked in the order given.
        let mut walked: Vec<(usize, Folder)> = Vec::new();
        // Each root's node with its place in `roots`, and the ones that couldn't be listed.
        let mut root_ids: Vec<(u32, usize)> = Vec::with_capacity(roots.len());
        let mut failed: Vec<(usize, RootFailure)> = Vec::new();
        for (i, root) in roots.iter().enumerate() {
            let name = root.to_string_lossy();
            let Some(id) = index.push(NO_PARENT, &name, FLAG_DIR, 0, 0) else {
                continue;
            };
            root_ids.push((id, i));
            if let Some(reuse) = reuse.as_mut() {
                reuse.add_root(id, &name);
            }
            if cancel.load(Ordering::Relaxed) || progress.over_budget.load(Ordering::Relaxed) {
                continue;
            }
            match index.add_listing(id, root, list, cancel, progress, rules) {
                Ok(n) => log::info!("global search: {} MFT listing, {n} items", root.display()),
                // Stopped at the memory budget: not walked instead.
                Err(_) if progress.over_budget.load(Ordering::Relaxed) => {}
                Err(err) => {
                    if err.kind() != io::ErrorKind::Unsupported {
                        log::warn!(
                            "global search: MFT listing failed for {}, walking instead: {err}",
                            root.display()
                        );
                    }
                    let lane = root_lanes.get(i).copied().unwrap_or(SHARED_LANE);
                    if let Some(disk) = lane.checked_sub(1).and_then(|k| disks.get(k)) {
                        log::info!(
                            "global search: walking {} one folder at a time, depth first \
                             (hard disk {disk})",
                            root.display()
                        );
                    }
                    pending += 1;
                    queued += path_bytes(root);
                    walked.push((lane, (id, root.clone())));
                }
            }
        }
        for lane in 0..=disks.len() {
            let (these, rest): (Vec<_>, Vec<_>) = walked.into_iter().partition(|(l, _)| *l == lane);
            walked = rest;
            lanes.add(lane, these.into_iter().map(|(_, folder)| folder).collect());
        }
        // Set once the index reaches `rules.max_items`: queued folders are no longer listed.
        let full = AtomicBool::new(false);
        let boundary = Boundary::of(roots);
        let mut published: Option<(std::time::Instant, usize)> = None;
        // One reading thread: lists `lane`'s folders until the lane is closed. A folder outside
        // the walk's file systems (on Unix: another disk mounted below a root, `/proc`) is listed
        // as empty.
        let read_lane =
            |lane: usize,
             work_rx: flume::Receiver<Folder>,
             done_tx: flume::Sender<(usize, u32, Listing, usize)>| {
                thread_init();
                // Gives way while the disk is busy with something else (#1992).
                let mut pace = super::pace::Pace::default();
                while let Ok((id, path)) = work_rx.recv() {
                    let listed = if cancel.load(Ordering::Relaxed)
                        || full.load(Ordering::Relaxed)
                        || boundary.stops(&path)
                    {
                        Listing::Complete(Vec::new())
                    } else {
                        let started = std::time::Instant::now();
                        let listed = Listing::of(fs.read_dir(&path));
                        let wait = pace.after(started.elapsed());
                        if !wait.is_zero() && !cancel.load(Ordering::Relaxed) {
                            std::thread::sleep(wait);
                        }
                        listed
                    };
                    if done_tx.send((lane, id, listed, path_bytes(&path))).is_err() {
                        return;
                    }
                }
            };
        let read_lane = &read_lane;
        std::thread::scope(|scope| {
            for (lane, work_rx, count) in receivers {
                for _ in 0..count {
                    let work_rx = work_rx.clone();
                    let done_tx = done_tx.clone();
                    scope.spawn(move || read_lane(lane, work_rx, done_tx));
                }
            }
            drop(done_tx);
            // Collector: this thread owns the index, assigns ids to subfolders and sends them back
            // to be listed.
            loop {
                // Each hard disk's thread gets its next folder only once it is done with the
                // last, so the collector decides the order (depth first) and the disk never
                // reads two folders at once.
                let stop = cancel.load(Ordering::Relaxed) || full.load(Ordering::Relaxed);
                let (dropped, bytes) = lanes.dispatch(stop);
                pending = pending.saturating_sub(dropped);
                queued = queued.saturating_sub(bytes);
                if pending == 0 {
                    break;
                }
                let Ok((lane, parent, listed, bytes)) = done_rx.recv() else {
                    break;
                };
                pending -= 1;
                queued = queued.saturating_sub(bytes);
                lanes.done(lane);
                // Past the memory budget: what is queued is only drained, as past the item limit.
                if !full.load(Ordering::Relaxed)
                    && progress.past_budget(index.building_bytes() + queued)
                {
                    full.store(true, Ordering::Relaxed);
                }
                let entries = match listed {
                    Listing::Complete(entries) => entries,
                    Listing::Incomplete(entries) => {
                        // Not all of it: never trust this folder's time to skip it next time.
                        index.mtimes.owned()[parent as usize] = 0;
                        entries
                    }
                    Listing::Failed(why) => {
                        if let Some(&(_, root)) = root_ids.iter().find(|(id, _)| *id == parent) {
                            failed.push((root, why));
                        } else if let Some(reuse) = reuse.as_ref()
                            && let Some(was) = reuse.old_of(parent)
                        {
                            // Unreadable now (the share dropped, access changed): keep what the
                            // last walk found there rather than nothing.
                            let kept = reuse.copy_subtree(was, parent, &mut index, rules);
                            progress.scanned.fetch_add(kept, Ordering::Relaxed);
                        }
                        continue;
                    }
                };
                if full.load(Ordering::Relaxed) {
                    // Past the limit: only drain what was already queued.
                    continue;
                }
                if rules.max_items.is_some_and(|max| index.len() >= max) {
                    full.store(true, Ordering::Relaxed);
                    log::warn!(
                        "global search: {} has more than {} items, indexing stops there",
                        roots_label(roots),
                        index.len()
                    );
                    continue;
                }
                progress.scanned.fetch_add(entries.len(), Ordering::Relaxed);
                let parent_path = index.path_of(parent);
                // With an old index: what its copy of this folder held, by name.
                let before = reuse.as_mut().map(|r| r.children_by_name(parent));
                let mut unchanged: Vec<(u32, u32)> = Vec::new();
                let mut listed: Vec<(u32, u32)> = Vec::new();
                let mut found: Vec<Folder> = Vec::new();
                index.add_entries(
                    parent,
                    Some(&parent_path),
                    &entries,
                    rules,
                    descends_into,
                    |id, entry| {
                        if cancel.load(Ordering::Relaxed) {
                            return false;
                        }
                        if let (Some(reuse), Some(before)) = (reuse.as_ref(), before.as_ref())
                            && let Some(&was) = before.get(&*entry.name)
                        {
                            if reuse.unchanged_leaf(was, entry, &parent_path.join(&*entry.name)) {
                                unchanged.push((id, was));
                                return true;
                            }
                            listed.push((id, was));
                        }
                        pending += 1;
                        let path = parent_path.join(&*entry.name);
                        queued += path_bytes(&path);
                        if lane == SHARED_LANE {
                            // At once, as before: an idle thread needn't wait for the rest.
                            let _ = lanes.shared.send((id, path));
                        } else {
                            found.push((id, path));
                        }
                        true
                    },
                );
                // A hard disk's once all are known: they go on its stack with the first on top.
                lanes.add(lane, found);
                if let Some(reuse) = reuse.as_mut() {
                    reuse.listing(&listed);
                    for (id, was) in unchanged {
                        let copied = reuse.copy_children(was, id, &mut index);
                        progress.scanned.fetch_add(copied, Ordering::Relaxed);
                        progress.reused.fetch_add(1, Ordering::Relaxed);
                    }
                }
                index.publish_partial(progress, &mut published);
            }
            // Closes every lane: their listers end.
            drop(lanes);
        });
        progress.partial.lock().take();
        // Nothing listed at all: the caller keeps the index it has.
        if failed.len() < roots.len()
            && !cancel.load(Ordering::Relaxed)
            && let Some(old) = old.map(|(old, _)| old).or(keep)
        {
            let away: Vec<u32> = root_ids
                .iter()
                .filter(|(_, root)| failed.contains(&(*root, RootFailure::Away)))
                .map(|(id, _)| *id)
                .collect();
            let kept = index.keep_roots(&away, old, rules);
            progress.scanned.fetch_add(kept, Ordering::Relaxed);
        }
        *progress.failed_roots.lock() = failed;
        index.dedup = None;
        // Not shrunk here: it's usually saved and mapped right away, and shrinking copies every
        // column while the old one is still allocated (see [`Index::shrink_to_fit`]).
        index
    }

    /// Gives the roots `away` (node ids), which are away for now, what `old` has below them: a
    /// drive that can't be read this time isn't an empty one (#1499). Returns how many items.
    fn keep_roots(&mut self, away: &[u32], old: &Self, rules: &BuildRules) -> usize {
        if away.is_empty() {
            return 0;
        }
        let mut reuse = Reuse::new(old, &[]);
        let mut kept = 0;
        for &id in away {
            let name = self.name(&self.nodes[id as usize]).to_owned();
            reuse.add_root(id, &name);
            if let Some(was) = reuse.old_of(id) {
                kept += reuse.copy_subtree(was, id, self, rules);
            }
        }
        kept
    }

    /// While a first build runs (`progress.want_partial`), hands a copy of what's walked so far to
    /// `progress.partial` now and then, so searches find something before the walk ends. Spaced
    /// out by how long a copy takes, so copying never costs the walk more than a few percent, and
    /// by size: a new copy only once the walk has a quarter more than the last one, so the copies
    /// add up to a few times the final index at most. The previous copy is let go first.
    pub(super) fn publish_partial(
        &self,
        progress: &BuildProgress,
        last: &mut Option<(std::time::Instant, usize)>,
    ) {
        const EVERY: Duration = if cfg!(test) {
            Duration::from_millis(10)
        } else {
            Duration::from_secs(2)
        };
        if !progress.want_partial.load(Ordering::Relaxed)
            || last.is_some_and(|(at, len)| at.elapsed() < EVERY || self.len() < len + len / 4)
        {
            return;
        }
        let started = std::time::Instant::now();
        progress.partial.lock().take();
        let copy = Arc::new(self.snapshot());
        *progress.partial.lock() = Some(copy);
        // The next copy waits at least 20 times as long as this one took.
        *last = Some((
            std::time::Instant::now() + started.elapsed() * 20,
            self.len(),
        ));
    }

    /// An owned copy of the walk so far (see [`Self::publish_partial`]).
    pub(super) fn snapshot(&self) -> Self {
        Self {
            roots: self.roots.clone(),
            nodes: Column::Owned(self.nodes.to_vec()),
            sizes: Column::Owned(self.sizes.to_vec()),
            big_ids: Column::Owned(self.big_ids.to_vec()),
            big_sizes: Column::Owned(self.big_sizes.to_vec()),
            mtimes: Column::Owned(self.mtimes.to_vec()),
            attrs: Column::Owned(self.attrs.to_vec()),
            skipped_ids: Column::Owned(self.skipped_ids.to_vec()),
            skipped: Column::Owned(self.skipped.to_vec()),
            name_marks: Column::Owned(self.name_marks.to_vec()),
            name_count: self.name_count,
            names: Names::Owned(self.names.to_string()),
            built_at: self.built_at,
            cursors: Vec::new(),
            skipped_build_dirs: self.skipped_build_dirs,
            excluded_hash: self.excluded_hash,
            dedup: None,
            children: None,
            since: super::gone::Since::default(),
            extensions: Vec::new(),
            base: self.base.clone(),
        }
    }

    /// Sets aside memory for `items` items with `name_bytes` of names (a little over, so a
    /// rebuild that found a few more doesn't double everything), and starts the name dedup.
    pub(super) fn reserve(&mut self, items: usize, name_bytes: usize) {
        let (items, name_bytes) = (items + items / 16, name_bytes + name_bytes / 16);
        self.nodes.owned().reserve_exact(items);
        self.sizes.owned().reserve_exact(items);
        self.mtimes.owned().reserve_exact(items);
        self.attrs.owned().reserve_exact(items);
        self.names.reserve_exact(name_bytes);
        // About a third of the names on a disk are distinct.
        self.dedup = Some(hashbrown::HashTable::with_capacity(items / 3));
    }

    /// Gives back the memory a build or merge set aside beyond what it used. Only for an index
    /// kept in memory (not saved): copying every column briefly needs both copies.
    pub fn shrink_to_fit(&mut self) {
        self.names.shrink_to_fit();
        self.nodes.shrink_to_fit();
        self.sizes.shrink_to_fit();
        self.big_ids.shrink_to_fit();
        self.big_sizes.shrink_to_fit();
        self.mtimes.shrink_to_fit();
        self.attrs.shrink_to_fit();
        self.name_marks.shrink_to_fit();
        self.skipped_ids.shrink_to_fit();
        self.skipped.shrink_to_fit();
    }

    /// Adds one folder's contents. Subfolders go through `descend` (true means it will be entered).
    /// Returns each entry's id; ones not entered (files, links, skipped folders, failures) get
    /// [`NO_PARENT`], except folders the rules skip that a walk would go into (build folders,
    /// exclusions): their id with [`RULE_SKIPPED`], by [`BuildRules::skips_folder`].
    /// `parent_path` is the folder's path if the caller has it; it is made from `parent` when a
    /// rule needs it. `enters` says which folders are gone into at all: [`descends_into`] for a
    /// walk, [`lists_into`] for a whole-volume listing.
    fn add_entries(
        &mut self,
        parent: u32,
        parent_path: Option<&Path>,
        entries: &[Entry],
        rules: &BuildRules,
        enters: fn(&Entry) -> bool,
        mut descend: impl FnMut(u32, &Entry) -> bool,
    ) -> Vec<u32> {
        let skip_build_dirs = rules.skip_build_dirs;
        let siblings: Vec<&str> = if skip_build_dirs {
            entries.iter().map(|e| e.sort_key.as_ref()).collect()
        } else {
            Vec::new()
        };
        let mut out = Vec::with_capacity(entries.len());
        // The folder's path, made the first time a rule needs it.
        let mut here: Option<std::borrow::Cow<'_, Path>> =
            parent_path.map(std::borrow::Cow::Borrowed);
        for entry in entries {
            let build_dir = entry.kind == EntryKind::Dir
                && rules.skips_folder(
                    &entry.sort_key,
                    || {
                        here.get_or_insert_with(|| std::borrow::Cow::Owned(self.path_of(parent)))
                            .join(&*entry.name)
                    },
                    |marks| siblings.iter().any(|s| marks(s)),
                );
            let mut flags = 0;
            if entry.is_dir_like() {
                flags |= FLAG_DIR;
            }
            if entry.is_hidden() {
                flags |= FLAG_HIDDEN;
            }
            if matches!(entry.kind, EntryKind::Link { .. }) {
                flags |= FLAG_LINK;
            }
            if cloud_file(entry) {
                flags |= FLAG_CLOUD;
            }
            let size = if flags & FLAG_DIR == 0 { entry.size } else { 0 };
            let mtime = entry
                .modified
                .map_or(0, |t| u32::try_from(unix_secs(t)).unwrap_or(u32::MAX));
            let attrs = attr_byte(entry.attributes);
            let id = match self.push_item(parent, &entry.name, flags, size, mtime, attrs) {
                Some(id) if enters(entry) && !build_dir && descend(id, entry) => id,
                Some(id) => {
                    if entry.kind == EntryKind::Dir {
                        self.nodes.owned()[id as usize].add_flags(FLAG_PRUNED);
                    }
                    if build_dir && enters(entry) {
                        id | RULE_SKIPPED
                    } else {
                        NO_PARENT
                    }
                }
                None => NO_PARENT,
            };
            out.push(id);
        }
        out
    }

    /// Adds a whole-root listing from `list` under node `root_id` and returns how many were added.
    /// On failure (unsupported, disconnect, cancel) the partial additions are removed, leaving the
    /// index as before.
    fn add_listing(
        &mut self,
        root_id: u32,
        root: &Path,
        list: Lister,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        rules: &BuildRules,
    ) -> io::Result<usize> {
        let (nodes_before, names_before) = (self.nodes.len(), self.names.len());
        // Listing position -> index id (NO_PARENT for folders not entered and files: nothing below
        // is added; IN_SKIPPED + k inside the k-th skipped folder, which is counted instead).
        let mut ids: Vec<u32> = Vec::new();
        // Collect a folder's children (contiguous in the listing) before adding: build folder
        // detection needs siblings.
        let mut group: Vec<Listed> = Vec::new();
        // Cloud placeholder folders gone into ([`lists_into`]) that nothing has been listed in
        // yet. Those still empty at the end are marked pruned, so what needs their contents walks
        // them as before: an older service doesn't list inside them, and a folder the cloud
        // hasn't filled in yet has nothing in the MFT.
        let mut childless: HashSet<u32> = HashSet::new();
        let flush = |index: &mut Self,
                     group: &mut Vec<Listed>,
                     ids: &mut Vec<u32>,
                     childless: &mut HashSet<u32>| {
            let Some(first) = group.first() else {
                return;
            };
            let parent = match first.parent {
                LISTED_ROOT => root_id,
                p => ids.get(p as usize).copied().unwrap_or(NO_PARENT),
            };
            if !childless.is_empty() {
                childless.remove(&parent);
            }
            if parent == NO_PARENT {
                ids.extend(std::iter::repeat_n(NO_PARENT, group.len()));
            } else if parent >= IN_SKIPPED {
                // Inside a folder the rules skip: only its totals, a few additions per item.
                let k = (parent - IN_SKIPPED) as usize;
                for item in &*group {
                    let inside = if index.count_skipped(k, item) {
                        parent
                    } else {
                        NO_PARENT
                    };
                    ids.push(inside);
                }
            } else {
                let entries: Vec<Entry> = group.iter().map(Listed::to_entry).collect();
                // The parent path is made by `add_entries` if a rule needs it.
                let added =
                    index.add_entries(parent, None, &entries, rules, lists_into, |_, _| true);
                for (entry, &id) in entries.iter().zip(&added) {
                    if id != NO_PARENT && id & RULE_SKIPPED == 0 && entry.is_cloud_placeholder() {
                        childless.insert(id);
                    }
                }
                for id in added {
                    let id = if id != NO_PARENT && id & RULE_SKIPPED != 0 {
                        index.start_skipped(id & !RULE_SKIPPED)
                    } else {
                        id
                    };
                    ids.push(id);
                }
            }
            group.clear();
        };
        let result = list(root, &mut |batch: Vec<Listed>| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            progress.scanned.fetch_add(batch.len(), Ordering::Relaxed);
            for item in batch {
                if group.last().is_some_and(|g| g.parent != item.parent) {
                    flush(self, &mut group, &mut ids, &mut childless);
                }
                group.push(item);
            }
            // Past the memory budget: stop reading (#1242).
            let held = self.building_bytes()
                + ids.capacity() * size_of::<u32>()
                + group.capacity() * size_of::<Listed>();
            !progress.past_budget(held)
        });
        flush(self, &mut group, &mut ids, &mut childless);
        if let Err(err) = result {
            self.truncate(nodes_before, names_before);
            return Err(err);
        }
        for id in childless {
            self.nodes.owned()[id as usize].add_flags(FLAG_PRUNED);
        }
        Ok(self.nodes.len() - nodes_before)
    }

    /// Starts the totals of folder `id`, which the rules skip, while a listing is added, and
    /// returns what the items inside it map to ([`IN_SKIPPED`]).
    fn start_skipped(&mut self, id: u32) -> u32 {
        let Some(k) = u32::try_from(self.skipped_ids.len())
            .ok()
            .filter(|&k| k < NO_PARENT - IN_SKIPPED)
        else {
            return NO_PARENT;
        };
        self.skipped_ids.push(id);
        for _ in 0..SKIPPED_WORDS {
            self.skipped.push(0);
        }
        IN_SKIPPED + k
    }

    /// Counts a listed item inside the `k`-th skipped folder ([`Self::start_skipped`]) as
    /// [`crate::dirsize::usage`] counts what it walks: a link not at all, a folder in the
    /// folders, a file in the bytes, space on disk (none for a cloud file not on this device),
    /// files and its category. Returns whether the item is a folder whose contents follow in the
    /// listing; one the listing doesn't go into makes the totals unknown, since a walk would
    /// count what is in it.
    fn count_skipped(&mut self, k: usize, item: &Listed) -> bool {
        if item.link {
            return false;
        }
        let Some(words) = self
            .skipped
            .owned()
            .get_mut(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)
        else {
            return false;
        };
        if item.attributes & ATTR_DIRECTORY != 0 {
            let entered = listed_descends(item);
            if !entered {
                words[0] = SKIPPED_UNKNOWN;
            }
            if words[0] != SKIPPED_UNKNOWN {
                words[3] += 1;
            }
            return entered;
        }
        if words[0] == SKIPPED_UNKNOWN {
            return false;
        }
        let ext = item.name.rsplit_once('.').map_or_default(|(_, e)| e);
        let mut buf = [0; crate::filetype::EXT_MAX];
        let ext = crate::filetype::ext_lowercase(ext, &mut buf);
        words[0] += item.size;
        if item.attributes & ATTR_NOT_HERE == 0 {
            words[1] += crate::dirsize::round_to_clusters(item.size, SKIPPED_CLUSTER);
        }
        words[2] += 1;
        words[4 + crate::dirsize::Category::of_extension(ext).index()] += item.size;
        false
    }

    /// Removes everything added after node `nodes` (and shrinks the name pool back to `names`
    /// bytes).
    pub(super) fn truncate(&mut self, nodes: usize, names: usize) {
        self.nodes.owned().truncate(nodes);
        self.sizes.owned().truncate(nodes);
        let keep = self.big_ids.partition_point(|&id| (id as usize) < nodes);
        self.big_ids.owned().truncate(keep);
        self.big_sizes.owned().truncate(keep);
        let keep = self
            .skipped_ids
            .partition_point(|&id| (id as usize) < nodes);
        self.skipped_ids.owned().truncate(keep);
        self.skipped.owned().truncate(keep * SKIPPED_WORDS);
        self.mtimes.owned().truncate(nodes);
        self.attrs.owned().truncate(nodes);
        self.names.truncate(names);
        self.recount_names();
        // Dedup entries for the removed nodes are no longer valid.
        if let Some(dedup) = self.dedup.as_mut() {
            dedup.retain(|id| (*id as usize) < nodes);
        }
    }

    /// After the pool was cut back: drops the marks past its end and counts its entries again
    /// (from the last mark left, at most [`NAME_CHUNK`] entries).
    fn recount_names(&mut self) {
        let len = self.names.len();
        let keep = self.name_marks.partition_point(|&at| (at as usize) < len);
        self.name_marks.owned().truncate(keep);
        let Some(&from) = self.name_marks.last() else {
            self.name_count = 0;
            return;
        };
        let mut count = (keep - 1) * NAME_CHUNK;
        let mut at = from as usize;
        while at < len {
            let Some((_, next)) = entry_name(&self.names, at) else {
                break;
            };
            count += 1;
            at = next;
        }
        self.name_count = count;
    }
}

/// [`descends_into`] for a listed folder, without making an [`Entry`] of it: an item inside a
/// skipped folder is only counted. Cloud placeholder folders stay out as in a walk, though the
/// listing has what is in them ([`lists_into`]).
fn listed_descends(item: &Listed) -> bool {
    let hidden_system = ATTR_HIDDEN | ATTR_SYSTEM;
    !item.link
        && item.attributes & ATTR_DIRECTORY != 0
        && item.attributes & ATTR_NOT_HERE == 0
        && item.attributes & hidden_system != hidden_system
        && !is_skipped_dir(&item.name.to_ascii_lowercase())
}
