// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Bringing the installed index in line with the rules when they change (exclusions, default
//! exclusions added back, build folders skipped), without a rebuild ([`Index::align`]): at
//! startup for a saved index that followed other rules, and while running when settings change.
//!
//! [`Index::align`]: crate::index::Index::align

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::{Followed, Rebuild, Shared, spawn};

impl Shared {
    /// [`Self::align_if_due`] on a thread of its own (a pass over the index).
    pub(super) fn align_soon(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        spawn("index-align", &self.opts.thread_init, move || {
            if let Some(shared) = weak.upgrade() {
                shared.align_if_due();
            }
        });
    }

    /// Brings the installed index in line with the rules if it follows others, unless a build or
    /// merge runs (each asks again when it ends). Background threads only.
    pub(super) fn align_if_due(self: &Arc<Self>) {
        // Not held for nothing: a status asked for just then would say "building". Rules changed
        // after this look are aligned with by who changed them.
        if !self.align_due() {
            return;
        }
        if self.building.swap(true, Ordering::AcqRel) {
            log::debug!(
                "global search {}: rules changed while the index is held, brought in line after",
                crate::index::roots_label(&self.opts.roots)
            );
            return;
        }
        self.step("bringing the index in line with the rules");
        let taken_back = self.align_held();
        self.building.store(false, Ordering::Release);
        self.step("idle");
        // The one told of while it was held said "building".
        (self.on_change)();
        match taken_back {
            Some(folders) => self.list_taken_back(folders),
            None => self.request_build(Rebuild::SettingsChanged),
        }
        // The rules may have changed again meanwhile.
        if self.align_due() {
            self.align_soon();
        }
    }

    /// The start is done with the index without a build (following changes, or nothing to
    /// catch up on): `building` is let go, and the rules changed while it was held (settings
    /// changed during the start; [`Self::align_if_due`] passes over them then) are brought in
    /// line now, as a build or a merge does when it ends.
    pub(super) fn done_starting(self: &Arc<Self>) {
        self.building.store(false, Ordering::Release);
        self.step("start: done, the index is let go");
        (self.on_change)();
        if self.align_due() {
            self.align_soon();
        }
    }

    /// Whether the installed index follows other rules than the ones now.
    fn align_due(&self) -> bool {
        let rules = self.rules();
        self.followed
            .lock()
            .as_ref()
            .is_some_and(|followed| !followed.matches(&rules))
    }

    /// The work of [`Self::align_if_due`], with `building` held by the caller (also the start,
    /// before it follows changes): returns the folders gone into again, to list into the delta.
    /// Only those are listed (build folders, when skipping them is turned off): unless they hold
    /// more than a rebuild is cheaper for ([`merge_policy::burst_limit`]), or how much isn't
    /// known (a walk doesn't count what it skips): then `None`, and the caller rebuilds the
    /// index with the rules now, right away (it is current only once it has those folders).
    ///
    /// [`merge_policy::burst_limit`]: super::merge_policy::burst_limit
    pub(super) fn align_held(self: &Arc<Self>) -> Option<Vec<PathBuf>> {
        let rules = self.rules();
        let before = match &*self.followed.lock() {
            Some(followed) if !followed.matches(&rules) => followed.rules(&rules),
            _ => return Some(Vec::new()),
        };
        let Some(index) = self.index.read().clone() else {
            return Some(Vec::new());
        };
        let started = Instant::now();
        // A folder changed since the build is judged by what its copy in the delta says.
        let delta = self
            .delta
            .read()
            .as_ref()
            .filter(|d| Arc::ptr_eq(d.main(), &index))
            .map(Arc::clone);
        let Some(aligned) = index.align_with(&before, &rules, &self.stopped, delta.as_deref())
        else {
            return Some(Vec::new());
        };
        drop(delta);
        self.count_items();
        let limit = super::merge_policy::burst_limit(index.size_bytes()) as u64;
        if aligned.taken_back_items.is_none_or(|items| items > limit) {
            log::info!(
                "global search: {} folders to go into again hold {} items, rebuilding instead",
                aligned.taken_back.len(),
                aligned
                    .taken_back_items
                    .map_or_else(|| "an unknown number of".to_owned(), |n| n.to_string())
            );
            return None;
        }
        let mut dropped = false;
        let mut only_in_delta = 0;
        {
            let mut current = self.delta_mut();
            if let Some(delta) = current.as_mut().filter(|d| Arc::ptr_eq(d.main(), &index)) {
                let delta = Arc::make_mut(delta);
                let mut skipped = self.skipped.lock();
                for dir in &aligned.folders_left_out {
                    // What was recorded inside since the build isn't in the totals counted:
                    // count it by walking.
                    if let Some(id) = delta.find(dir)
                        && delta.forget_inside(id) > 0
                    {
                        skipped.mark(dir);
                        dropped = true;
                    }
                }
                // A folder made since the build is only in the delta, where the walk of the main
                // index doesn't see it: a user's exclusion new now is looked for there too.
                let left_out: Vec<String> = aligned
                    .folders_left_out
                    .iter()
                    .map(|p| crate::path::key(p))
                    .collect();
                let was: Vec<String> = before
                    .excluded
                    .iter()
                    .map(|p| crate::path::key(p))
                    .collect();
                for dir in &rules.excluded {
                    let key = crate::path::key(dir);
                    if was.contains(&key) || left_out.contains(&key) {
                        continue;
                    }
                    if let Some(id) = delta.find(dir)
                        && delta.forget_inside(id) > 0
                    {
                        skipped.mark(dir);
                        dropped = true;
                        only_in_delta += 1;
                    }
                }
                drop(skipped);
            }
            drop(current);
        }
        if dropped {
            // The log's records can't say that (their ids still hold): it is written anew at
            // the next save.
            self.unsaved.lock().start_over();
        }
        *self.followed.lock() = Some(Followed::of(&rules));
        *self.pruned.lock() = None;
        self.rules_unsaved.store(true, Ordering::Release);
        log::info!(
            "global search: brought the index of {} in line with the exclusions, no rebuild ({} \
             folders left out with {} items, {} listed again, {:.2} s)",
            crate::index::roots_label(&self.opts.roots),
            aligned.folders_left_out.len() + only_in_delta,
            aligned.left_out,
            aligned.taken_back.len(),
            started.elapsed().as_secs_f32()
        );
        self.opts.searches.all_changed();
        (self.on_change)();
        Some(aligned.taken_back)
    }

    /// Lists what the folders gone into again hold, as folders moved in.
    pub(super) fn list_taken_back(self: &Arc<Self>, folders: Vec<PathBuf>) {
        if !folders.is_empty() {
            self.enqueue(folders.into_iter().map(|dir| (dir, true)));
        }
    }
}
