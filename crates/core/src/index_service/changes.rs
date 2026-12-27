// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Recording changes: the folder watches, and stat'ing changed paths (from a watch or the
//! journal) into the delta.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use super::open::{Told, What, is_folder, mark};
use super::{
    CHANGES_PER_LOCK, NEEDLESS_REMOVALS_EVERY, RELIST_COST_FACTOR, RELIST_KEPT, RELIST_WAIT_MAX,
    RESCAN_MIN_GAP, Rebuild, SETTLE, Shared, spawn,
};
use crate::entry::EntryKind;
use crate::fs::WatchEvent;
use crate::index::{PrunedFolders, Recorded, RootFailure, Seen, descends_into, is_indexable};
use crate::journal::Cursor;

/// What a stat saw at a path, `None` for nothing there: a change to record.
type Change = (PathBuf, Option<Seen>);

/// How long opening a drive's watch may take before the start goes on without it
/// ([`Shared::watch_root`]).
#[cfg(not(test))]
const WATCH_OPEN_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const WATCH_OPEN_WAIT: Duration = Duration::from_millis(500);

/// A change waiting to be stat'ed ([`Shared::enqueue`]).
#[derive(Debug)]
pub(super) enum Queued {
    /// A path that may have changed (`true`: a folder moved in, list what it holds too).
    Path(PathBuf, bool),
    /// A folder renamed or moved from the first path to the second, as the journal paired them.
    Renamed(PathBuf, PathBuf),
}

/// A rename to record: from, to (both as they were then), and where the folder is now (`to`
/// after the renames that came after it), where it is stat'ed.
type Rename = (PathBuf, PathBuf, PathBuf);

/// Splits a queue taken whole into the paths to stat and the renames, in the order they came.
/// The stat comes after every rename is recorded, so a path changed before a folder above it
/// was moved, and a folder's place after a rename, are made where they are now.
fn split_renames(queued: Vec<Queued>) -> (Vec<(PathBuf, bool)>, Vec<Rename>) {
    let mut paths = Vec::with_capacity(queued.len());
    if !queued.iter().any(|q| matches!(q, Queued::Renamed(..))) {
        paths.extend(queued.into_iter().filter_map(|q| match q {
            Queued::Path(path, moved_in) => Some((path, moved_in)),
            Queued::Renamed(..) => None,
        }));
        return (paths, Vec::new());
    }
    // From the last back: the renames after each change are known when it comes.
    let mut renames: Vec<Rename> = Vec::new();
    let now = |path: PathBuf, later: &[Rename]| {
        // Those after it in the order they came (`later` is newest first).
        later
            .iter()
            .rev()
            .fold(path, |path, (from, to, _)| match below(&path, from) {
                Some(rest) if rest.as_os_str().is_empty() => to.clone(),
                Some(rest) => to.join(rest),
                None => path,
            })
    };
    for change in queued.into_iter().rev() {
        match change {
            Queued::Path(path, moved_in) => paths.push((now(path, &renames), moved_in)),
            Queued::Renamed(from, to) => {
                let at = now(to.clone(), &renames);
                renames.push((from, to, at));
            }
        }
    }
    renames.reverse();
    (paths, renames)
}

