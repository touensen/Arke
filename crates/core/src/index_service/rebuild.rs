//! Rebuilds: when the index is stale, scheduling and running walks, incremental refreshes, and
//! folding the overlay in instead of walking.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use super::cache::walked_path;
use super::{FULL_WALK_EVERY, OVER_BUDGET_RETRY, PROGRESS_TICK, Rebuild, Shared, spawn};
use crate::index::{BuildRules, Index};
use crate::journal::Cursor;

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
        let seq = self.overlay.lock().seq();
        let skipped_since = self.skipped.lock().seq;
        // Record journal positions before walking: changes during the walk are replayed from here
        // (duplicates are harmless).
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
        drop(base);
        drop(current);
        self.progress.want_partial.store(false, Ordering::Relaxed);
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        if self.progress.over_budget.swap(false, Ordering::Relaxed) {
            // Incomplete: the index it was to replace keeps serving (#1242).
            drop(index);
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
        let (index, replaced) = self.save_and_map(index);
        self.save_left_out();
        // What the new index has of a root that is away is as old as before: the changes recorded
        // there since still count.
        let away = self.away_roots();
        self.overlay.lock().prune_before_outside(seq, &away);
        self.fresh_epoch.store(watched_from, Ordering::Release);
        self.build_saved();
        self.building.store(false, Ordering::Release);
        self.set_index(index);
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
        self.follow_all(&cursors);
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
        let overlay = self.overlay.lock().clone();
        if overlay.is_empty() {
            return Some((Arc::clone(old), Vec::new()));
        }
        let relist = overlay.folders_touched();
        old.merged(&overlay, &rules, &self.stopped)
            .map(|merged| (Arc::new(merged.index), relist))
    }

    /// Folds the overlay into a new index instead of walking again ([`Index::merged`]); on a
    /// developer disk this replaces a full rebuild every hour or so. `false` if there is nothing
    /// to merge into or it was stopped: rebuild then.
    fn merge(self: &Arc<Self>) -> bool {
        let Some(index) = self.index.read().clone() else {
            return false;
        };
        let started = Instant::now();
        // Positions first, then check that every change up to them is applied (like checkpoints).
        // Not quiet: the merged index keeps the old positions and the journal replays a little
        // more after a restart.
        let cursors = self.latest.lock().clone();
        let quiet = self.pending.lock().is_empty() && !self.draining.load(Ordering::Acquire);
        let (overlay, seq) = {
            let overlay = self.overlay.lock();
            (overlay.clone(), overlay.seq())
        };
        self.merging.store(true, Ordering::Release);
        (self.on_change)();
        let merged = index.merged(&overlay, &self.rules(), &self.stopped);
        let recorded = overlay.len();
        drop(overlay);
        let Some(crate::index::Merged {
            index: mut merged,
            unplaced,
        }) = merged
        else {
            self.merging.store(false, Ordering::Release);
            return false;
        };
        if quiet && unplaced.is_empty() && cursors.iter().any(Option::is_some) {
            merged = merged.with_cursors(cursors);
        }
        let items = merged.len();
        let (merged, replaced) = self.save_and_map(merged);
        self.overlay.lock().prune_merged(seq, &unplaced);
        // The checkpoint on disk belongs to the old index: write one for this one soon.
        *self.last_checkpoint.lock() = None;
        self.checkpointed.lock().clear();
        self.merges.fetch_add(1, Ordering::Relaxed);
        self.merging.store(false, Ordering::Release);
        self.building.store(false, Ordering::Release);
        self.set_index(merged);
        if let Some(old) = replaced {
            let _ = std::fs::remove_file(old);
        }
        log::info!(
            "global search: folded {} changes into the index of {}, no rewalk ({} items, {} \
             left over, {:.1} s)",
            recorded - unplaced.len(),
            crate::index::roots_label(&self.opts.roots),
            items,
            unplaced.len(),
            started.elapsed().as_secs_f32()
        );
        true
    }
}
