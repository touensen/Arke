// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Rebuilds: when the index is stale, scheduling and running walks, incremental refreshes, and
//! folding the delta in instead of walking.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;

use super::cache::walked_path;
use super::{
    FULL_WALK_EVERY, IDLE_AFTER, OVER_BUDGET_RETRY, PROGRESS_TICK, Rebuild, Shared, merge_policy,
    spawn,
};
use crate::index::{BuildRules, Index};
use crate::journal::Cursor;

/// A rebuild while it runs ([`Shared::last_build`]): it counts as taking forever, and as what it
/// took once this is dropped.
struct Building<'a> {
    last: &'a Mutex<Option<(Instant, Duration)>>,
    started: Instant,
}

impl<'a> Building<'a> {
    fn start(last: &'a Mutex<Option<(Instant, Duration)>>) -> Self {
        let started = Instant::now();
        *last.lock() = Some((started, Duration::MAX));
        Self { last, started }
    }
}

impl Drop for Building<'_> {
    fn drop(&mut self) {
        *self.last.lock() = Some((Instant::now(), self.started.elapsed()));
    }
}

impl Shared {
    /// What the current index leaves out.
    pub(super) fn rules(&self) -> Arc<BuildRules> {
        Arc::clone(&self.rules.read())
    }

    /// Age of the current index; `None` if there is none yet.
    pub(super) fn age(&self) -> Option<Duration> {
        let built = self.index.read().as_ref()?.built_at();
        Some(SystemTime::now().duration_since(built).unwrap_or_default())
    }

    pub(super) fn is_stale(&self) -> bool {
        self.age().is_none_or(|age| age >= self.opts.refresh_after)
    }

    /// Reason for a rebuild because [`Shared::is_stale`]: too old, or no usable index at all.
    pub(super) fn stale_reason(&self) -> Rebuild {
        if self.index.read().is_some() {
            Rebuild::Stale
        } else {
            *self.no_index.lock()
        }
    }

    /// Starts `reason` at `at` at the earliest (from the periodic check). Of two scheduled
    /// rebuilds the earlier one stays: one rebuild covers both.
    pub(super) fn schedule(&self, reason: Rebuild, at: Instant) {
        let mut scheduled = self.scheduled.lock();
        if scheduled.is_none_or(|(_, when)| at < when) {
            *scheduled = Some((reason, at));
        }
    }

    /// Starts the scheduled rebuild if it's due and none is running.
    pub(super) fn start_scheduled(self: &Arc<Self>) {
        if self.building.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        let due = self
            .scheduled
            .lock()
            .take_if(|(_, at)| *at <= now)
            .map(|(reason, _)| reason);
        if let Some(reason) = due {
            self.request_build(reason);
        }
    }

