// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folder sizes (the Size column and selection totals).
//!
//! - Computed one by one on a background thread at lowest CPU and I/O priority, only after the
//!   listing completes and only on local disks (network locations are skipped, like thumbnails).
//!   Canceled when the folder changes. Walks take turns with the other readers of a disk
//!   ([`DiskTurns::walk`]): one at a time on a disk that seeks (or doesn't say), each folder
//!   listed in the disk's turn so its thumbnails don't wait for a whole walk; side by side on a
//!   solid-state disk.
//! - Only subfolders that are needed are computed: the ones drawn on screen (scrolling computes
//!   more), the selected ones (for the selection total), or all of them when sorting by size. A
//!   home folder whose big subfolders are further down no longer walks them all on opening.
//! - Results go in an app-wide cache ([`SharedSizes`]). A folder whose size is known and whose
//!   modified time is unchanged is not walked again while nothing inside it changed: going back to
//!   a folder, or opening the same one in another tab, shows its sizes right away. Older values
//!   are shown while recomputing. F5 recomputes everything.
//! - What changes inside is followed by one watch of the whole volume, armed before the first
//!   size there is worked out ([`SharedSizes::follow`]); where none can be (a tree watch would
//!   walk the disk itself, or the system refuses it), a size is used for as long as its walk took
//!   ([`trusted_until`]). Changes lost (the system's buffer ran over, the drive went) make every
//!   size on the volume out of date, as does a drive leaving.
//! - A walk also records the totals of the folders up to [`SEED_DEPTH`] levels below each
//!   subfolder, so opening one of those finds its subfolders already computed (same amount of
//!   walking). Walking a folder again adds the totals of its subfolders that are still known
//!   instead of walking them: after a change only the folders it was in are read again.
//! - A change seen in a folder (a tab's watcher or the volume's) marks the cached sizes of that
//!   folder and every folder above it out of date, so going up recomputes them (showing the old
//!   values meanwhile), and so does a list that shows one of those folders as a row, in this tab or
//!   another: its row is walked again once on screen ([`Explorer::refresh_outdated_sizes`],
//!   #1349). A change during a walk makes what the walk finds out of date from the start.
//! - New subfolders, or ones whose mtime changed (direct children added or removed), are recomputed
//!   without F5. This only runs when the listing version changes, not on every render.
//! - Volumes the search index follows live through the change journal (background service) are
//!   answered from the index in one pass instead of a walk (`IndexService::child_dir_sizes`);
//!   folders the index skips are still walked, so totals are the same. Others are walked.
//! - Can be turned off with the "Calculate folder sizes" setting.
//! - Folders among search results show what the cache knows; none is walked for them
//!   ([`Explorer::hit_size`]).
//! - One folder's total outside the list (the preview pane's folder, the status row's) goes
//!   through [`TotalWalk`]: the same cache and turns, one walk for the one folder, stopped
//!   when it is no longer wanted. The status row's is asked for by a click; with the setting off
//!   so is the preview pane's, and so are selected folders' sizes the selection's total leaves
//!   out (#991, `asked_sizes.rs`).
//! - Sorting by size uses these values for folders (`Explorer::ensure_sorted`); any change bumps
//!   `rev` so the list re-sorts.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use arke_core::EntryKind;
use arke_core::archive_path::in_archive;
use arke_core::dirsize::DirSize;
use arke_core::fs::{Fs, WatchEvent};
use arke_core::path::{child_key, key, key_within};
use arke_core::site::off_disk;
use gpui::{App, Context, Global};
use parking_lot::Mutex;

use super::{AppEvent, Explorer, spawn_thread};
use crate::disk_turns::DiskTurns;

/// Levels below each subfolder whose totals a walk also keeps.
const SEED_DEPTH: usize = 2;
/// Cached sizes kept; beyond this the ones that would be walked again go, then all.
const CACHE_MAX: usize = 100_000;

/// A computed folder size.
#[derive(Clone, Copy, Debug)]
struct Known {
    size: DirSize,
    /// The folder's modified time when computed, as its parent lists it.
    modified: Option<SystemTime>,
    /// Until when it is used without walking again where the volume's changes aren't followed;
    /// `None` where they are: until a change inside is seen.
    until: Option<Instant>,
    /// Something inside changed since: walk again, but show this meanwhile.
    outdated: bool,
}

impl Known {
    fn reusable(&self, modified: Option<SystemTime>) -> bool {
        self.modified == modified && self.recent()
    }

    /// [`Self::reusable`] for a time from the search index, which keeps whole seconds.
    fn reusable_to_the_second(&self, modified: Option<SystemTime>) -> bool {
        let secs = |time: Option<SystemTime>| {
            time.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
        };
        secs(self.modified) == secs(modified) && self.recent()
    }

    fn recent(&self) -> bool {
        !self.outdated && self.until.is_none_or(|until| Instant::now() < until)
    }
}

/// Until when a size that took `took` to work out at `at` is used without walking again, where
/// the volume's changes can't be followed: for as long as the walk took. Walking it again then
/// costs at most the time it was trusted for, so a folder visited over and over is walked for at
/// most half of the time, however big it is; a quick one is walked again at once, which costs as
/// little. The search index's answers take no walk, so they are asked again each time.
fn trusted_until(at: Instant, took: Duration) -> Instant {
    at + took
}

/// What a change seen on a volume makes out of date.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Change {
    /// The item with this key changed: its size and those of the folders above it.
    At(String),
    /// Anything below the folder with this key may have: every size in it too.
    Below(String),
}

impl Change {
    /// The change reported at `path`. A name the system gave in its short form (`PROGRA~1`) is not
    /// the name the sizes go by, so everything below the folder holding it may have changed.
    fn at(path: &Path) -> Self {
        let mut folder = PathBuf::new();
        for part in path.components() {
            if let Component::Normal(name) = part
                && name.to_string_lossy().contains('~')
            {
                return Self::Below(key(&folder));
            }
            folder.push(part);
        }
        Self::At(key(path))
    }

    /// Whether the size of the folder keyed `folder` takes it in.
    fn reaches(&self, folder: &str) -> bool {
        match self {
            Self::At(item) => key_within(item, folder),
            Self::Below(below) => key_within(below, folder) || key_within(folder, below),
        }
    }
}

/// How the changes of a volume are followed ([`SharedSizes::follow`]).
enum Follow {
    /// A watch of the whole volume says what changes there; `lost` once changes went unseen.
    Watched {
        _watch: Box<dyn Send>,
        lost: Arc<AtomicBool>,
    },
    /// No watch could be armed there.
    Unwatched,
}

/// A walk under way, with the changes seen inside its folder since it began: what it finds may
/// have missed them.
struct WalkLog {
    /// The key of the folder walked.
    folder: String,
    /// The parts of the deepest path whose size it keeps: the folder's, and the levels below.
    levels: usize,
    changes: Mutex<HashSet<Change>>,
}

impl WalkLog {
    /// Notes `change`, seen inside the folder, only as deep as the sizes the walk keeps: a change
    /// further down reaches the same of them as one to the folder above it at that depth, so
    /// changes there are noted once however often they come.
    fn note(&self, change: &Change) {
        let kept = |deep: &str| -> String {
            let path: PathBuf = Path::new(deep).components().take(self.levels).collect();
            path.to_string_lossy().into_owned()
        };
        let noted = match change {
            Change::At(item) => Change::At(kept(item.as_str())),
            Change::Below(below) if key_within(below, &self.folder) => {
                let at = kept(below.as_str());
                // Below the deepest size kept: it reaches the same ones as a change to that folder.
                if at == *below {
                    Change::Below(at)
                } else {
                    Change::At(at)
                }
            }
            // Around the whole folder.
            Change::Below(_) => change.clone(),
        };
        self.changes.lock().insert(noted);
    }
}