/// What is left of `path` below `base` (any ASCII letter case), if it is at or below it.
fn below(path: &Path, base: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    for part in base.components() {
        let other = parts.next()?;
        if !part.as_os_str().eq_ignore_ascii_case(other.as_os_str()) {
            return None;
        }
    }
    Some(parts.collect())
}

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
            let watched = self.watch_root(weak, root);
            match watched {
                Ok(w) => self.watchers.lock().push(w),
                // Not asked again (the same drive would keep it waiting): watched once it
                // answers, current again at the next walk.
                Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                    all = false;
                    log::warn!(
                        "global search: not watching {} yet, {err}; going on without it",
                        root.display()
                    );
                }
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

    /// Watches `root` ([`Fs::watch_tree`]), giving up after [`WATCH_OPEN_WAIT`]: opening the
    /// watch waits on the drive, and one that doesn't answer (a network, cloud or virtual drive)
    /// kept the start waiting with the index held, shown as updating for good. A watch that opens
    /// after that is kept, from then on.
    ///
    /// [`Fs::watch_tree`]: crate::fs::Fs::watch_tree
    fn watch_root(&self, weak: &Weak<Self>, root: &Path) -> io::Result<Box<dyn Send>> {
        let (tx, rx) = flume::bounded::<io::Result<Box<dyn Send>>>(1);
        let fs = Arc::clone(&self.fs);
        let path = root.to_path_buf();
        let events = Weak::clone(weak);
        let late = Weak::clone(weak);
        std::thread::Builder::new()
            .name("index-watch-open".into())
            .spawn(move || {
                let watched = fs.watch_tree(
                    &path,
                    Box::new(move |event| {
                        if let Some(shared) = events.upgrade() {
                            shared.on_event(event);
                        }
                    }),
                );
                // Opened after it was given up on: kept.
                if let Err(flume::SendError(Ok(watcher))) = tx.send(watched)
                    && let Some(shared) = late.upgrade()
                    && !shared.stopped.load(Ordering::Relaxed)
                {
                    log::info!(
                        "global search: watching {} now, it answered late",
                        path.display()
                    );
                    shared.watchers.lock().push(watcher);
                }
            })?;
        log::debug!("global search: opening the watch of {}", root.display());
        rx.recv_timeout(WATCH_OPEN_WAIT).unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "the drive didn't answer in {} s",
                    WATCH_OPEN_WAIT.as_secs_f32()
                ),
            ))
        })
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

    /// The folder the rules leave out that `path` is inside (the outermost; the last segment
    /// itself is still recorded, so a path that is one isn't inside it): a build folder, an
    /// exclusion, a default exclusion. Each folder on the way goes through the build's own
    /// [`BuildRules::skips_folder`], so `target` only counts next to a `Cargo.toml`, `bin` and
    /// `obj` next to a `.csproj` and the like (#2007); what a project folder holds is listed once
    /// and cached. Folders the index doesn't go into for what they are (hidden system folders,
    /// links, cloud placeholders) are left out later, by [`Self::drop_left_out`], which needs the
    /// index.
    ///
    /// [`BuildRules::skips_folder`]: crate::index::BuildRules::skips_folder
    fn skipped_folder_of(&self, path: &Path) -> Option<PathBuf> {
        let rules = self.rules();
        let parts: Vec<_> = path.components().collect();
        let mut prefix = PathBuf::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            let name = part.as_os_str().to_string_lossy().to_lowercase();
            prefix.push(part);
            let skipped = rules.skips_folder(
                &name,
                || prefix.clone(),
                |marks| {
                    prefix
                        .parent()
                        .is_some_and(|dir| self.has_project_file(dir, &name, marks))
                },
            );
            if skipped {
                return Some(prefix);
            }
        }
        None
    }

    /// Whether folder `dir` holds a project file `marks` accepts, which makes its subfolder `name`
    /// build output. Cached per subfolder: a build changes the same ones thousands of times.
    fn has_project_file(&self, dir: &Path, name: &str, marks: fn(&str) -> bool) -> bool {
        let key = dir.join(name);
        if let Some(&known) = self.project_dirs.lock().get(&key) {
            return known;
        }
        let found = self.fs.read_dir(dir).is_ok_and(|iter| {
            iter.filter_map(Result::ok)
                .any(|entry| entry.kind != EntryKind::Dir && marks(&entry.sort_key))
        });
        self.project_dirs.lock().insert(key, found);
        found
    }

    /// The folders the current index doesn't go into (#2009): the same folders a build leaves
    /// out, so a change inside one is dropped before it is stat'ed, counted or recorded, instead
    /// of staying a record no merge can place. Made once per index, on the thread that stats
    /// changes (a pass over its nodes); a folder changed since the build counts as its copy in
    /// the delta says (it stays one the index doesn't go into).
    fn pruned_folders(&self) -> Option<Arc<PrunedFolders>> {
        let delta = self.delta.read().clone()?;
        let index = delta.main();
        let mut pruned = self.pruned.lock();
        if let Some((of, set)) = &*pruned
            && Weak::ptr_eq(of, &Arc::downgrade(index))
        {
            return Some(Arc::clone(set));
        }
        let set = Arc::new(index.pruned_folders_with(Some(&*delta)));
        *pruned = Some((Arc::downgrade(index), Arc::clone(&set)));
        drop(pruned);
        Some(set)
    }

    /// Takes possibly changed paths and stats them in the background. A change inside a folder
    /// the index skips only marks that folder changed ([`SkippedChanges`]).
    ///
    /// [`SkippedChanges`]: super::SkippedChanges
    pub(super) fn enqueue(self: &Arc<Self>, paths: impl Iterator<Item = (PathBuf, bool)>) {
        self.enqueue_all(paths.map(|(path, moved_in)| Queued::Path(path, moved_in)));
    }

    /// [`Self::enqueue`] for a batch from the journal: a folder renamed or moved with its old
    /// path ([`Change::renamed_from`]) waits as one, to be moved by its id instead of listed.
    ///
    /// [`Change::renamed_from`]: crate::journal::Change::renamed_from
    pub(super) fn enqueue_journal(self: &Arc<Self>, changes: Vec<crate::journal::Change>) {
        self.enqueue_all(changes.into_iter().map(|change| match change.renamed_from {
            Some(from) => Queued::Renamed(from, change.path),
            None => Queued::Path(change.path, change.moved_in),
        }));
    }

    /// Queues `changes` (see [`Self::enqueue`]). A rename into a folder the rules leave out is
    /// only its old place going; one out of such a folder is the folder moved in, to list.
    fn enqueue_all(self: &Arc<Self>, changes: impl Iterator<Item = Queued>) {
        let roots = &self.opts.roots;
        let mut skipped: Vec<PathBuf> = Vec::new();
        let limit = self.burst_limit();
        // Whether a path is recorded; the folder left out it is in noted otherwise.
        let mut kept = |p: &Path| {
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
        };
        let (too_many, queued) = {
            let mut pending = self.pending.lock();
            let before = pending.len();
            for change in changes {
                let change = match change {
                    Queued::Path(path, moved_in) => {
                        kept(&path).then_some(Queued::Path(path, moved_in))
                    }
                    Queued::Renamed(from, to) => match (kept(&from), kept(&to)) {
                        (true, true) => Some(Queued::Renamed(from, to)),
                        (false, true) => Some(Queued::Path(to, true)),
                        (true, false) => Some(Queued::Path(from, false)),
                        (false, false) => None,
                    },
                };
                pending.extend(change);
            }
            // Too many at once (e.g. replaying a long absence): a rebuild is faster. As many as
            // would make a merge due twice over, so a larger index takes more; no number is while
            // a rebuild runs or soon after it, so what it leaves to catch up on is recorded.
            let too_many = (pending.len() > limit).then_some(pending.len());
            if too_many.is_some() {
                pending.clear();
            }
            (too_many, pending.len() > before)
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
        // Nothing new to stat (all of it in skipped folders): no thread to start (#2006).
        if queued && !self.draining.swap(true, Ordering::AcqRel) {
            let weak = Arc::downgrade(self);
            spawn("index-update", &self.opts.thread_init, move || {
                if let Some(shared) = weak.upgrade() {
                    shared.drain();
                }
            });
        }
    }

    /// Stats accumulated paths one by one, then records what was seen into the delta.
    fn drain(self: &Arc<Self>) {
        loop {
            std::thread::sleep(SETTLE);
            let positions = self.positions_before_taking();
            let queued = std::mem::take(&mut *self.pending.lock());
            if queued.is_empty() {
                self.applied_up_to(positions);
                self.draining.store(false, Ordering::Release);
                // New paths arrived just before letting go: run another round.
                if self.pending.lock().is_empty() || self.draining.swap(true, Ordering::AcqRel) {
                    return;
                }
                continue;
            }
            // Folders renamed or moved: moved by their id before anything else is recorded (what
            // changed inside them is stat'ed where they are now); those that can't be go on as
            // their two paths.
            let (mut paths, renames) = split_renames(queued);
            let renames = self.renames_left_out(renames, &mut paths);
            // What this batch did, for the searches on screen; empty when there are none.
            let mut told: Vec<Told> = Vec::new();
            paths.extend(self.record_renames(renames, &mut told));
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
            self.drop_left_out(&mut paths);
            // Folders that changed: the old contents of a folder replaced at the same path aren't
            // reported (their records name a parent that's gone), so these are compared with the
            // index once the batch is in.
            let mut dirs: Vec<PathBuf> = Vec::new();
            // For the index status: changes per folder, once per batch under one lock. Only
            // what got here counts, so folders the index skips (exclusions) never do.
            self.count_changes(&paths);
            // What the folders walked just now hold (lowercase names), so they aren't listed again.
            let mut listed: HashMap<PathBuf, HashSet<String>> = HashMap::new();
            // What the stats saw, in order, recorded together once the batch is stat'ed (the
            // delta's lock isn't held while the disk is asked).
            let mut changes: Vec<Change> = Vec::with_capacity(paths.len());
            for (path, moved_in) in paths {
                if self.stopped.load(Ordering::Relaxed) {
                    return;
                }
                let entry = match self.fs.stat(&path) {
                    Ok(entry) => entry,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        changes.push((path, None));
                        continue;
                    }
                    // Access denied etc.: unknown, don't record.
                    Err(_) => continue,
                };
                // Found under another spelling: the item is recorded under the name it has
                // (#310). Another letter case is the same item, renamed in place; another name
                // (a short 8.3 one) leaves nothing under this one.
                let path = match self.fs.listed_name(&path) {
                    Some(listed) => {
                        let other = path.file_name().is_none_or(|old| {
                            old.to_string_lossy().to_lowercase() != listed.to_lowercase()
                        });
                        if other {
                            changes.push((path.clone(), None));
                        }
                        path.with_file_name(listed)
                    }
                    None => path,
                };
                let walk = moved_in && descends_into(&entry);
                changes.push((path.clone(), Some(Seen::of(&entry))));
                if descends_into(&entry) {
                    dirs.push(path.clone());
                }
                if walk
                    && let Err(limit) =
                        self.record_tree(&path, &mut dirs, &mut listed, &mut changes)
                {
                    self.request_build(Rebuild::LargeMoveIn(limit));
                }
            }
            self.record_changes(&changes, &mut told);
            drop(changes);
            self.forget_what_is_gone(&dirs, &listed, &mut told);
            // All of it is in the delta now, so a search asked again finds it.
            self.opts.searches.tell(&told);
            drop(told);
            self.applied_up_to(positions);
            self.drop_needless_removals();
            self.merge_if_due();
        }
    }

    /// Drops from a batch (sorted) the paths inside folders the current index doesn't go into
    /// ([`Self::pruned_folders`]); those folders are only marked changed, like build folders, so
    /// their sizes are counted again.
    fn drop_left_out(&self, paths: &mut Vec<(PathBuf, bool)>) {
        let Some(pruned) = self.pruned_folders().filter(|p| !p.is_empty()) else {
            return;
        };
        let mut skipped: Vec<PathBuf> = Vec::new();
        paths.retain(|(path, _)| {
            let Some(folder) = pruned.folder_of(path) else {
                return true;
            };
            if skipped.last() != Some(&folder) {
                skipped.push(folder);
            }
            false
        });
        if !skipped.is_empty() {
            let mut changes = self.skipped.lock();
            for folder in &skipped {
                changes.mark(folder);
            }
        }
    }

    /// [`Self::drop_left_out`] for renames: one into a folder the current index doesn't go into
    /// is only its old place going, one out of such a folder the folder moved in (to list); both
    /// go into `paths` then.
    fn renames_left_out(
        &self,
        renames: Vec<Rename>,
        paths: &mut Vec<(PathBuf, bool)>,
    ) -> Vec<Rename> {
        if renames.is_empty() {
            return renames;
        }
        let Some(pruned) = self.pruned_folders().filter(|p| !p.is_empty()) else {
            return renames;
        };
        let mut kept = Vec::with_capacity(renames.len());
        for (from, to, now) in renames {
            match (
                pruned.folder_of(&from).is_none(),
                pruned.folder_of(&now).is_none(),
            ) {
                (true, true) => kept.push((from, to, now)),
                (false, true) => paths.push((now, true)),
                (true, false) => paths.push((from, false)),
                (false, false) => {}
            }
        }
        kept
    }

    /// Records the folders renamed or moved ([`Delta::record_move`]), in the order they came,
    /// under one hold of the delta's lock, each stat'ed where it is now beforehand: by its id,
    /// with everything below it, nothing listed. The ones that can't be (not in the index where
    /// they were, gone since, a folder the rules leave out by its own name, while a merge or a
    /// rebuild makes the next index) come back as their two paths: the old one to take out, the
    /// new one to list. What was moved goes into `told`.
    ///
    /// [`Delta::record_move`]: crate::index::Delta::record_move
    fn record_renames(&self, renames: Vec<Rename>, told: &mut Vec<Told>) -> Vec<(PathBuf, bool)> {
        let mut by_path = Vec::new();
        if renames.is_empty() {
            return by_path;
        }
        let rules = self.rules();
        // A folder the rules leave out by its own name keeps nothing of what it holds: recorded
        // by path, as one made there.
        let left_out = |path: &Path| {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                return false;
            };
            let name = name.to_string_lossy().to_lowercase();
            rules.skips_folder(
                &name,
                || path.to_path_buf(),
                |marks| self.has_project_file(dir, &name, marks),
            )
        };
        let seen: Vec<Option<Seen>> = renames
            .iter()
            .map(|(_, _, now)| {
                let entry = self.fs.stat(now).ok()?;
                (descends_into(&entry) && !left_out(now)).then(|| Seen::of(&entry))
            })
            .collect();
        // In this order everywhere: the delta's lock, the changes kept by path, the log's.
        let mut current = self.delta_mut();
        let replay = self.replay.lock();
        // Kept by path while the next index is made (its ids are others), and before any.
        let mut delta = current
            .as_mut()
            .filter(|_| replay.is_none())
            .map(Arc::make_mut);
        let mut unsaved = self.unsaved.lock();
        let mut moved: Vec<u32> = Vec::new();
        let telling = self.opts.searches.any();
        for ((from, to, now), seen) in renames.into_iter().zip(seen) {
            let recorded = match (delta.as_deref_mut(), seen.as_ref()) {
                (Some(delta), Some(seen)) => delta.record_move(&from, &to, seen),
                _ => Recorded::Nothing,
            };
            if let Recorded::Moved { id, .. } = recorded {
                moved.push(id);
                unsaved.note(&recorded, seen.as_ref());
                if let Some(seen) = seen.filter(|_| telling) {
                    told.push(Told {
                        path: from,
                        what: What::Moved(now, seen),
                    });
                }
                continue;
            }
            by_path.push((from, false));
            by_path.push((now, seen.is_some()));
        }
        drop(unsaved);
        drop(replay);
        drop(current);
        self.forget_pruned_if_moved(&moved);
        by_path
    }

    /// The folders the index doesn't go into ([`Self::pruned_folders`]) are kept by path: one
    /// inside a folder just moved is somewhere else now, and the old path would drop changes
    /// made there by whatever comes to stand there. Made again then, at the next batch (a pass
    /// over the index); not for a move that holds none, which is nearly every one.
    fn forget_pruned_if_moved(&self, moved: &[u32]) {
        if moved.is_empty() {
            return;
        }
        let Some(delta) = self.delta.read().clone() else {
            return;
        };
        let mut pruned = self.pruned.lock();
        let stale = pruned
            .as_ref()
            .is_some_and(|(_, set)| moved.iter().any(|&id| set.any_within(id, &delta)));
        if stale {
            *pruned = None;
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

    /// Records what the stats saw into the delta, in order, a part at a time under its lock
    /// ([`CHANGES_PER_LOCK`]: a search waits for one part at most), noting each change for the
    /// log and, while a merge or a rebuild makes the next index, keeping it by path for that
    /// one ([`Shared::replay`]). A change whose folder is in neither the index nor the delta
    /// (its own change never came, or was lost) gets the folders missing on the way stat'ed,
    /// outside the lock, and recorded before it. What changed goes into `told`.
    fn record_changes(&self, changes: &[Change], told: &mut Vec<Told>) {
        let mut waiting: Vec<Change> = Vec::new();
        for part in changes.chunks(CHANGES_PER_LOCK) {
            waiting.extend(self.record_part(part, false, told));
        }
        if waiting.is_empty() {
            return;
        }
        // The folders on their way, from the top: those the delta has are passed over.
        let mut folders: Vec<&Path> = waiting
            .iter()
            .flat_map(|(path, _)| path.ancestors().skip(1))
            .collect();
        folders.sort_unstable();
        folders.dedup();
        let mut filled: Vec<Change> = folders
            .into_iter()
            .filter(|dir| is_indexable(&self.opts.roots, dir))
            .filter_map(|dir| {
                let entry = self.fs.stat(dir).ok()?;
                descends_into(&entry).then(|| (dir.to_path_buf(), Some(Seen::of(&entry))))
            })
            .collect();
        filled.sort_by(|a, b| a.0.cmp(&b.0));
        let lost = self.record_part(&filled, true, told).len()
            + self.record_part(&waiting, false, told).len();
        if lost > 0 {
            log::debug!("global search: {lost} changes whose folder is gone, not recorded");
        }
    }

    /// Records `part` into the delta under one hold of its lock (see [`Self::record_changes`]);
    /// returns the changes whose folder it doesn't have. `fill`: these are folders on the way
    /// to such changes, recorded only where missing. While a search is on screen, what each did
    /// goes into `told`.
    fn record_part(&self, part: &[Change], fill: bool, told: &mut Vec<Told>) -> Vec<Change> {
        let mut no_folder = Vec::new();
        // In this order everywhere: the delta's lock, the changes kept by path, the log's.
        let mut current = self.delta_mut();
        let mut replay = self.replay.lock();
        let Some(delta) = current.as_mut().map(Arc::make_mut) else {
            // No index yet (a first build): only kept for the one it makes.
            if let Some(replay) = replay.as_mut() {
                replay.extend_from_slice(part);
            }
            return no_folder;
        };
        let mut unsaved = self.unsaved.lock();
        // Looked at in the delta's lock ([`OpenSearches::any`]).
        //
        // [`OpenSearches::any`]: super::OpenSearches::any
        let telling = self.opts.searches.any();
        for (path, seen) in part {
            if fill && delta.find(path).is_some() {
                continue;
            }
            let before = mark(delta);
            let recorded = delta.record(path, seen.as_ref());
            if recorded == Recorded::NoFolder {
                no_folder.push((path.clone(), *seen));
                continue;
            }
            if telling && let Some(what) = What::of(&recorded, seen.as_ref(), delta, before) {
                told.push(Told {
                    path: path.clone(),
                    what,
                });
            }
            unsaved.note(&recorded, seen.as_ref());
            if let Some(replay) = replay.as_mut() {
                replay.push((path.clone(), *seen));
            }
        }
        drop(unsaved);
        drop(replay);
        drop(current);
        no_folder
    }

    /// The changes up to `positions` (from [`Self::positions_before_taking`]) are all in the
    /// delta now, so checkpoints may save them; not if following started over since.
    fn applied_up_to(&self, (follow, positions): (u64, Vec<Option<Cursor>>)) {
        let mut applied = self.applied.lock();
        if applied.0 == follow {
            applied.1 = positions;
        }
    }

    /// Each temporary file made and deleted since the index was built leaves an item taken out
    /// again in the delta, and they pile up until the next merge. Once [`NEEDLESS_REMOVALS_EVERY`]
    /// more are in (or a quarter of what the delta holds, so a large delta isn't made again
    /// every few seconds), the delta is made again without them ([`Delta::compacted`], one pass
    /// over it): its ids change, so its log is written anew. Not while a walk or a merge makes a
    /// new index: that one gets a delta of its own.
    ///
    /// [`Delta::compacted`]: crate::index::Delta::compacted
    fn drop_needless_removals(&self) {
        let (dead, live) = self
            .delta
            .read()
            .as_ref()
            .map_or((0, 0), |d| (d.dead_len(), d.live_len()));
        let looked_at = self.removals_looked_at.load(Ordering::Relaxed);
        if dead < looked_at {
            // A merge or build made the delta anew since.
            self.removals_looked_at.store(dead, Ordering::Relaxed);
            return;
        }
        if dead < looked_at + NEEDLESS_REMOVALS_EVERY.max(live / 4) {
            return;
        }
        if self.building.load(Ordering::Acquire) || self.merging.load(Ordering::Acquire) {
            return;
        }
        let mut current = self.delta_mut();
        let Some(delta) = current.as_mut() else {
            return;
        };
        let compact = delta.compacted();
        // In the delta's lock: no change is noted for the old ids after this.
        self.unsaved.lock().start_over();
        *delta = Arc::new(compact);
        drop(current);
        self.removals_looked_at.store(0, Ordering::Relaxed);
        log::debug!("global search: {dead} items taken out again dropped from the changes");
    }

    /// Moved-in (or renamed) folder: its contents go into `changes` too (the index has the old
    /// paths), the folders inside into `dirs` and what each folder holds into `listed`. `Err`
    /// with [`Self::burst_limit`] if there are more than that (left to a rebuild).
    fn record_tree(
        &self,
        dir: &Path,
        dirs: &mut Vec<PathBuf>,
        listed: &mut HashMap<PathBuf, HashSet<String>>,
        changes: &mut Vec<Change>,
    ) -> Result<(), usize> {
        let mut stack = vec![dir.to_path_buf()];
        let mut count = 0usize;
        let limit = self.burst_limit();
        let rules = self.rules();
        while let Some(dir) = stack.pop() {
            let Ok(iter) = self.fs.read_dir(&dir) else {
                continue;
            };
            // The whole listing first: a build folder is known by the names beside it.
            let entries: Vec<_> = iter.filter_map(Result::ok).collect();
            let names = listed.entry(dir.clone()).or_default();
            for entry in &entries {
                names.insert(entry.name.to_lowercase());
                if self.stopped.load(Ordering::Relaxed) {
                    return Ok(());
                }
                count += 1;
                if count > limit {
                    return Err(limit);
                }
                let path = dir.join(&*entry.name);
                // Gone into as a build would ([`BuildRules::skips_folder`]).
                if descends_into(entry)
                    && !rules.skips_folder(
                        &entry.sort_key,
                        || path.clone(),
                        |marks| {
                            entries
                                .iter()
                                .any(|e| e.kind != EntryKind::Dir && marks(&e.sort_key))
                        },
                    )
                {
                    stack.push(path.clone());
                    dirs.push(path.clone());
                }
                changes.push((path, Some(Seen::of(entry))));
            }
        }
        Ok(())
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

    /// For folders that changed: whatever the index or the delta still has inside one of them
    /// that's no longer there is taken out. A folder deleted and made again (or replaced by one
    /// moved in) is reported only as the folder itself, so this is where its old contents go.
    /// Folders that can't be listed are left as they are. What is taken out goes into `told`.
    fn forget_what_is_gone(
        self: &Arc<Self>,
        dirs: &[PathBuf],
        listed: &HashMap<PathBuf, HashSet<String>>,
        told: &mut Vec<Told>,
    ) {
        if dirs.is_empty() {
            return;
        }
        let Some(delta) = self.delta.read().clone() else {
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
        // What the index and the delta have in each, as they are now: through the children
        // table and the delta's own (#2006), not a pass over the index.
        let epoch = delta.version().0;
        let known: Vec<(&Path, Vec<(String, u32)>)> = dirs
            .iter()
            .filter_map(|dir| delta.names_in(dir).map(|names| (dir.as_path(), names)))
            .collect();
        drop(delta);
        let mut gone: Vec<u32> = Vec::new();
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
            gone.extend(
                names
                    .into_iter()
                    .filter(|(name, _)| !here.contains(&name.to_lowercase()))
                    .map(|(_, id)| id),
            );
        }
        if gone.is_empty() {
            return;
        }
        // Taken out with what was below them, noted for the log and kept by path for an index
        // being made; not if the delta was made again meanwhile (its ids are others).
        let mut current = self.delta_mut();
        let Some(delta) = current
            .as_mut()
            .filter(|d| d.version().0 == epoch)
            .map(Arc::make_mut)
        else {
            return;
        };
        let mut replay = self.replay.lock();
        let mut unsaved = self.unsaved.lock();
        let telling = self.opts.searches.any();
        for id in gone {
            // Taken out meanwhile (with a folder above it).
            if !delta.is_there(id) {
                continue;
            }
            if telling {
                told.push(Told {
                    path: delta.path_of(id),
                    what: What::Gone {
                        folder: is_folder(delta, id),
                    },
                });
            }
            if let Some(replay) = replay.as_mut() {
                replay.push((delta.path_of(id), None));
            }
            delta.remove(id);
            unsaved.removed(id);
        }
        drop(unsaved);
        drop(replay);
        drop(current);
    }
}
