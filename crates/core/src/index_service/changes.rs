//! Recording changes: the folder watches, and stat'ing changed paths (from a watch or the
//! journal) into the overlay.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Instant;

use super::{
    MOVED_IN_MAX, NEEDLESS_REMOVALS_EVERY, OVERLAY_MAX, RELIST_COST_FACTOR, RELIST_KEPT,
    RELIST_WAIT_MAX, RESCAN_MIN_GAP, Rebuild, SETTLE, Shared, spawn,
};
use crate::fs::WatchEvent;
use crate::index::{RootFailure, Seen, descends_into, is_indexable};
use crate::journal::Cursor;

impl Shared {
    /// Watches the roots that don't use the journal.
    pub(super) fn watch_roots(&self, weak: &Weak<Self>) {
        let journaled = self.journaled.lock().clone();
        let which: Vec<usize> = (0..self.opts.roots.len())
            .filter(|&i| !journaled.get(i).copied().unwrap_or(false))
            .collect();
        self.watch_roots_at(weak, &which);
    }

    /// Watches the roots at `which`, but none there is no permission to list: nothing of it is in
    /// the index, and it can't be watched either.
    pub(super) fn watch_roots_at(&self, weak: &Weak<Self>, which: &[usize]) {
        let mut all = true;
        for (i, root) in which
            .iter()
            .filter_map(|&i| self.opts.roots.get(i).map(|root| (i, root)))
        {
            if self.root_failure(i) == Some(RootFailure::Denied) {
                continue;
            }
            let weak = Weak::clone(weak);
            let watched = self.fs.watch_tree(
                root,
                Box::new(move |event| {
                    if let Some(shared) = weak.upgrade() {
                        shared.on_event(event);
                    }
                }),
            );
            match watched {
                Ok(w) => self.watchers.lock().push(w),
                // The watcher's own error doesn't say so (it calls such a drive not found).
                Err(_) if self.probe_root(i) == Some(RootFailure::Denied) => {
                    self.note_root(i, Some(RootFailure::Denied));
                }
                Err(err) => {
                    all = false;
                    log::warn!("cannot watch {}: {err}", root.display());
                }
            }
        }
        if all {
            self.watch_epoch.fetch_add(1, Ordering::AcqRel);
        }
        self.watch_alive.store(all, Ordering::Release);
    }

    /// Whether the index is known to hold what's on disk now: every journaled root is caught
    /// up, and the others were walked in this run while the folder watcher was working, which
    /// it still is. Not so for a saved index of a share loaded at startup (changes made while
    /// Arke was closed aren't in it), or once the watcher failed or lost events (until a walk
    /// after watching again).
    pub(super) fn is_current(&self) -> bool {
        let journaled = self.journaled.lock().clone();
        let caught_up = self.caught_up.lock().clone();
        let watched = self.has_unjournaled();
        let journals_ok = (0..self.opts.roots.len()).all(|i| {
            !journaled.get(i).copied().unwrap_or(false)
                || caught_up.get(i).copied().unwrap_or(false)
        });
        let epoch = self.watch_epoch.load(Ordering::Acquire);
        journals_ok
            && (!watched
                || (self.watch_alive.load(Ordering::Acquire)
                    && !self.watch_partial.load(Ordering::Acquire)
                    && epoch != 0
                    && self.fresh_epoch.load(Ordering::Acquire) == epoch))
    }