/// A walk's place among [`SharedSizes::under_way`]; what it found is kept through it
/// ([`Self::put`]), and it leaves when dropped.
struct UnderWay<'a> {
    shared: &'a SharedSizes,
    log: Arc<WalkLog>,
    /// The volume's changes were followed when the walk began.
    followed: bool,
    /// When it began reading.
    began: Instant,
}

impl UnderWay<'_> {
    /// Keeps what the walk found for `path`: used until a change inside is seen where the
    /// volume's changes are followed, else for as long as the walk had taken by then
    /// ([`trusted_until`]). Out of date from the start when a change inside came meanwhile.
    fn put(&self, path: &Path, size: DirSize, modified: Option<SystemTime>) {
        let path = key(path);
        let outdated = self.log.changes.lock().iter().any(|c| c.reaches(&path));
        let now = Instant::now();
        let until =
            (!self.followed).then(|| trusted_until(now, now.saturating_duration_since(self.began)));
        self.shared.keep(
            path,
            Known {
                size,
                modified,
                until,
                outdated,
            },
        );
    }

    /// From now on: the walk only starts reading once its turn came, and that wait isn't what
    /// the size took to work out.
    fn reading(&mut self) {
        self.began = Instant::now();
    }
}

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        self.shared
            .under_way
            .lock()
            .retain(|log| !Arc::ptr_eq(log, &self.log));
    }
}

/// Folder sizes shared by all windows, tabs and their background walks.
pub(crate) struct SharedSizes {
    /// By the folder's [`key`].
    known: Mutex<HashMap<String, Known>>,
    /// Counts the times a size went out of date, so a list can tell with one load that sizes it
    /// shows may have (#1349).
    outdated_rev: AtomicU64,
    /// The turns every reader of a disk takes.
    turns: Arc<DiskTurns>,
    /// The volumes whose changes are followed, or can't be, by their root's key.
    followed: Mutex<HashMap<String, Follow>>,
    /// The walks under way.
    under_way: Mutex<Vec<Arc<WalkLog>>>,
}

impl SharedSizes {
    fn new(turns: Arc<DiskTurns>) -> Self {
        Self {
            known: Mutex::default(),
            outdated_rev: AtomicU64::new(0),
            turns,
            followed: Mutex::default(),
            under_way: Mutex::default(),
        }
    }

    fn get(&self, path: &Path) -> Option<Known> {
        self.get_key(&key(path))
    }

    fn get_key(&self, key: &str) -> Option<Known> {
        self.known.lock().get(key).copied()
    }

    /// The size of `path` if it can be used without walking again.
    fn reusable(&self, path: &Path, modified: Option<SystemTime>) -> Option<u64> {
        self.reusable_size(path, modified).map(|size| size.bytes)
    }

    /// [`Self::reusable`], all of it: what a walk of a folder above adds instead of walking it.
    fn reusable_size(&self, path: &Path, modified: Option<SystemTime>) -> Option<DirSize> {
        self.get(path)
            .filter(|k| k.reusable(modified))
            .map(|k| k.size)
    }

    fn keep(&self, path: String, size: Known) {
        let mut known = self.known.lock();
        if known.len() >= CACHE_MAX && !known.contains_key(&path) {
            known.retain(|_, k| k.recent());
            if known.len() >= CACHE_MAX {
                known.clear();
            }
        }
        known.insert(path, size);
    }