    /// Rebuilds in the background. While one runs, this one is scheduled to follow it instead (a
    /// journal gap during a merge, say, still gets its rebuild). Soon after one that saved nothing
    /// it waits ([`Shared::held_until`]): what asks for it would ask again and again (#1499).
    pub(super) fn request_build(self: &Arc<Self>, reason: Rebuild) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        // Folded into the index there is, without a walk: no need to wait.
        let merges = matches!(reason, Rebuild::OverlayFull(_)) && self.index.read().is_some();
        if !merges
            && !self.building.load(Ordering::Acquire)
            && let Some(until) = self.held_until(reason)
        {
            self.schedule(reason, until);
            // Waiting for its time now, not for resources.
            *self.deferred_reason.lock() = None;
            if self.deferred.swap(false, Ordering::Relaxed) {
                (self.on_change)();
            }
            return;
        }
        if self.building.swap(true, Ordering::AcqRel) {
            log::debug!("global search: already rebuilding, {reason} follows");
            self.schedule(reason, Instant::now());
            return;
        }
        if !merges {
            // From here on, not only once its thread runs: the rest of a burst that comes in
            // parts belongs to this one, and doesn't ask for another after it.
            *self.last_build.lock() = Some((Instant::now(), Duration::MAX));
        }
        let weak = Arc::downgrade(self);
        spawn("index-build", &self.opts.thread_init, move || {
            if let Some(shared) = weak.upgrade() {
                shared.build(reason);
            }
        });
    }

    /// Walks all roots, swaps in and saves the result; a root that can't be listed is left out, or
    /// keeps what the current index has of it ([`RootFailure`]). Deferred while resources are tight
    /// (the current index keeps serving).
    ///
    /// [`RootFailure`]: crate::index::RootFailure
    #[expect(clippy::too_many_lines, reason = "the build's steps, in order")]
    pub(super) fn build(self: &Arc<Self>, reason: Rebuild) {
        self.step("rebuild: starting");
        if !(self.opts.can_build)() {
            *self.deferred_reason.lock() = Some(reason);
            if !self.deferred.swap(true, Ordering::Relaxed) {
                log::info!(
                    "global search: low memory or power saving, deferring index update ({reason})"
                );
            }
            self.building.store(false, Ordering::Release);
            (self.on_change)();
            return;
        }
        self.deferred.store(false, Ordering::Relaxed);
        *self.deferred_reason.lock() = None;
        // Too many changes since the build: fold them in, no need to walk again.
        if matches!(reason, Rebuild::OverlayFull(_)) {
            if self.merge() {
                return;
            }
            // Not merged, so this is a walk after all.
            if let Some(until) = self.held_until(reason) {
                self.schedule(reason, until);
                self.building.store(false, Ordering::Release);
                (self.on_change)();
                return;
            }
        }
        // Drives of one hard disk take turns ([`super::BuildTurns`]): the others wait here. The
        // builds running share the memory budget.
        let mut building = Building::start(&self.last_build);
        let disk = self.turns.disk(&self.opts.drives);
        self.step("rebuild: waiting for the other drives of its disk");
        let turn = disk.as_ref().map(|disk| disk.lock());
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        // What it takes, without the wait.
        building.started = Instant::now();
        let running = super::Running::start(&self.turns.running);
        // Held for the whole build: a change of the exclusions meanwhile gets a build of its own.
        let next = self.next_rules.lock().take();
        if let Some(next) = next {
            *self.rules.write() = next;
        }
        let rules = self.rules();
        *self.last_rebuild.lock() = Some(reason);
        self.rebuilds.fetch_add(1, Ordering::Relaxed);
        log::info!(
            "global search: rebuilding {}: {reason}",
            crate::index::roots_label(&self.opts.roots)
        );
        self.building.store(true, Ordering::Release);
        self.progress.scanned.store(0, Ordering::Relaxed);
        // The index it replaces, if it covers the same roots, tells how big this one will be.
        let expected = self
            .index
            .read()
            .as_ref()
            .filter(|old| old.roots() == self.opts.roots.as_slice())
            .map_or((0, 0), |old| (old.len(), old.name_bytes()));
        self.progress
            .expected
            .0
            .store(expected.0, Ordering::Relaxed);
        self.progress
            .expected
            .1
            .store(expected.1, Ordering::Relaxed);
        // What it may hold at most, from free memory now and the size of the index it replaces
        // (#1242).
        let replaced = self.index.read().as_ref().map_or(0, |old| old.size_bytes());
        self.progress
            .memory_budget
            .store(crate::index::build_budget(replaced), Ordering::Relaxed);
        self.progress.over_budget.store(false, Ordering::Relaxed);
        (self.on_change)();
        // Periodic progress while building (ends when done or stopped).
        let weak = Arc::downgrade(self);
        spawn("index-progress", &self.opts.thread_init, move || {
            loop {
                std::thread::sleep(PROGRESS_TICK);
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                if !shared.building.load(Ordering::Acquire)
                    || shared.stopped.load(Ordering::Relaxed)
                {
                    return;
                }
                (shared.on_change)();
            }
        });
        let started = Instant::now();
        // The changes from now on are recorded again into the new index's delta.
        *self.replay.lock() = Some(Vec::new());
        let skipped_since = self.skipped.lock().seq;
        // Record journal positions before walking: changes during the walk are replayed from here
        // (duplicates are harmless).
        self.step("rebuild: asking the index service for journal positions");
        let cursors: Vec<Option<Cursor>> = {
            let journaled = self.journaled.lock().clone();
            self.opts
                .roots
                .iter()
                .enumerate()
                .map(|(i, root)| {
                    if !journaled.get(i).copied().unwrap_or(false) {
                        return None;
                    }
                    self.opts.journal.as_ref().and_then(|j| j.cursor(root))
                })
                .collect()
        };
        let init = Arc::clone(&self.opts.thread_init);
        // Roots with the background service: have it read the NTFS MFT directly (seconds); walk
        // otherwise.
        let journal = self.opts.journal.clone();
        let listable: Vec<PathBuf> = self
            .opts
            .roots
            .iter()
            .zip(&cursors)
            .filter(|(_, c)| c.is_some())
            .map(|(r, _)| r.clone())
            .collect();
        let lister = move |root: &Path, sink: crate::journal::ListSink| -> io::Result<()> {
            match &journal {
                Some(journal) if listable.iter().any(|r| r == root) => journal.list(root, sink),
                _ => Err(io::ErrorKind::Unsupported.into()),
            }
        };
        self.recheck_left_out();
        // Watch again first if the watcher broke or covered only part (folders may have gone,
        // or the limit grown): changes during the walk are then caught, and the index this walk
        // makes counts as current only if it was watched all along.
        let partial = self.watch_partial.load(Ordering::Acquire);
        if !self.opts.passive
            && (!self.watch_alive.load(Ordering::Acquire) || partial)
            && self.has_unjournaled()
        {
            self.watchers.lock().clear();
            self.watch_partial.store(false, Ordering::Release);
            self.watch_roots(&Arc::downgrade(self));
        }
        let watched_from = if self.watch_alive.load(Ordering::Acquire) {
            self.watch_epoch.load(Ordering::Acquire)
        } else {
            0
        };
        let current = self.index.read().clone();
        let base = self.refresh_base(current.as_ref(), reason);
        self.progress.reused.store(0, Ordering::Relaxed);
        self.progress.failed_roots.lock().clear();
        // Nothing to search yet: the walk shares what it has so far.
        self.progress
            .want_partial
            .store(current.is_none(), Ordering::Relaxed);
        let full = base.is_none();
        self.step("rebuild: listing the drive");
        let index = match &base {
            Some((old, relist)) => Index::refresh(
                self.fs.as_ref(),
                old,
                relist,
                self.opts.threads,
                &self.stopped,
                &self.progress,
                &move || init(),
                &rules,
            ),
            None => Index::build_on_drives(
                self.fs.as_ref(),
                &self.opts.roots,
                &self.opts.drives,
                self.opts.threads,
                &self.stopped,
                &self.progress,
                &move || init(),
                &rules,
                &lister,
                current.as_deref(),
            ),
        }
        .with_cursors(cursors.clone());
        // Sorts after the one it replaces, whatever the clock said: the newer file is loaded at
        // the next start even when both were built within one second.
        let index = match current.as_ref() {
            Some(old) => index.built_after(old.built_at()),
            None => index,
        };
        drop(base);
        drop(current);
        self.progress.want_partial.store(false, Ordering::Relaxed);
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        if self.progress.over_budget.swap(false, Ordering::Relaxed) {
            // Incomplete: the index it was to replace keeps serving (#1242).
            drop(index);
            *self.replay.lock() = None;
            log::warn!(
                "global search: rebuilding {} needs more memory than there is to spare, keeping \
                 the current index and trying again in {} min ({reason})",
                crate::index::roots_label(&self.opts.roots),
                OVER_BUDGET_RETRY.as_secs() / 60
            );
            self.hold_builds(reason, OVER_BUDGET_RETRY);
            self.building.store(false, Ordering::Release);
            (self.on_change)();
            return;
        }
        let failed = std::mem::take(&mut *self.progress.failed_roots.lock());
        self.note_walk(&failed);
        if !failed.is_empty() && failed.len() == self.opts.roots.len() {
            // An offline share lists as nothing: keep what we have and try again later.
            let wait = self.count_failure();
            *self.replay.lock() = None;
            log::warn!(
                "global search: nothing could be listed, keeping the current index and trying \
                 again in {} min ({reason})",
                wait.as_secs() / 60
            );
            self.hold_builds(reason, wait);
            self.building.store(false, Ordering::Release);
            (self.on_change)();
            return;
        }
        log::info!(
            "global search index built: {}, {} items, {:.1} s{}",
            crate::index::roots_label(&self.opts.roots),
            index.len(),
            started.elapsed().as_secs_f32(),
            match self.progress.reused.load(Ordering::Relaxed) {
                0 => String::new(),
                n => format!(", {n} unchanged folders not listed again"),
            }
        );
        if full {
            let now = crate::index::unix_secs(SystemTime::now());
            *self.last_full_walk.lock() = Some(now);
            if let Some(cache) = &self.opts.cache {
                let _ = std::fs::write(walked_path(cache), now.to_string());
            }
        }
        // Built with these rules: its file and the log say so from now on (nothing is saved for
        // the index there is while a build runs).
        *self.followed.lock() = Some(super::Followed::of(&rules));
        let written_before = self.index_bytes_written.load(Ordering::Relaxed);
        self.step("rebuild: saving");
        let (index, replaced) = self.save_and_map(index);
        let written = self.index_bytes_written.load(Ordering::Relaxed);
        if written > written_before {
            log::info!(
                "global search: saved the index of {} ({} MB, {} MB of index files this run)",
                crate::index::roots_label(&self.opts.roots),
                (written - written_before) >> 20,
                written >> 20
            );
        }
        self.save_left_out();
        // What the new index has of a root that is away is as old as before: the changes recorded
        // there since still count, recorded again into its delta.
        let away = self.away_roots();
        let carried = self
            .delta
            .read()
            .as_ref()
            .map_or_else(Vec::new, |d| d.changes_below(&away));
        self.fresh_epoch.store(watched_from, Ordering::Release);
        self.build_saved();
        self.rules_unsaved.store(true, Ordering::Release);
        *self.pruned.lock() = None;
        self.install(index, carried);
        // Other contents than before, unlike a merged index, which holds the same items.
        self.opts.searches.all_changed();
        if !away.is_empty() {
            // They are in no checkpoint of this index yet: write one soon.
            *self.last_checkpoint.lock() = None;
            self.checkpointed.lock().clear();
        }
        // After the new index is in: until then the old one's totals still need the marks.
        self.skipped.lock().rebuilt(skipped_since);
        // Old file: can't be deleted while queries still use it; leave it (overwritten next save,
        // cleaned at startup).
        if let Some(old) = replaced {
            let _ = std::fs::remove_file(old);
        }
        // The next build on this disk may start: this one's index is saved and in.
        drop(running);
        drop(turn);
        drop(building);
        // Ready only now: the new index is in and the file it replaced is gone, so what comes
        // next (a search, a start of the service with the same files) sees this build's result.
        self.building.store(false, Ordering::Release);
        self.step("rebuild: done, following the journal");
        (self.on_change)();
        self.follow_all(&cursors);
        // The rules changed while it was built.
        self.align_if_due();
    }

    /// The index an incremental rewalk starts from ([`IndexOptions::incremental`]): the current
    /// one with the changes recorded since folded in, so folders taken over unchanged carry
    /// them, and the folders those changes were in (listed again whatever their time says).
    /// `None` for a full walk: not incremental, asked for by the user, nothing to start from,
    /// built with other rules, cut off at the item limit (folders it never got to would look
    /// empty and unchanged), or no full walk for [`FULL_WALK_EVERY`] (a refresh never sees files
    /// changed in place in folders it takes over).
    ///
    /// [`IndexOptions::incremental`]: super::IndexOptions::incremental
    fn refresh_base(
        &self,
        current: Option<&Arc<Index>>,
        reason: Rebuild,
    ) -> Option<(Arc<Index>, Vec<PathBuf>)> {
        let now = crate::index::unix_secs(SystemTime::now());
        let walked_lately = self
            .last_full_walk
            .lock()
            .is_some_and(|at| now.saturating_sub(at) < FULL_WALK_EVERY.as_secs());
        let rules = self.rules();
        let old = current.filter(|old| {
            self.opts.incremental
                && walked_lately
                && !matches!(reason, Rebuild::Requested)
                && old.roots() == self.opts.roots.as_slice()
                && old.skipped_build_dirs() == rules.skip_build_dirs
                && old.excluded_hash() == rules.fingerprint()
                && rules.max_items.is_none_or(|max| old.len() < max)
        })?;
        // The delta as it is and the bits taken out with it, while changes go on being recorded.
        let (delta, gone) = {
            let guard = self.delta.read();
            let delta = guard
                .as_ref()
                .filter(|d| Arc::ptr_eq(d.main(), old))
                .map(Arc::clone);
            // Taken in the delta's lock: no change comes between the two.
            let gone = old.gone_bits();
            drop(guard);
            (delta, gone)
        };
        let Some(delta) = delta.filter(|d| !d.is_empty() || d.removed_len() > 0) else {
            return Some((Arc::clone(old), Vec::new()));
        };
        let relist = delta.folders_touched();
        old.merged(Some(&*delta), Some(gone.as_slice()), &rules, &self.stopped)
            .map(|merged| (Arc::new(merged.index), relist))
    }

    /// Folds the delta into a new index instead of walking again ([`Index::merged`]); on a
    /// developer disk this replaces a full rebuild every hour or so. `false` if there is nothing
    /// to merge into or it was stopped: rebuild then.
    fn merge(self: &Arc<Self>) -> bool {
        self.step("merge: taking the changes");
        let Some(index) = self.index.read().clone() else {
            return false;
        };
        let started = Instant::now();
        let private_before = (self.opts.private_bytes)();
        // Positions first, then check that every change up to them is applied (like checkpoints).
        // Not quiet: the merged index keeps the old positions and the journal replays a little
        // more after a restart.
        let cursors = self.latest.lock().clone();
        // Positions whose changes are all in the delta taken below, quiet or not: what each
        // drive's file split off goes on from ([`Self::split_files`]).
        let applied = self.applied.lock().1.clone();
        let quiet = self.pending.lock().is_empty() && !self.draining.load(Ordering::Acquire);
        // The delta as it is and the bits taken out with it; the changes from now on are kept by
        // path as well, to record again into the merged index's delta.
        let (delta, gone) = {
            let guard = self.delta.read();
            let Some(delta) = guard
                .as_ref()
                .filter(|d| Arc::ptr_eq(d.main(), &index))
                .map(Arc::clone)
            else {
                return false;
            };
            // In the delta's lock: no change comes between the delta, the bits and the replay.
            *self.replay.lock() = Some(Vec::new());
            let gone = index.gone_bits();
            drop(guard);
            (delta, gone)
        };
        self.merging.store(true, Ordering::Release);
        (self.on_change)();
        // By the rules the index follows (which a merge saves as the ones it was built with); an
        // alignment with newer ones waits for the merge to end.
        let now = self.rules();
        let rules = self
            .followed
            .lock()
            .as_ref()
            .map_or_else(|| (*now).clone(), |followed| followed.rules(&now));
        // An index of several drives saved before each had a file of its own: this merge writes
        // one file per drive instead, and the caller starts each drive's index from its file.
        if let Some(then) = self.split_instead(&index, &delta, &gone, &rules, &applied, started) {
            drop(delta);
            then();
            return true;
        }
        // Worked out, then written to the file as it goes: the new index is never put together
        // in memory ([`crate::index::MergePlan`]).
        let plan = index.merge_plan(Some(&*delta), Some(gone.as_slice()), &rules, &self.stopped);
        let recorded = delta.live_len() + index.gone_count();
        let delta_bytes = delta.heap_bytes();
        drop(gone);
        let Some(mut plan) = plan else {
            *self.replay.lock() = None;
            self.merging.store(false, Ordering::Release);
            return false;
        };
        let unplaced = plan.unplaced().len();
        if quiet && unplaced == 0 && cursors.iter().any(Option::is_some) {
            plan.set_cursors(cursors);
        }
        let items = plan.len();
        let held = plan.heap_bytes();
        let written_before = self.index_bytes_written.load(Ordering::Relaxed);
        let saved = self.save_merged(&mut plan);
        let peak = self.merge_height(private_before, held + delta_bytes);
        drop(plan);
        drop(delta);
        let Some((merged, replaced)) = saved else {
            *self.replay.lock() = None;
            self.merging.store(false, Ordering::Release);
            return false;
        };
        let written = self.index_bytes_written.load(Ordering::Relaxed);
        // The checkpoint on disk belongs to the old index: write one for this one soon.
        *self.last_checkpoint.lock() = None;
        self.checkpointed.lock().clear();
        let took = started.elapsed();
        let since = self
            .last_merge
            .lock()
            .replace((Instant::now(), took))
            .map(|(ended, _)| started.saturating_duration_since(ended));
        self.install(merged, Vec::new());
        if let Some(old) = replaced {
            let _ = std::fs::remove_file(old);
        }
        // Counted once the merged index is in.
        self.merges.fetch_add(1, Ordering::Relaxed);
        // Ready only once the merged index is in.
        self.merging.store(false, Ordering::Release);
        self.building.store(false, Ordering::Release);
        (self.on_change)();
        // One line per merge, with what tells whether the thresholds suit: how much was folded
        // in, how long since the last one, what it took in time, memory and writes.
        log::info!(
            "global search: merged {} changes into the index of {}, no rewalk ({} items, {} \
             left out, {} since the last merge, took {:.1} s, {}, wrote {} MB, {} MB of index \
             files this run)",
            recorded.saturating_sub(unplaced),
            crate::index::roots_label(&self.opts.roots),
            items,
            unplaced,
            since.map_or_else(|| "first".to_owned(), |s| format!("{} s", s.as_secs())),
            took.as_secs_f32(),
            peak,
            written.saturating_sub(written_before) >> 20,
            written >> 20
        );
        // The rules changed while it merged.
        self.align_if_due();
        true
    }

    /// The process's private memory at a merge's height, for its log line: what it holds while
    /// it writes (bits per item and what is proportional to the changes), beside the changes.
    /// Where the system doesn't tell, what those two hold (`held`, bytes).
    fn merge_height(&self, before: Option<u64>, held: usize) -> String {
        (self.opts.private_bytes)().map_or_else(
            || format!("about {} MB more", held >> 20),
            |height| {
                format!(
                    "private memory {} MB before, {} MB at its height",
                    before.unwrap_or(0) >> 20,
                    height >> 20
                )
            },
        )
    }

    /// Writes the merged index `plan` to the cache file not mapped and maps it, with the rules it
    /// follows in its file; in memory when there is no file to save to or it couldn't be
    /// written (what a merge held before it wrote as it went). `None`: stopped.
    fn save_merged(
        &self,
        plan: &mut crate::index::MergePlan<'_>,
    ) -> Option<(Index, Option<PathBuf>)> {
        if let Some(bytes) = self.rules_extension() {
            plan.set_extension(crate::index::extension_tags::RULES, bytes);
        }
        let items = plan.len();
        self.write_and_map(|w| plan.write_to(w, &self.stopped), items)
            .or_else(|| {
                plan.in_memory(&self.stopped)
                    .ok()
                    .map(|index| (index, None))
            })
    }

    /// When the index is one of several drives to split at this merge
    /// ([`super::IndexService::split_at_next_merge`]): writes each drive's file
    /// ([`Self::split_files`]) from the journal positions `applied`, ends the merge, and gives
    /// what starts the drives' own indexes (to run once the delta is let go). `None`: nothing to
    /// split, or it couldn't be written (merged as one file then, and split at the next merge).
    fn split_instead(
        &self,
        index: &Index,
        delta: &crate::index::Delta,
        gone: &[u64],
        rules: &BuildRules,
        applied: &[Option<Cursor>],
        started: Instant,
    ) -> Option<Box<dyn FnOnce() + Send>> {
        let split = self.split.lock().take()?;
        if !self.split_files(index, delta, gone, rules, Some(applied), &split) {
            *self.split.lock() = Some(split);
            return None;
        }
        *self.replay.lock() = None;
        self.merges.fetch_add(1, Ordering::Relaxed);
        self.merging.store(false, Ordering::Release);
        self.building.store(false, Ordering::Release);
        log::info!(
            "global search: split the index of {} into a file per drive, took {:.1} s",
            crate::index::roots_label(&self.opts.roots),
            started.elapsed().as_secs_f32()
        );
        Some(split.then)
    }

    /// Writes each root's own saved file ([`Split::file_of`]) from `index` with `delta`'s changes
    /// folded in ([`Index::merge_plan_of_root`]), as a merge writes one; with the journal
    /// positions of `cursors` (every change up to them applied) when given. Whether all were
    /// written: a file written before one that failed is left for the next start to pass over
    /// (older than the index of several drives, which it then still loads).
    ///
    /// [`Split::file_of`]: super::Split::file_of
    fn split_files(
        &self,
        index: &Index,
        delta: &crate::index::Delta,
        gone: &[u64],
        rules: &BuildRules,
        cursors: Option<&[Option<Cursor>]>,
        split: &super::Split,
    ) -> bool {
        let rules_extension = self.rules_extension();
        for (r, root) in index.roots().iter().enumerate() {
            let Some(mut plan) =
                index.merge_plan_of_root(Some(delta), Some(gone), rules, &self.stopped, r)
            else {
                return false;
            };
            if let Some(cursor) = cursors.and_then(|c| c.get(r).copied())
                && cursor.is_some()
                && plan.unplaced().is_empty()
            {
                plan.set_cursors(vec![cursor]);
            }
            if let Some(bytes) = &rules_extension {
                plan.set_extension(crate::index::extension_tags::RULES, bytes.clone());
            }
            let file = (split.file_of)(root.as_path());
            if let Err(err) = super::cache::save_with(&file, |w| plan.write_to(w, &self.stopped)) {
                log::warn!("failed to save index file {}: {err}", file.display());
                return false;
            }
            let bytes = std::fs::metadata(&file).map_or(0, |m| m.len());
            self.index_bytes_written.fetch_add(bytes, Ordering::Relaxed);
        }
        true
    }

    /// Records at once past which a rebuild is cheaper ([`merge_policy::burst_limit`]). No number
    /// is while a rebuild runs, or until the last one's share of time has come
    /// ([`merge_policy::share_ok`]): they are recorded one by one then.
    pub(super) fn burst_limit(&self) -> usize {
        let last = *self.last_build.lock();
        if last.is_some_and(|(ended, took)| !merge_policy::share_ok(ended.elapsed(), took)) {
            return usize::MAX;
        }
        let bytes = self.index.read().as_ref().map_or(0, |i| i.size_bytes());
        merge_policy::burst_limit(bytes)
    }

    /// Folds the recorded changes into the index if [`merge_policy::merge_call`] says it is time:
    /// asked after each batch of changes and by the periodic check (a merge that waited for a
    /// quiet moment).
    pub(super) fn merge_if_due(self: &Arc<Self>) {
        if self.building.load(Ordering::Acquire) || self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let Some(index_bytes) = self.index.read().as_ref().map(|i| i.size_bytes()) else {
            return;
        };
        // What the delta holds and what was taken out of the saved index (removed, changed, or
        // left out by the rules since).
        let records = self
            .delta
            .read()
            .as_ref()
            .map_or(0, |d| d.live_len() + d.main().gone_count());
        let last = *self.last_merge.lock();
        let searched_lately = self
            .last_query
            .lock()
            .is_some_and(|at| at.elapsed() < IDLE_AFTER);
        let input = merge_policy::MergeInput {
            index_bytes,
            records,
            since_last: last.map(|(ended, _)| ended.elapsed()),
            last_took: last.map_or(Duration::ZERO, |(_, took)| took),
            idle: !searched_lately && (self.opts.can_build)(),
        };
        if merge_policy::merge_call(&input) == merge_policy::MergeCall::Now {
            self.request_build(Rebuild::OverlayFull(records));
        }
    }
}