    fn on_event(self: &Arc<Self>, event: WatchEvent) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        if matches!(event, WatchEvent::Rescan) {
            // Events lost, or the watch broke (a share went away): the index can't be trusted to
            // be current until a walk after watching again.
            self.watch_alive.store(false, Ordering::Release);
        }
        match event {
            WatchEvent::Changed(paths) => self.enqueue(paths.into_iter().map(|p| (p, false))),
            // Not a reason to walk now: a walk would only watch as much again. What isn't
            // watched catches up at the next walk, which tries to watch it again.
            WatchEvent::Partial => {
                if !self.watch_partial.swap(true, Ordering::AcqRel) {
                    log::info!("global search: changes are watched in only part of the folders");
                    (self.on_change)();
                }
            }
            WatchEvent::Rescan => match self.age() {
                Some(age) if age < RESCAN_MIN_GAP => {
                    let wait = RESCAN_MIN_GAP.saturating_sub(age);
                    log::info!(
                        "global search: folder watch lost events, rebuilding in {} s",
                        wait.as_secs()
                    );
                    self.schedule(Rebuild::WatchOverflow, Instant::now() + wait);
                }
                _ => self.request_build(Rebuild::WatchOverflow),
            },
        }
    }

    /// With skip-build-dirs: the `node_modules`, Rust project's `target` and the like the path is
    /// inside (the outermost; the last segment itself is still recorded, so a path that is one
    /// isn't inside it). `target` only counts next to a `Cargo.toml`; results are cached.
    fn build_dir_of(&self, path: &Path) -> Option<PathBuf> {
        if !self.opts.skip_build_dirs {
            return None;
        }
        let parts: Vec<_> = path.components().collect();
        let mut prefix = PathBuf::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            let name = part.as_os_str().to_string_lossy().to_lowercase();
            let build = crate::index::is_named_build_dir(&name)
                || (name == "target" && {
                    let known = self.cargo_targets.lock().get(&prefix).copied();
                    known.unwrap_or_else(|| {
                        let found = self.fs.stat(&prefix.join("Cargo.toml")).is_ok();
                        self.cargo_targets.lock().insert(prefix.clone(), found);
                        found
                    })
                });
            prefix.push(part);
            if build {
                return Some(prefix);
            }
        }
        None
    }

    /// The folder the index skips that `path` is inside (a build folder, an exclusion), whose
    /// changes aren't recorded.
    fn skipped_folder_of(&self, path: &Path) -> Option<PathBuf> {
        self.build_dir_of(path)
            .or_else(|| self.rules().excluded_folder_of(path).map(Path::to_path_buf))
    }

    /// Takes possibly changed paths and stats them in the background. A change inside a folder
    /// the index skips only marks that folder changed ([`SkippedChanges`]).
    ///
    /// [`SkippedChanges`]: super::SkippedChanges
    pub(super) fn enqueue(self: &Arc<Self>, paths: impl Iterator<Item = (PathBuf, bool)>) {
        let roots = &self.opts.roots;
        let mut skipped: Vec<PathBuf> = Vec::new();
        let too_many = {
            let mut pending = self.pending.lock();
            pending.extend(paths.filter(|(p, _)| {
                if !is_indexable(roots, p) {
                    return false;
                }
                let Some(folder) = self.skipped_folder_of(p) else {
                    return true;
                };
                // A build marks the same folder thousands of times in a row.
                if skipped.last() != Some(&folder) {
                    skipped.push(folder);
                }
                false
            }));
            // Too many at once (e.g. replaying a long absence): a rebuild is faster.
            let too_many = (pending.len() > OVERLAY_MAX).then_some(pending.len());
            if too_many.is_some() {
                pending.clear();
            }
            too_many
        };
        if !skipped.is_empty() {
            let mut changes = self.skipped.lock();
            for folder in &skipped {
                changes.mark(folder);
            }
        }
        if let Some(count) = too_many {
            self.request_build(Rebuild::TooManyChanges(count));
            return;
        }
        if !self.draining.swap(true, Ordering::AcqRel) {
            let weak = Arc::downgrade(self);
            spawn("index-update", &self.opts.thread_init, move || {
                if let Some(shared) = weak.upgrade() {
                    shared.drain();
                }
            });
        }
    }

    /// Stats accumulated paths one by one into the overlay.
    fn drain(self: &Arc<Self>) {
        loop {
            std::thread::sleep(SETTLE);
            let positions = self.positions_before_taking();
            let mut paths = std::mem::take(&mut *self.pending.lock());
            if paths.is_empty() {
                self.applied_up_to(positions);
                self.draining.store(false, Ordering::Release);
                // New paths arrived just before letting go: run another round.
                if self.pending.lock().is_empty() || self.draining.swap(true, Ordering::AcqRel) {
                    return;
                }
                continue;
            }
            paths.sort_unstable();
            // One record per path; if any was a move-in it counts as one (after sorting, true comes
            // last).
            paths.dedup_by(|later, earlier| {
                let same = later.0 == earlier.0;
                if same {
                    earlier.1 |= later.1;
                }
                same
            });
            // Folders that changed: the old contents of a folder replaced at the same path aren't
            // reported (their records name a parent that's gone), so these are compared with the
            // index once the batch is in.
            let mut dirs: Vec<PathBuf> = Vec::new();
            // For the index status: changes per folder, once per batch under one lock. Only
            // what got here counts, so folders the index skips (exclusions) never do.
            self.count_changes(&paths);
            // What the folders walked just now hold (lowercase names), so they aren't listed again.
            let mut listed: HashMap<PathBuf, HashSet<String>> = HashMap::new();
            for (path, moved_in) in paths {
                if self.stopped.load(Ordering::Relaxed) {
                    return;
                }
                let entry = match self.fs.stat(&path) {
                    Ok(entry) => entry,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        self.overlay.lock().record(path, None);
                        continue;
                    }
                    // Access denied etc.: unknown, don't record.
                    Err(_) => continue,
                };
                // Found under another spelling (the case changed, or a short 8.3 name): nothing is
                // left under this one, and the item is recorded under the name it has (#310).
                let path = match self.fs.listed_name(&path) {
                    Some(listed) => {
                        self.overlay.lock().record(path.clone(), None);
                        path.with_file_name(listed)
                    }
                    None => path,
                };
                let walk = moved_in && descends_into(&entry);
                self.overlay
                    .lock()
                    .record(path.clone(), Some(Seen::of(&entry)));
                if descends_into(&entry) {
                    dirs.push(path.clone());
                }
                if walk && !self.record_tree(&path, &mut dirs, &mut listed) {
                    self.request_build(Rebuild::LargeMoveIn(MOVED_IN_MAX));
                }
            }
            self.forget_what_is_gone(&dirs, &listed);
            self.applied_up_to(positions);
            self.drop_needless_removals();
            let recorded = self.overlay.lock().len();
            if recorded > OVERLAY_MAX {
                self.request_build(Rebuild::OverlayFull(recorded));
            }
        }
    }

    /// The journal positions just before the drain takes the queue, with the
    /// [`Shared::follow_all`] call they belong to. `on_journal` queues a batch before it records
    /// the batch's position, so every change these cover is in the queue taken next, or in an
    /// earlier one.
    fn positions_before_taking(&self) -> (u64, Vec<Option<Cursor>>) {
        let follow = self.applied.lock().0;
        (follow, self.latest.lock().clone())
    }

    /// The changes up to `positions` (from [`Self::positions_before_taking`]) are all in the
    /// overlay now, so checkpoints may save them; not if following started over since.
    fn applied_up_to(&self, (follow, positions): (u64, Vec<Option<Cursor>>)) {
        let mut applied = self.applied.lock();
        if applied.0 == follow {
            applied.1 = positions;
        }
    }

    /// Each temporary file made and deleted since the index was built leaves a removal record that
    /// changes nothing, and they pile up until the next merge (tens of thousands, over 10 MB). Once
    /// [`NEEDLESS_REMOVALS_EVERY`] more are in, drops those whose path the index doesn't have, in
    /// one pass over the index. Not while a walk or a merge is making a new index: that one may
    /// still have them.
    fn drop_needless_removals(&self) {
        let count = self.overlay.lock().removed_count();
        let looked_at = self.removals_looked_at.load(Ordering::Relaxed);
        if count < looked_at {
            // A merge or build took records away since.
            self.removals_looked_at.store(count, Ordering::Relaxed);
            return;
        }
        if count < looked_at + NEEDLESS_REMOVALS_EVERY {
            return;
        }
        let state = || {
            (
                self.building.load(Ordering::Acquire) || self.merging.load(Ordering::Acquire),
                self.rebuilds.load(Ordering::Acquire),
                self.merges.load(Ordering::Acquire),
            )
        };
        let before = state();
        if before.0 {
            return;
        }
        let Some(index) = self.index.read().clone() else {
            return;
        };
        let candidates = self.overlay.lock().removed_hiding_nothing_added();
        let mut parents: Vec<PathBuf> = candidates
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        parents.sort_unstable();
        parents.dedup();
        let indexed: HashMap<PathBuf, HashSet<String>> = index
            .children_of(&parents, &self.stopped)
            .into_iter()
            .map(|(dir, names)| {
                (
                    dir,
                    names.into_iter().map(|(n, _)| n.to_lowercase()).collect(),
                )
            })
            .collect();
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let needless: Vec<PathBuf> = candidates
            .into_iter()
            .filter(|path| {
                let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                    return false;
                };
                !indexed
                    .get(dir)
                    .is_some_and(|names| names.contains(&name.to_string_lossy().to_lowercase()))
            })
            .collect();
        let mut overlay = self.overlay.lock();
        // A new index came, or is being made, meanwhile: it was looked at for the old one.
        if state() == before {
            overlay.forget_removed(&needless);
        }
        self.removals_looked_at
            .store(overlay.removed_count(), Ordering::Relaxed);
    }

    /// Moved-in (or renamed) folder: record its contents in the overlay too (the index has the old
    /// paths), add the folders inside to `dirs` and what each folder holds to `listed`. Returns
    /// `false` if there are too many (left to a rebuild).
    fn record_tree(
        &self,
        dir: &Path,
        dirs: &mut Vec<PathBuf>,
        listed: &mut HashMap<PathBuf, HashSet<String>>,
    ) -> bool {
        let mut stack = vec![dir.to_path_buf()];
        let mut count = 0usize;
        while let Some(dir) = stack.pop() {
            let Ok(iter) = self.fs.read_dir(&dir) else {
                continue;
            };
            let names = listed.entry(dir.clone()).or_default();
            for entry in iter.filter_map(Result::ok) {
                names.insert(entry.name.to_lowercase());
                if self.stopped.load(Ordering::Relaxed) {
                    return true;
                }
                count += 1;
                if count > MOVED_IN_MAX {
                    return false;
                }
                let path = dir.join(&*entry.name);
                if descends_into(&entry) {
                    stack.push(path.clone());
                    dirs.push(path.clone());
                }
                self.overlay.lock().record(path, Some(Seen::of(&entry)));
            }
        }
        true
    }

    /// Whether `dir` may be listed again now. If not, it is handed back in as a change when it is
    /// due (however many changes come meanwhile), so what left it is still found, only later. One
    /// timer thread hands back all the folders waiting.
    fn relist_due(self: &Arc<Self>, dir: &Path, now: Instant) -> bool {
        let Some(at) = self
            .relist_after
            .lock()
            .get(dir)
            .copied()
            .filter(|&at| at > now)
        else {
            return true;
        };
        self.relist_waiting
            .lock()
            .entry(dir.to_path_buf())
            .or_insert(at);
        if !self.relist_timer.swap(true, Ordering::AcqRel) {
            let weak = Arc::downgrade(self);
            spawn("index-relist", &self.opts.thread_init, move || {
                Self::hand_back_relists(&weak);
            });
        }
        false
    }

    /// The timer of [`Shared::relist_due`]: sleeps until the next folder is due, hands back those
    /// that are, and ends when none is left.
    fn hand_back_relists(weak: &Weak<Self>) {
        loop {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let now = Instant::now();
            let (due, next) = {
                let mut waiting = shared.relist_waiting.lock();
                let due: Vec<PathBuf> = waiting
                    .iter()
                    .filter(|&(_, &at)| at <= now)
                    .map(|(dir, _)| dir.clone())
                    .collect();
                for dir in &due {
                    waiting.remove(dir);
                }
                let next = waiting.values().min().copied();
                if next.is_none() {
                    // Let go under the lock: a folder added after this starts a new timer.
                    shared.relist_timer.store(false, Ordering::Release);
                }
                drop(waiting);
                (due, next)
            };
            if !due.is_empty() {
                shared.enqueue(due.into_iter().map(|dir| (dir, false)));
            }
            let Some(next) = next else {
                return;
            };
            if shared.stopped.load(Ordering::Relaxed) {
                shared.relist_timer.store(false, Ordering::Release);
                return;
            }
            drop(shared);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    }

    /// For folders that changed: whatever the index or the overlay still has inside one of them
    /// that's no longer there is recorded as removed. A folder deleted and made again (or replaced
    /// by one moved in) is reported only as the folder itself, so this is where its old contents
    /// go. Folders that can't be listed are left as they are.
    fn forget_what_is_gone(
        self: &Arc<Self>,
        dirs: &[PathBuf],
        listed: &HashMap<PathBuf, HashSet<String>>,
    ) {
        if dirs.is_empty() {
            return;
        }
        let Some(index) = self.index.read().clone() else {
            return;
        };
        // The same folder can come in many times (once per change inside it).
        let mut seen: HashSet<&Path> = HashSet::with_capacity(dirs.len());
        let dirs: Vec<PathBuf> = dirs
            .iter()
            .map(PathBuf::as_path)
            .filter(|d| seen.insert(*d))
            .map(Path::to_path_buf)
            .collect();
        // A folder listed a moment ago waits its turn (#884), unless its contents were just
        // walked anyway: listing it on every change inside costs far more than the change.
        let now = Instant::now();
        let dirs: Vec<PathBuf> = dirs
            .into_iter()
            .filter(|dir| listed.contains_key(dir) || self.relist_due(dir, now))
            .collect();
        if dirs.is_empty() {
            return;
        }
        let indexed = index.children_of(&dirs, &self.stopped);
        let mut known: HashMap<&Path, Vec<String>> = HashMap::new();
        for (dir, children) in &indexed {
            known
                .entry(dir.as_path())
                .or_default()
                .extend(children.iter().map(|(name, _)| name.clone()));
        }
        // One lock and one pass over the overlay for all folders, not one per folder.
        let added = self.overlay.lock().added_names_in(&dirs);
        for (dir, names) in added {
            known.entry(dir).or_default().extend(names);
        }
        for (dir, names) in known {
            if names.is_empty() || self.stopped.load(Ordering::Relaxed) {
                continue;
            }
            let here: HashSet<String> = if let Some(here) = listed.get(dir) {
                here.clone()
            } else {
                let start = Instant::now();
                let Ok(iter) = self.fs.read_dir(dir) else {
                    continue;
                };
                let here = iter
                    .filter_map(Result::ok)
                    .map(|e| e.name.to_lowercase())
                    .collect();
                let wait = start.elapsed().saturating_mul(RELIST_COST_FACTOR);
                let now = Instant::now();
                let mut after = self.relist_after.lock();
                // Only folders still waiting matter: the rest go once there are many.
                if after.len() >= RELIST_KEPT {
                    after.retain(|_, at| *at > now);
                }
                after.insert(dir.to_path_buf(), now + wait.min(RELIST_WAIT_MAX));
                here
            };
            let mut overlay = self.overlay.lock();
            for name in names {
                if !here.contains(&name.to_lowercase()) {
                    overlay.record(dir.join(name), None);
                }
            }
        }
    }
}