    /// A walk of the folder `path` begins, keeping sizes down to `depth` levels below it: what it
    /// finds is kept through the returned [`UnderWay`], which knows of the changes seen inside it
    /// meanwhile. `followed`: the volume's changes are followed ([`Self::follow`], asked before).
    fn begin(&self, path: &Path, depth: usize, followed: bool) -> UnderWay<'_> {
        let folder = key(path);
        let log = Arc::new(WalkLog {
            levels: Path::new(&folder).components().count() + depth,
            folder,
            changes: Mutex::default(),
        });
        self.under_way.lock().push(Arc::clone(&log));
        UnderWay {
            shared: self,
            log,
            followed,
            began: Instant::now(),
        }
    }

    /// Something in `dir` changed: its size and those of the folders above it are out of date.
    /// They stay as the last known values (shown, and sorted by) until walked again, so a folder
    /// keeps its place in a list sorted by size instead of dropping to zero meanwhile (#161).
    /// Whether a size that was up to date is not now.
    fn outdate_with_ancestors(&self, dir: &Path) -> bool {
        self.changed(&Change::At(key(dir)))
    }

    /// `change` was seen: the sizes it reaches are out of date, and so is what a walk under way
    /// inside finds. Whether a size that was up to date is not now.
    fn changed(&self, change: &Change) -> bool {
        for log in self.under_way.lock().iter() {
            if change.reaches(&log.folder) {
                log.note(change);
            }
        }
        let mut known = self.known.lock();
        let mut flipped = false;
        let mut outdate = |k: &mut Known| {
            flipped |= !k.outdated;
            k.outdated = true;
        };
        let (item, below) = match change {
            Change::At(item) => (item, None),
            Change::Below(folder) => (folder, Some(folder)),
        };
        // The item and the folders above it. Keys of ancestors are the ancestors of a key.
        for above in Path::new(item.as_str()).ancestors() {
            if let Some(k) = above.to_str().and_then(|above| known.get_mut(above)) {
                outdate(k);
            }
        }
        if let Some(folder) = below {
            for (path, k) in known.iter_mut() {
                if key_within(path, folder) {
                    outdate(k);
                }
            }
        }
        drop(known);
        if flipped {
            self.outdated_rev.fetch_add(1, Ordering::Relaxed);
        }
        flipped
    }

    /// Follows the changes on the volume `path` is on from now, with one watch of the whole
    /// volume armed the first time (through `fs`), so a size worked out there is good until one
    /// is seen inside it. Whether they are followed: not where watching a whole volume would read
    /// through it first (`platform::sys::tree_watch_is_free`), nor where the system refuses the
    /// watch. A watch that lost changes is armed anew. Background thread.
    fn follow(self: &Arc<Self>, fs: &dyn Fs, path: &Path) -> bool {
        if !crate::platform::sys::tree_watch_is_free() {
            return false;
        }
        let Some(root) = self.turns.volume_of(path) else {
            return false;
        };
        let volume = key(&root);
        match self.followed.lock().get(&volume) {
            Some(Follow::Watched { lost, .. }) if !lost.load(Ordering::Relaxed) => return true,
            Some(Follow::Unwatched) => return false,
            _ => {}
        }
        let lost = Arc::new(AtomicBool::new(false));
        let on_event = {
            let (shared, volume, lost) = (Arc::downgrade(self), volume.clone(), Arc::clone(&lost));
            move |event: WatchEvent| {
                if let Some(shared) = shared.upgrade() {
                    shared.seen(&volume, &lost, event);
                }
            }
        };
        let follow = match fs.watch_tree(&root, Box::new(on_event)) {
            Ok(watch) => Follow::Watched {
                _watch: watch,
                lost,
            },
            Err(err) => {
                log::info!(
                    "folder sizes: changes on {} not followed: {err}",
                    root.display()
                );
                Follow::Unwatched
            }
        };
        let followed = matches!(follow, Follow::Watched { .. });
        let mut volumes = self.followed.lock();
        // Another walk armed one meanwhile: that one stays.
        if let Some(Follow::Watched { lost, .. }) = volumes.get(&volume)
            && !lost.load(Ordering::Relaxed)
        {
            drop(volumes);
            drop(follow);
            return true;
        }
        let replaced = volumes.insert(volume, follow);
        drop(volumes);
        // A watch that lost changes is dropped here, not on its own thread.
        drop(replaced);
        followed
    }

    /// What the watch of the volume keyed `volume` saw.
    fn seen(&self, volume: &str, lost: &AtomicBool, event: WatchEvent) {
        match event {
            WatchEvent::Changed(paths) => {
                for path in paths {
                    self.changed(&Change::at(&path));
                }
            }
            // Changes went unseen (the system's buffer ran over, the drive went, the watch covers
            // only part of the volume now): any size there may be wrong, and the next walk there
            // arms a new watch.
            WatchEvent::Rescan | WatchEvent::Partial => {
                lost.store(true, Ordering::Relaxed);
                self.changed(&Change::Below(volume.to_owned()));
            }
        }
    }

    /// The drive at `root` is leaving (removed, locked or dismounted): its watch stops, and
    /// what is known of its sizes is out of date, as another disk may come at the same place.
    fn drive_leaving(&self, root: &Path) {
        let volume = key(root);
        let gone = self.followed.lock().remove(&volume);
        drop(gone);
        self.changed(&Change::Below(volume));
    }

    /// Drives came or went: a volume whose watch couldn't be armed, or lost changes, is tried
    /// again at the next walk there (the drive may be another now).
    fn drives_changed(&self) {
        let mut followed = self.followed.lock();
        let gone: Vec<Follow> = followed
            .extract_if(|_, follow| match follow {
                Follow::Watched { lost, .. } => lost.load(Ordering::Relaxed),
                Follow::Unwatched => true,
            })
            .map(|(_, follow)| follow)
            .collect();
        drop(followed);
        drop(gone);
    }

    /// Walks the folder `path` (whose modified time, as its folder lists it, is `modified`) in its
    /// disk's turn, keeping the totals found on the way. With `reuse`, subfolders whose sizes are
    /// still known are added without walking them. `None` if cancelled before the walk was done,
    /// or the folder can't be read; the callers tell a late result from a wanted one. Background
    /// thread.
    fn walk(
        self: &Arc<Self>,
        fs: &dyn Fs,
        path: &Path,
        modified: Option<SystemTime>,
        reuse: bool,
        cancel: &AtomicBool,
    ) -> Option<DirSize> {
        // Changes there are seen from before the walk reads anything.
        let followed = self.follow(fs, path);
        let mut under_way = self.begin(path, SEED_DEPTH, followed);
        let turn = self.turns.walk(path, cancel)?;
        // Another tab may have just computed it.
        if reuse && let Some(size) = self.reusable_size(path, modified) {
            return Some(size);
        }
        under_way.reading();
        let known = |sub: &Path, modified: Option<SystemTime>| {
            if reuse {
                self.reusable_size(sub, modified)
            } else {
                None
            }
        };
        let walk = arke_core::dirsize::SizeWalk {
            cancel,
            turn: turn.reads(),
            known: &known,
        };
        let size =
            arke_core::dirsize::dir_size_tree_with(fs, path, SEED_DEPTH, &walk, &mut |sub| {
                under_way.put(&sub.path, sub.size, sub.modified);
            });
        drop(turn);
        // A walk stopped only after it was done counted everything: kept like the subfolders'
        // totals, so going back to the folder finds it instead of walking it again.
        let size = size?;
        under_way.put(path, size, modified);
        Some(size)
    }

    /// The total size of the folder `path`, for a place that shows one folder's size (the preview
    /// pane, the status row). A size in the cache that is still good is used as it is; otherwise
    /// the folder is walked (in its disk's turn, like the list's) and the totals found on the way
    /// are kept for the list. `None` if cancelled or the folder can't be read. Background thread.
    fn total_of(self: &Arc<Self>, fs: &dyn Fs, path: &Path, cancel: &AtomicBool) -> Option<u64> {
        // The folder's own time, as its parent lists it, which the cache compares.
        let modified = fs.stat(path).ok().and_then(|e| e.modified);
        if let Some(bytes) = self.reusable(path, modified) {
            return Some(bytes);
        }
        self.walk(fs, path, modified, true, cancel)
            .map(|size| size.bytes)
    }

    /// The total of the folder `path` if the cache has one that is still good; nothing is walked.
    /// Background thread (the folder's time is read).
    fn cached_total(&self, fs: &dyn Fs, path: &Path) -> Option<u64> {
        let modified = fs.stat(path).ok().and_then(|e| e.modified);
        self.reusable(path, modified)
    }
}

struct SizeCache(Arc<SharedSizes>);

impl Global for SizeCache {}

fn shared(cx: &mut App) -> Arc<SharedSizes> {
    if let Some(cache) = cx.try_global::<SizeCache>() {
        return Arc::clone(&cache.0);
    }
    let shared = Arc::new(SharedSizes::new(crate::disk_turns::global(cx)));
    cx.set_global(SizeCache(Arc::clone(&shared)));
    shared
}

/// F5 on folders whose sizes were asked for: the next ask walks them again.
pub(crate) fn outdate(folders: impl Iterator<Item = PathBuf>, cx: &mut App) {
    let shared = shared(cx);
    let mut changed = false;
    for folder in folders {
        changed |= shared.outdate_with_ancestors(&folder);
    }
    if changed {
        cx.set_global(SizesOutdated);
    }
}

/// The drive at `root` is leaving (removed, locked or dismounted): sizes there are worked out
/// again, and its changes followed anew, once it is back.
pub(crate) fn drive_leaving(root: &Path, cx: &mut App) {
    // Nothing is known before a size was worked out.
    let Some(shared) = cx
        .try_global::<SizeCache>()
        .map(|cache| Arc::clone(&cache.0))
    else {
        return;
    };
    shared.drive_leaving(root);
    cx.set_global(SizesOutdated);
}

/// Drives came or went: volumes whose changes couldn't be followed are tried again.
pub(crate) fn drives_changed(cx: &App) {
    if let Some(cache) = cx.try_global::<SizeCache>() {
        cache.0.drives_changed();
    }
}

/// Written when a known size went out of date, so the lists that show it, in any tab or window,
/// look again (`redraw::Stores::SIZES`).
pub(crate) struct SizesOutdated;

impl Global for SizesOutdated {}

/// What a place that shows one folder's total size knows of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Total {
    /// Being worked out.
    Calculating,
    /// Done.
    Known(u64),
    /// The folder couldn't be read, or the place isn't one that is walked (a server).
    Unknown,
    /// Not worked out, and not known from before: with "Calculate folder sizes" off, a click
    /// asks for it (#991).
    Ask,
}

impl Total {
    /// What was found, as a result of a read: `None` is a folder that couldn't be read.
    pub(crate) const fn found(bytes: Option<u64>) -> Self {
        match bytes {
            Some(bytes) => Self::Known(bytes),
            None => Self::Unknown,
        }
    }
}

/// How much is in the folder `path` of an archive, as its index says. Background thread.
fn archived_total(fs: &dyn Fs, path: &Path) -> Option<u64> {
    fs.archive_facts(path).ok().map(|facts| facts.folder.size)
}

/// A background walk for one folder's total, which stops when it is dropped or [`Self::stop`]ped
/// (the selection moved on, the folder was left).
pub(super) struct TotalWalk {
    cancel: Arc<AtomicBool>,
    /// Told when the walk stops, as it may be waiting for its turn.
    turns: Option<Arc<DiskTurns>>,
}

impl TotalWalk {
    /// Starts working out the total of `path` on a low-priority thread; `done` is called from it
    /// with the result (`None`: unreadable, or stopped meanwhile). Nothing is walked for a folder
    /// on a server, nor for one in an archive, which says it ([`archived_total`]).
    pub(super) fn start(
        path: PathBuf,
        fs: Arc<dyn Fs>,
        cx: &mut App,
        done: impl FnOnce(Option<u64>) + Send + 'static,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut walk = Self {
            cancel: Arc::clone(&cancel),
            turns: None,
        };
        if in_archive(&path) {
            spawn_thread("folder-total", move || done(archived_total(&*fs, &path)));
            return walk;
        }
        if off_disk(&path) {
            done(None);
            return walk;
        }
        let shared = shared(cx);
        walk.turns = Some(Arc::clone(&shared.turns));
        spawn_thread("folder-total", move || {
            // Not in tests, as the list's workers (see `start_size_worker`).
            #[cfg(not(test))]
            crate::platform::sys::lower_io_priority();
            let bytes = shared.total_of(&*fs, &path, &cancel);
            done(bytes);
        });
        walk
    }

    /// What the cache already knows of `path`'s total (a recent walk of the list's, or an earlier
    /// ask), on a background thread: `done` gets [`Total::Known`], or [`Total::Ask`] when it knows
    /// nothing ([`Total::Unknown`] for a folder that isn't on this disk). Nothing is walked.
    pub(super) fn cached(
        path: PathBuf,
        fs: Arc<dyn Fs>,
        cx: &mut App,
        done: impl FnOnce(Total) + Send + 'static,
    ) -> Self {
        let walk = Self {
            cancel: Arc::new(AtomicBool::new(false)),
            turns: None,
        };
        if in_archive(&path) {
            spawn_thread("folder-total", move || {
                done(archived_total(&*fs, &path).map_or(Total::Unknown, Total::Known));
            });
            return walk;
        }
        if off_disk(&path) {
            done(Total::Unknown);
            return walk;
        }
        let shared = shared(cx);
        spawn_thread("folder-total", move || {
            done(
                shared
                    .cached_total(&*fs, &path)
                    .map_or(Total::Ask, Total::Known),
            );
        });
        walk
    }

    /// Works out the totals of `paths` one after the other on a low-priority thread (the
    /// selected folders the status row was asked about, #991); `each` is called from it with each
    /// result (`None`: unreadable, or not on this disk). Stops at the next folder once dropped.
    pub(super) fn start_each(
        paths: Vec<PathBuf>,
        fs: Arc<dyn Fs>,
        cx: &mut App,
        each: impl Fn(PathBuf, Option<u64>) + Send + 'static,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let shared = shared(cx);
        let walk = Self {
            cancel: Arc::clone(&cancel),
            turns: Some(Arc::clone(&shared.turns)),
        };
        spawn_thread("folder-totals", move || {
            #[cfg(not(test))]
            crate::platform::sys::lower_io_priority();
            for path in paths {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let bytes = if in_archive(&path) {
                    archived_total(&*fs, &path)
                } else if off_disk(&path) {
                    None
                } else {
                    shared.total_of(&*fs, &path, &cancel)
                };
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                each(path, bytes);
            }
        });
        walk
    }

    /// Stops the walk; its result, if it still arrives, is `None`.
    pub(super) fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(turns) = &self.turns {
            turns.wake_walks();
        }
    }
}

impl Drop for TotalWalk {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Sizes of subfolders in this tab's current folder.
#[derive(Default)]
pub(crate) struct FolderSizes {
    /// Folder that `sizes` belongs to (computing or done)
    dir: Option<PathBuf>,
    /// Shared as `Arc` so background sorting doesn't copy it
    sizes: Arc<HashMap<Arc<str>, u64>>,
    /// Handed to the worker, not computed yet
    pending: HashSet<Arc<str>>,
    /// Not handed to the worker yet: off screen, not selected, not sorting by size
    waiting: HashMap<Arc<str>, Option<SystemTime>>,
    /// The worker's queue for `dir`
    queue: Option<Arc<SizeQueue>>,
    /// Bumped whenever `sizes` changes
    rev: u64,
    /// F5: recompute everything after the listing completes (old values stay visible)
    stale: bool,
    /// Each subfolder's mtime when computed (recompute if it changes)
    seen: HashMap<Arc<str>, Option<SystemTime>>,
    /// Listing version at the last recompute check
    checked_version: u64,
    /// [`SharedSizes::outdated_rev`] when the sizes were last looked at for ones gone out of date
    outdated_seen: u64,
    /// Tree revision and listing version when the expanded folders were last looked at
    /// ([`Explorer::track_expanded_folders`])
    tree_checked: Option<(u64, u64)>,
    /// What the app knows of every folder, while the setting is on: the search results show the
    /// sizes in it ([`Explorer::hit_size`]).
    shared: Option<Arc<SharedSizes>>,
}

/// Subfolders for one tab's worker thread to compute, in order. The thread runs while there is
/// work and quits when the queue is empty; adding more starts it again.
struct SizeQueue {
    dir: PathBuf,
    /// Take sizes another tab computed meanwhile (not after F5)
    reuse: bool,
    cancel: AtomicBool,
    /// Told when the queue stops, as its walk may be waiting for its turn.
    turns: Arc<DiskTurns>,
    /// The queue, and whether a thread is working on it.
    todo: Mutex<(Todo, bool)>,
}

type Todo = VecDeque<(Arc<str>, Option<SystemTime>)>;

/// A tab's size worker. If it stops without finishing its queue, the list must not wait for
/// those folders forever before sorting by size: a folder it panicked on is reported unknown
/// and the rest are left for a new worker ([`Explorer::handle_folder_size`] starts one); if its
/// thread couldn't start at all, they are all reported unknown.
struct SizeWorker {
    queue: Arc<SizeQueue>,
    tx: flume::Sender<AppEvent>,
    /// The thread started.
    started: bool,
    /// The folder being computed.
    current: Option<Arc<str>>,
    /// Stopped as it should: the queue ran out or the folder was left.
    finished: bool,
}

impl SizeWorker {
    fn send(&self, name: Arc<str>, bytes: Option<u64>) {
        let _ = self.tx.send(AppEvent::FolderSize {
            dir: self.queue.dir.clone(),
            name,
            bytes,
        });
    }

    const fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for SizeWorker {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let lost: Vec<Arc<str>> = {
            let mut todo = self.queue.todo.lock();
            // No thread works on the queue anymore: the next request starts one.
            todo.1 = false;
            match self.current.take() {
                Some(name) if self.started => vec![name],
                current => current
                    .into_iter()
                    .chain(todo.0.drain(..).map(|(name, _)| name))
                    .collect(),
            }
        };
        log::warn!(
            "folder sizes stopped in {}: {} left unknown",
            self.queue.dir.display(),
            lost.len()
        );
        for name in lost {
            self.send(name, None);
        }
    }
}

impl FolderSizes {
    fn stop(&mut self) {
        if let Some(queue) = self.queue.take() {
            queue.cancel.store(true, Ordering::Relaxed);
            queue.turns.wake_walks();
        }
    }

    /// Recompute after the listing reloads (F5).
    pub(crate) fn invalidate(&mut self) {
        self.stop();
        self.stale = true;
    }

    /// Drop everything (folder changed or setting turned off).
    fn clear(&mut self) {
        self.stop();
        self.dir = None;
        self.stale = false;
        self.pending.clear();
        self.waiting.clear();
        self.seen.clear();
        self.tree_checked = None;
        if !self.sizes.is_empty() {
            self.sizes = Arc::default();
            self.rev += 1;
        }
    }

    /// "Calculate folder sizes" is on, as of the last frame.
    pub(super) const fn is_on(&self) -> bool {
        self.shared.is_some()
    }

    /// Whether the sizes are those [`Self::set_known`] last got for `dir` at `revision`.
    pub(super) fn is_from(&self, dir: &Path, revision: u64) -> bool {
        self.of(dir) && self.checked_version == revision
    }

    /// The sizes of `dir`'s subfolders are known without a walk: an archive says them.
    pub(super) fn set_known(&mut self, dir: PathBuf, sizes: HashMap<Arc<str>, u64>, revision: u64) {
        self.clear();
        self.dir = Some(dir);
        self.sizes = Arc::new(sizes);
        self.rev += 1;
        self.checked_version = revision;
    }

    /// Whether the sizes are of `dir`'s subfolders.
    pub(crate) fn of(&self, dir: &Path) -> bool {
        self.dir.as_deref() == Some(dir)
    }

    /// Some folders are still being computed.
    pub(crate) fn computing(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Revision of the computed sizes, if any (sorting uses it to decide whether to re-sort).
    pub(crate) fn revision(&self) -> Option<u64> {
        (!self.sizes.is_empty()).then_some(self.rev)
    }

    /// Current sizes (name -> bytes) for sorting.
    pub(crate) fn snapshot(&self) -> Arc<HashMap<Arc<str>, u64>> {
        Arc::clone(&self.sizes)
    }
}

impl Drop for FolderSizes {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What the Size column shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FolderSize {
    /// Not computed (setting off, network location)
    Unknown,
    /// Done; `fresh` means computed this time (or recently enough to reuse) rather than an old
    /// cached value
    Known { bytes: u64, fresh: bool },
    /// Still computing (or waiting to be shown) with no old value
    Computing,
}

/// The "Calculate folder sizes" setting.
pub(super) fn enabled(cx: &App) -> bool {
    cx.try_global::<crate::settings::GlobalSettings>()
        .is_some_and(|g| g.0.read(cx).settings.folder_sizes)
}

/// Subfolder names with their modified times, as listed.
type Subfolders = Vec<(Arc<str>, Option<SystemTime>)>;

impl Explorer {
    /// Before each render: once the current folder is listed, look up what is known and hand
    /// what isn't to the worker (the ones on screen, selected, or all when sorting by size).
    pub(super) fn sync_folder_sizes(&mut self, cx: &mut Context<Self>) {
        let calculate = enabled(cx);
        if calculate != self.folder_sizes.shared.is_some() {
            self.folder_sizes.shared = calculate.then(|| shared(cx));
        }
        let on = calculate && !self.search.mode;
        let shown = self.model.as_ref().map(|m| m.path.as_path());
        let archived = shown.is_some_and(in_archive);
        // Folder changed (or turned off): drop the previous folder's sizes, or same-named
        // subfolders would show wrong values.
        if self.folder_sizes.dir.is_some() && (!on || self.folder_sizes.dir.as_deref() != shown) {
            self.folder_sizes.clear();
            self.ensure_sorted(cx);
        }
        if !on {
            return;
        }
        // Nothing to walk in an archive: it says how much is in each folder.
        if archived {
            self.sync_archived_sizes(cx);
            return;
        }
        let Some(model) = self.model.as_ref().filter(|m| m.complete) else {
            return;
        };
        if self.folder_sizes.dir.as_deref() == Some(model.path.as_path())
            && !self.folder_sizes.stale
        {
            self.refresh_changed_sizes();
            self.refresh_outdated_sizes(cx);
            self.track_expanded_folders(cx);
            self.request_needed_sizes(cx);
            return;
        }
        let path = model.path.clone();
        // Skip network locations; while the local check is still running, wait (it redraws when
        // done).
        if !self.media.update(cx, |m, _| m.media_allowed(&path)) {
            return;
        }
        let dirs: Subfolders = model
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Dir)
            .map(|e| (Arc::clone(&e.name), e.modified))
            .collect();
        self.folder_sizes.checked_version = model.version;
        self.folder_sizes.stop();
        // F5 walks everything again; otherwise recent sizes are used as they are.
        let reuse = !std::mem::take(&mut self.folder_sizes.stale);
        let shared = shared(cx);
        // Read before the sizes are, so one marked meanwhile is seen at the next look.
        self.folder_sizes.outdated_seen = shared.outdated_rev.load(Ordering::Relaxed);
        let mut sizes = HashMap::new();
        let mut waiting = HashMap::new();
        let folder = key(&path);
        for (name, modified) in &dirs {
            let known = shared.get_key(&child_key(&folder, name));
            if let Some(known) = known {
                sizes.insert(Arc::clone(name), known.size.bytes);
            }
            if !(reuse && known.is_some_and(|k| k.reusable(*modified))) {
                waiting.insert(Arc::clone(name), *modified);
            }
        }
        self.folder_sizes.sizes = Arc::new(sizes);
        self.folder_sizes.rev += 1;
        self.folder_sizes.pending.clear();
        self.folder_sizes.waiting = waiting;
        self.folder_sizes.seen = dirs.into_iter().collect();
        self.folder_sizes.tree_checked = None;
        self.folder_sizes.dir = Some(path.clone());
        self.folder_sizes.queue = Some(Arc::new(SizeQueue {
            dir: path,
            reuse,
            cancel: AtomicBool::new(false),
            turns: Arc::clone(&shared.turns),
            todo: Mutex::default(),
        }));
        self.track_expanded_folders(cx);
        // With previous values, sort by them first when sorting by size.
        self.ensure_sorted(cx);
        self.request_needed_sizes(cx);
    }

    /// Hands waiting subfolders to the worker when something needs them: sorting by size (all),
    /// or a selection total (the selected ones). Those on screen are asked for by the list itself
    /// ([`Self::folder_sizes_shown`]).
    fn request_needed_sizes(&mut self, cx: &mut App) {
        if self.folder_sizes.waiting.is_empty() {
            return;
        }
        let names: Vec<Arc<str>> = if self.sort.uses(arke_core::SortColumn::Size) {
            // In the list's order (the worker takes one at a time): a map's order was random, so
            // a slow folder could come first and hold up the rest at random.
            let in_list: Vec<Arc<str>> = self.model.as_ref().map_or_default(|m| {
                m.entries
                    .iter()
                    .filter(|e| self.folder_sizes.waiting.contains_key(&e.name))
                    .map(|e| Arc::clone(&e.name))
                    .collect()
            });
            // Anything waiting that the listing no longer has goes last. Not the rows of expanded
            // folders: the sort doesn't use them, so they are computed once on screen.
            let listed: std::collections::HashSet<&Arc<str>> = in_list.iter().collect();
            let rest: Vec<Arc<str>> = self
                .folder_sizes
                .waiting
                .keys()
                .filter(|n| !listed.contains(n) && arke_core::tree::parent(n).is_none())
                .cloned()
                .collect();
            drop(listed);
            let mut names = in_list;
            names.extend(rest);
            names
        } else {
            // Through what is waiting, which gets shorter, not the selection, which can be
            // every file of a big folder.
            let waiting = self.folder_sizes.waiting.keys();
            waiting
                .filter(|n| self.selection.contains(n))
                .cloned()
                .collect()
        };
        self.request_sizes(names, cx);
    }

    /// The list is drawing rows `range` of `entries`: subfolders among them that are still
    /// waiting get computed next.
    pub(super) fn folder_sizes_shown(
        &mut self,
        entries: &[arke_core::Entry],
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.folder_sizes.waiting.is_empty() {
            return;
        }
        // The list may ask for rows past the end.
        let end = range.end.min(entries.len());
        let shown: Vec<Arc<str>> = entries
            .get(range.start.min(end)..end)
            .unwrap_or_default()
            .iter()
            .filter(|e| self.folder_sizes.waiting.contains_key(&e.name))
            .map(|e| Arc::clone(&e.name))
            .collect();
        if shown.is_empty() {
            return;
        }
        // Not while drawing: the worker's results come back as events anyway.
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| this.request_sizes(shown, cx));
        });
    }

    /// Moves `names` from waiting to the worker's queue, starting the worker if it is idle.
    fn request_sizes(&mut self, names: Vec<Arc<str>>, cx: &mut App) {
        let mut todo: Subfolders = Vec::new();
        let dir = self.folder_sizes.dir.clone();
        for name in names {
            // A folder an operation is deleting or moving right now stays waiting: walked while it
            // emptied, it was walked again at every change, and deleting 20,000 files took three
            // times as long (42.7 s against 13.8 s, 12-18). Its row asks again once drawn after.
            if dir
                .as_ref()
                .is_some_and(|d| arke_core::watches::held(&d.join(&*name)))
            {
                continue;
            }
            if let Some(modified) = self.folder_sizes.waiting.remove(&name) {
                self.folder_sizes.pending.insert(Arc::clone(&name));
                todo.push((name, modified));
            }
        }
        if todo.is_empty() {
            return;
        }
        self.enqueue_sizes(todo, cx);
    }

    fn enqueue_sizes(&mut self, todo: Subfolders, cx: &mut App) {
        let Some(queue) = self.folder_sizes.queue.clone() else {
            return;
        };
        let start = {
            let mut guard = queue.todo.lock();
            guard.0.extend(todo);
            !std::mem::replace(&mut guard.1, true)
        };
        if start {
            self.start_size_worker(queue, cx);
        }
    }

    /// Listing changed (watcher saw adds or edits): recompute new subfolders and ones whose mtime
    /// changed.
    fn refresh_changed_sizes(&mut self) {
        let Some(model) = self.model.as_ref() else {
            return;
        };
        if model.version == self.folder_sizes.checked_version || self.folder_sizes.computing() {
            return;
        }
        self.folder_sizes.checked_version = model.version;
        let changed: Subfolders = model
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Dir)
            .filter(|e| self.folder_sizes.seen.get(&e.name) != Some(&e.modified))
            .map(|e| (Arc::clone(&e.name), e.modified))
            .collect();
        if changed.is_empty() {
            return;
        }
        self.folder_sizes.seen.extend(changed.iter().cloned());
        // Like the rest: computed once on screen (or needed by the sort or the selection).
        self.folder_sizes.waiting.extend(changed);
    }

    /// Sizes shown that went out of date since the last look (#1349): something changed deep
    /// inside a subfolder, which no change in this listing shows, and another tab's watcher, or an
    /// operation, marked its cached size. They are walked again like any other size that waits:
    /// once on screen, or needed by the sort or the selection, and show the old value meanwhile.
    /// A load per frame when nothing changed.
    fn refresh_outdated_sizes(&mut self, cx: &mut App) {
        let Some(dir) = self.folder_sizes.dir.clone() else {
            return;
        };
        let shared = shared(cx);
        let rev = shared.outdated_rev.load(Ordering::Relaxed);
        if rev == self.folder_sizes.outdated_seen {
            return;
        }
        self.folder_sizes.outdated_seen = rev;
        let mut stale = Vec::new();
        {
            let folder = key(&dir);
            let known = shared.known.lock();
            for (name, modified) in &self.folder_sizes.seen {
                // Already being worked out, or waiting to be.
                if self.folder_sizes.pending.contains(name)
                    || self.folder_sizes.waiting.contains_key(name)
                {
                    continue;
                }
                if known
                    .get(&child_key(&folder, name))
                    .is_some_and(|k| k.outdated)
                {
                    stale.push((Arc::clone(name), *modified));
                }
            }
        }
        self.folder_sizes.waiting.extend(stale);
    }

    /// The folders inside expanded folders (the Details view's tree, #1193) get sizes too, like
    /// the folder's own subfolders: their rows are named by their path from the folder shown, so
    /// they go in the same tables without meeting a subfolder's name. What the cache knows is shown
    /// at once (a walk of the subfolder above already kept the levels below it); the rest is
    /// computed once on screen or selected. Looked at only when an expansion or a listing changes,
    /// not on every render.
    fn track_expanded_folders(&mut self, cx: &mut App) {
        let Some(version) = self.model.as_ref().map(|m| m.version) else {
            return;
        };
        let mark = (self.tree_revision(), version);
        if self.folder_sizes.tree_checked == Some(mark) {
            return;
        }
        self.folder_sizes.tree_checked = Some(mark);
        let (Some(dir), Some(queue)) = (
            self.folder_sizes.dir.clone(),
            self.folder_sizes.queue.clone(),
        ) else {
            return;
        };
        let Some(entries) = self.tree_view() else {
            return;
        };
        let shared = shared(cx);
        let folder = key(&dir);
        let mut changed = false;
        for entry in entries
            .iter()
            .filter(|e| e.kind == EntryKind::Dir && arke_core::tree::parent(&e.name).is_some())
        {
            if self.folder_sizes.seen.get(&entry.name) == Some(&entry.modified) {
                continue;
            }
            let name = Arc::clone(&entry.name);
            self.folder_sizes
                .seen
                .insert(Arc::clone(&name), entry.modified);
            let known = shared.get_key(&child_key(&folder, &name));
            if let Some(known) = known {
                Arc::make_mut(&mut self.folder_sizes.sizes)
                    .insert(Arc::clone(&name), known.size.bytes);
                changed = true;
            }
            if !(queue.reuse && known.is_some_and(|k| k.reusable(entry.modified))) {
                self.folder_sizes.waiting.insert(name, entry.modified);
            }
        }
        if changed {
            self.folder_sizes.rev += 1;
        }
    }

    /// Computes the queued subfolders on a background thread, from the index when it covers the
    /// folder, otherwise one by one by walking. Quits when the queue is empty.
    fn start_size_worker(&self, queue: Arc<SizeQueue>, cx: &mut App) {
        let fs = Arc::clone(&self.services.fs);
        let index = crate::global_search::GlobalSearch::local_service(cx);
        let shared = shared(cx);
        // Made out here so that a thread that can't start reports its folders too.
        let mut worker = SizeWorker {
            queue,
            tx: self.events_tx.clone(),
            started: false,
            current: None,
            finished: false,
        };
        spawn_thread("folder-sizes", move || {
            worker.started = true;
            // Not in tests: a lowest-priority thread can starve for many seconds while the whole
            // suite saturates the CPU, and the tests wait on it with a wall-clock deadline.
            #[cfg(not(test))]
            crate::platform::sys::lower_io_priority();
            let queue = Arc::clone(&worker.queue);
            let path = &queue.dir;
            let cancel = &queue.cancel;
            // Changes there are seen from before the index is asked, so what it says is good
            // until one is.
            let followed = shared.follow(&*fs, path);
            // Its answers are the subfolders' sizes, one level down.
            let mut asking = shared.begin(path, 1, followed);
            // The index answers the whole folder in one pass (subfolders it lacks are walked).
            let indexed: HashMap<String, DirSize> = index
                .and_then(|svc| svc.child_dir_sizes(path, cancel))
                .map_or_default(|sizes| {
                    sizes
                        .into_iter()
                        .map(|(name, size)| (name.to_lowercase(), size))
                        .collect()
                });
            loop {
                let next = {
                    let mut guard = queue.todo.lock();
                    let next = guard.0.pop_front();
                    if next.is_none() {
                        guard.1 = false;
                    }
                    next
                };
                let Some((name, modified)) = next else {
                    worker.finish();
                    return;
                };
                if cancel.load(Ordering::Relaxed) {
                    worker.finish();
                    return;
                }
                worker.current = Some(Arc::clone(&name));
                let full = path.join(&*name);
                if let Some(&size) = indexed.get(&name.to_lowercase()) {
                    // No walk took any time for it: where changes aren't followed, the index is
                    // asked again next time.
                    asking.reading();
                    asking.put(&full, size, modified);
                    worker.current = None;
                    worker.send(name, Some(size.bytes));
                    continue;
                }
                let size = shared.walk(&*fs, &full, modified, queue.reuse, cancel);
                if cancel.load(Ordering::Relaxed) {
                    worker.finish();
                    return;
                }
                worker.current = None;
                worker.send(name, size.map(|s| s.bytes));
            }
        });
    }

    pub(super) fn handle_folder_size(
        &mut self,
        dir: &Path,
        name: Arc<str>,
        bytes: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if self.folder_sizes.dir.as_deref() != Some(dir) {
            return;
        }
        self.folder_sizes.pending.remove(&name);
        let before = self.folder_sizes.sizes.get(&name).copied();
        if before != bytes {
            // Same as the last value: leave it so no re-sort is needed.
            let sizes = Arc::make_mut(&mut self.folder_sizes.sizes);
            match bytes {
                Some(bytes) => sizes.insert(Arc::clone(&name), bytes),
                None => sizes.remove(&name),
            };
            self.folder_sizes.rev += 1;
        }
        // A worker that stopped on a folder (see `SizeWorker`) left the rest queued: go on.
        if let Some(queue) = self.folder_sizes.queue.clone() {
            let restart = {
                let mut todo = queue.todo.lock();
                let idle = !todo.0.is_empty() && !todo.1;
                todo.1 |= idle;
                idle
            };
            if restart {
                self.start_size_worker(queue, cx);
            }
        }
        // Re-sort when sorting by size (always once when everything is done).
        self.ensure_sorted(cx);
        cx.notify();
    }

    /// The watcher saw a change in the folder shown: cached sizes of it and the folders above it
    /// are out of date.
    pub(super) fn folder_contents_changed(&self, cx: &mut App) {
        if let Some(path) = self.model.as_ref().map(|m| m.path.as_path())
            && shared(cx).outdate_with_ancestors(path)
        {
            cx.set_global(SizesOutdated);
        }
    }

    #[cfg(test)]
    pub(crate) fn folder_sizes_computing(&self) -> bool {
        self.folder_sizes.computing()
    }

    /// How many subfolders were handed to the worker and are not computed yet.
    #[cfg(test)]
    pub(crate) fn folder_sizes_pending(&self) -> usize {
        self.folder_sizes.pending.len()
    }

    /// The folder sizes' bookkeeping, for a test that timed out waiting on them.
    #[cfg(test)]
    pub(crate) fn folder_sizes_state(&self) -> String {
        let f = &self.folder_sizes;
        let queue = f.queue.as_ref().map(|q| {
            let (todo, running) = {
                let t = q.todo.lock();
                (
                    t.0.iter().map(|x| Arc::clone(&x.0)).collect::<Vec<_>>(),
                    t.1,
                )
            };
            let cancel = q.cancel.load(Ordering::Relaxed);
            format!("todo={todo:?} running={running} cancel={cancel}")
        });
        format!(
            "dir={:?} sizes={:?} pending={:?} waiting={:?} stale={} queue={queue:?} rev={}",
            f.dir,
            f.sizes,
            f.pending,
            f.waiting.keys().collect::<Vec<_>>(),
            f.stale,
            f.rev
        )
    }

    /// What the Size column shows for subfolder `name`.
    pub(crate) fn folder_size(&self, name: &str) -> FolderSize {
        if self.folder_sizes.is_on()
            && let Some(bytes) = self.archived_size(name)
        {
            return FolderSize::Known { bytes, fresh: true };
        }
        if self.folder_sizes.dir.is_none() {
            // Not worked out by the list here: one the status row was asked for, if any.
            return self.asked_size(name);
        }
        let pending = self.folder_sizes.pending.contains(name)
            || self.folder_sizes.waiting.contains_key(name);
        match self.folder_sizes.sizes.get(name) {
            Some(&bytes) => FolderSize::Known {
                bytes,
                fresh: !pending,
            },
            None if pending => FolderSize::Computing,
            None => FolderSize::Unknown,
        }
    }

    /// What the Size column shows for a search hit that is a folder: the size the app knows from
    /// a list that worked it out, in this tab or another. Nothing is walked for a hit, as a
    /// search can find folders all over the disks, anew with every character typed.
    pub(super) fn hit_size(&self, hit: &arke_core::SearchHit) -> FolderSize {
        let Some(shared) = &self.folder_sizes.shared else {
            return FolderSize::Unknown;
        };
        let is_folder = hit.entry.kind == EntryKind::Dir;
        let Some(results) = self.search.results.as_ref().filter(|_| is_folder) else {
            return FolderSize::Unknown;
        };
        let known = shared.get(&results.root.join(&*hit.rel));
        known.map_or(FolderSize::Unknown, |known| FolderSize::Known {
            bytes: known.size.bytes,
            // Nothing works it out again here, so one a list would is shown as out of date.
            fresh: known.reusable_to_the_second(hit.entry.modified),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::Entry;
    use arke_core::fake::FakeFs;

    /// Sizes on solid-state disks: walks don't wait for each other.
    fn test_shared() -> Arc<SharedSizes> {
        Arc::new(SharedSizes::new(Arc::new(DiskTurns::new(|_| Some(false)))))
    }

    fn size(bytes: u64) -> DirSize {
        DirSize {
            bytes,
            files: 1,
            partial: false,
        }
    }

    fn file(name: &str, size: u64) -> Entry {
        Entry::new(name, EntryKind::File, size, None, 0)
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, None, 0)
    }

    #[test]
    fn changes_outdate_the_folder_and_its_ancestors() {
        let shared = test_shared();
        let u = Path::new("u");
        let (a, c) = (u.join("a"), u.join("c"));
        let b = a.join("b");
        let all = [u.to_path_buf(), a.clone(), b.clone(), c.clone()];
        {
            let walk = shared.begin(u, SEED_DEPTH, true);
            for p in &all {
                walk.put(p, size(1), None);
            }
        }
        shared.outdate_with_ancestors(&b);
        // Walked again, but the last value is still there to show.
        assert_eq!(shared.get(&a).map(|k| k.size.bytes), Some(1));
        let left: Vec<bool> = all
            .iter()
            .map(|p| shared.reusable(p, None).is_some())
            .collect();
        assert_eq!(left, [false, false, false, true]);
        // A changed modified time means changed direct contents.
        let at = Some(SystemTime::now());
        assert_eq!(shared.reusable(&c, at), None);
    }

    /// A size is good until a change inside is seen, not for a set time; where changes can't be
    /// followed, for as long as its walk took.
    #[test]
    fn a_size_lasts_until_a_change_or_as_long_as_its_walk_took() {
        let now = Instant::now();
        let known = |until| Known {
            size: size(1),
            modified: None,
            until,
            outdated: false,
        };
        assert!(known(None).recent(), "followed: until a change");
        assert!(
            !known(Some(trusted_until(now, Duration::ZERO))).recent(),
            "a walk that took no time is walked again at once"
        );
        let hour = Duration::from_secs(3600);
        assert!(known(Some(trusted_until(now, hour))).recent());
        assert!(
            !Known {
                outdated: true,
                ..known(None)
            }
            .recent()
        );
    }

    /// #937: going back to a folder whose size is known doesn't walk it again, however long
    /// after, until something inside changes; then only the folders the change was in are read.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_size_is_walked_again_only_after_a_change_inside() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\v", vec![dir("big")]);
        fs.insert_dir(
            r"C:\v\big",
            vec![dir("deep"), dir("other"), file("a", 1000)],
        );
        fs.insert_dir(r"C:\v\big\deep", vec![file("b", 20)]);
        fs.insert_dir(r"C:\v\big\other", vec![dir("sub")]);
        fs.insert_dir(r"C:\v\big\other\sub", vec![file("c", 3)]);
        let shared = test_shared();
        let never = AtomicBool::new(false);
        let big = Path::new(r"C:\v\big");
        let total = || shared.total_of(&*fs, big, &never);

        let reads = fs.read_dir_calls();
        assert_eq!(total(), Some(1023));
        assert_eq!(fs.read_dir_calls() - reads, 4, "big, deep, other, sub");
        assert_eq!(
            fs.watcher_count(Path::new(r"C:\")),
            1,
            "the volume's changes are followed"
        );

        // Nothing changed: used as it is.
        let reads = fs.read_dir_calls();
        assert_eq!(total(), Some(1023));
        assert_eq!(fs.read_dir_calls(), reads, "not walked again");

        // A file added deep inside, as the volume's watch reports it.
        fs.add_file(Path::new(r"C:\v\big\deep"), "more", 5000);
        fs.emit(
            Path::new(r"C:\"),
            &WatchEvent::Changed(vec![PathBuf::from(r"C:\v\big\deep\more")]),
        );
        assert_eq!(shared.reusable(big, None), None);
        let reads = fs.read_dir_calls();
        assert_eq!(total(), Some(6023));
        assert_eq!(
            fs.read_dir_calls() - reads,
            2,
            "big and deep: other's size is still known"
        );
    }

    /// A change inside a folder while it is walked: what the walk found may have missed it, so it
    /// is walked again next time (showing what was found meanwhile).
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_change_during_a_walk_leaves_its_size_out_of_date() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\v", vec![dir("big")]);
        fs.insert_dir(r"C:\v\big", vec![dir("deep"), file("a", 1)]);
        fs.insert_dir(r"C:\v\big\deep", vec![file("b", 1)]);
        fs.hang(r"C:\v\big\deep");
        let shared = test_shared();
        let big = Path::new(r"C:\v\big");
        let reads = fs.read_dir_calls();
        let walk = {
            let (shared, fs) = (Arc::clone(&shared), Arc::clone(&fs));
            std::thread::spawn(move || {
                shared.total_of(&*fs, Path::new(r"C:\v\big"), &AtomicBool::new(false))
            })
        };
        // Big was listed and deep is being read (it hangs).
        while fs.read_dir_calls() < reads + 2 {
            std::thread::yield_now();
        }
        fs.emit(
            Path::new(r"C:\"),
            &WatchEvent::Changed(vec![PathBuf::from(r"C:\v\big\deep\b")]),
        );
        fs.release(Path::new(r"C:\v\big\deep"));
        assert_eq!(walk.join().unwrap(), Some(2));
        assert_eq!(shared.reusable(big, None), None, "walked again next time");
        assert_eq!(
            shared.get(big).map(|k| k.size.bytes),
            Some(2),
            "shown meanwhile"
        );
    }

    /// Where the volume's changes can't be followed (the system refuses the watch), a size is
    /// used for as long as its walk took rather than until a change.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn where_changes_cant_be_followed_a_size_lasts_as_long_as_its_walk() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\v", vec![dir("big")]);
        fs.insert_dir(r"C:\v\big", vec![file("a", 1)]);
        fs.fail(r"C:\", std::io::ErrorKind::Unsupported);
        let shared = test_shared();
        let big = Path::new(r"C:\v\big");
        assert_eq!(shared.total_of(&*fs, big, &AtomicBool::new(false)), Some(1));
        assert_eq!(fs.watcher_count(Path::new(r"C:\")), 0);
        assert!(
            shared.get(big).is_some_and(|k| k.until.is_some()),
            "good for the walk's time only"
        );
    }

    /// A change the system names by a short name (`PROJEC~1`) can't be matched to the sizes,
    /// which go by long names: everything below the folder holding it is out of date.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_short_name_in_a_change_outdates_everything_below_the_folder_holding_it() {
        assert_eq!(
            Change::at(Path::new(r"C:\Data\PROJEC~1\a.txt")),
            Change::Below(key(Path::new(r"C:\Data")))
        );
        assert_eq!(
            Change::at(Path::new(r"C:\Data\Projects\a.txt")),
            Change::At(key(Path::new(r"c:\data\projects\A.TXT")))
        );
        let shared = test_shared();
        {
            let walk = shared.begin(Path::new(r"C:\"), SEED_DEPTH, true);
            for path in [
                r"C:\Data",
                r"C:\Data\Projects",
                r"C:\Data\Projects\x",
                r"C:\Other",
            ] {
                walk.put(Path::new(path), size(1), None);
            }
        }
        shared.changed(&Change::at(Path::new(r"C:\Data\PROJEC~1\a.txt")));
        let good = |path: &str| shared.reusable(Path::new(path), None).is_some();
        assert!(!good(r"C:\Data\Projects\x"), "below it");
        assert!(!good(r"C:\Data"));
        assert!(good(r"C:\Other"));
    }

    /// A walk notes changes inside only as deep as the sizes it keeps, so a folder that changes
    /// over and over during a long walk is noted once.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_walk_notes_changes_as_deep_as_the_sizes_it_keeps() {
        let shared = test_shared();
        let walk = shared.begin(Path::new(r"C:\v"), 1, true);
        for i in 0..3 {
            shared.changed(&Change::at(Path::new(&format!(r"C:\v\a\deep\f{i}"))));
        }
        shared.changed(&Change::at(Path::new(r"C:\elsewhere\f")));
        assert_eq!(
            *walk.log.changes.lock(),
            HashSet::from([Change::At(key(Path::new(r"C:\v\a")))])
        );
        // What it keeps there is out of date; beside it, not.
        walk.put(Path::new(r"C:\v\a"), size(1), None);
        walk.put(Path::new(r"C:\v\b"), size(1), None);
        assert_eq!(shared.reusable(Path::new(r"C:\v\a"), None), None);
        assert_eq!(shared.reusable(Path::new(r"C:\v\b"), None), Some(1));
    }
}
