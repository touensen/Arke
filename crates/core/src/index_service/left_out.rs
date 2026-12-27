// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Roots the last build couldn't list (#1499): which and why, when to look at them again, and how
//! long rebuilds wait after one that saved nothing, so that no root can keep the whole index from
//! being built, or have it built over and over.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{IndexService, ROOT_RETRY, ROOT_RETRY_MAX, Rebuild, Shared, spawn};
use crate::index::RootFailure;

/// What the last build couldn't list, and what waits because of it.
#[derive(Debug, Default)]
pub(super) struct LeftOut {
    /// Why each root can't be listed, `None` if it can (same order as `opts.roots`; short until
    /// the first failure).
    roots: Vec<Option<RootFailure>>,
    /// Builds and looks in a row that found a root still away: each doubles the wait.
    pub(super) failures: u32,
    /// Rebuilds that start by themselves wait until then, after a build that saved nothing.
    hold: Option<Instant>,
    /// When to look whether the roots that are away are back.
    look_at: Option<Instant>,
}

/// Wait before trying again after `failures` (from 1) in a row.
pub(super) fn retry_wait(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    ROOT_RETRY
        .saturating_mul(1 << doublings)
        .min(ROOT_RETRY_MAX)
}

impl Shared {
    /// Why root `i` couldn't be listed last time; `None` if it could.
    pub(super) fn root_failure(&self, i: usize) -> Option<RootFailure> {
        self.left_out.lock().roots.get(i).copied().flatten()
    }

    /// The roots that couldn't be listed last time.
    fn left_out_roots(&self) -> Vec<usize> {
        let left = self.left_out.lock();
        (0..left.roots.len())
            .filter(|&i| left.roots[i].is_some())
            .collect()
    }

    /// Whether `dir` is on a root that couldn't be listed last time: what the index has of it, if
    /// anything, is from an earlier build.
    pub(super) fn is_left_out(&self, dir: &Path) -> bool {
        self.left_out_roots()
            .into_iter()
            .filter_map(|i| self.opts.roots.get(i))
            .any(|root| crate::path::is_within(dir, root))
    }

    /// The roots that are away: the index keeps what an earlier build found there.
    pub(super) fn away_roots(&self) -> Vec<PathBuf> {
        self.opts
            .roots
            .iter()
            .enumerate()
            .filter(|&(i, _)| self.root_failure(i) == Some(RootFailure::Away))
            .map(|(_, root)| root.clone())
            .collect()
    }

    /// Why root `i` can't be listed now, `None` if it can. Asks the disk for its first item only.
    pub(super) fn probe_root(&self, i: usize) -> Option<RootFailure> {
        let root = self.opts.roots.get(i)?;
        self.fs
            .read_dir(root)
            .and_then(|mut items| items.next().transpose())
            .err()
            .map(|err| RootFailure::of(&err))
    }

    /// Records whether root `i` can be listed, and logs it when that changed (not at each try).
    pub(super) fn note_root(&self, i: usize, failure: Option<RootFailure>) {
        let Some(root) = self.opts.roots.get(i) else {
            return;
        };
        let before = {
            let mut left = self.left_out.lock();
            if left.roots.len() <= i {
                left.roots.resize(i + 1, None);
            }
            std::mem::replace(&mut left.roots[i], failure)
        };
        if before == failure {
            return;
        }
        let root = root.display();
        match failure {
            Some(RootFailure::Denied) => {
                log::warn!("global search: no permission to list {root}, leaving it out");
            }
            Some(RootFailure::Away) => {
                log::warn!(
                    "global search: can't list {root} now, keeping what the index has of it"
                );
            }
            None => log::info!("global search: {root} can be listed again"),
        }
    }

    /// Records what a walk of all roots couldn't list.
    pub(super) fn note_walk(&self, failed: &[(usize, RootFailure)]) {
        for i in 0..self.opts.roots.len() {
            let failure = failed.iter().find(|(root, _)| *root == i);
            self.note_root(i, failure.map(|&(_, why)| why));
        }
    }

    /// As a build starts: looks again at the roots left out of the last one. One that is back is
    /// watched again before the walk gets to it.
    pub(super) fn recheck_left_out(&self) {
        let mut back = false;
        for i in self.left_out_roots() {
            let failure = self.probe_root(i);
            self.note_root(i, failure);
            back |= failure.is_none();
        }
        if back {
            self.watch_alive.store(false, Ordering::Release);
        }
    }

    /// Saves which roots the index just saved was built without, for [`Self::recall_left_out`].
    pub(super) fn save_left_out(&self) {
        let Some(cache) = &self.opts.cache else {
            return;
        };
        let path = left_out_path(cache);
        let names: Vec<String> = self
            .left_out_roots()
            .into_iter()
            .filter_map(|i| self.opts.roots.get(i))
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        if names.is_empty() {
            let _ = std::fs::remove_file(path);
        } else if let Err(err) = std::fs::write(&path, names.join("\n")) {
            log::warn!("failed to save {}: {err}", path.display());
        }
    }

    /// At startup, with the saved index loaded: looks again at the roots it was built without.
    /// Whether one of them can be listed now, so it is worth a rebuild; the others stay left out
    /// and are no reason for one.
    pub(super) fn recall_left_out(&self) -> bool {
        if self.index.read().is_none() {
            return false;
        }
        let Some(names) = self
            .opts
            .cache
            .as_ref()
            .and_then(|cache| std::fs::read_to_string(left_out_path(cache)).ok())
        else {
            return false;
        };
        let mut back = false;
        for (i, root) in self.opts.roots.iter().enumerate() {
            if names.lines().any(|name| Path::new(name) == root.as_path()) {
                let failure = self.probe_root(i);
                self.note_root(i, failure);
                back |= failure.is_none();
            }
        }
        if !back {
            self.plan_look();
        }
        back
    }

    /// When a rebuild for `reason` may start, if it has to wait because the last one saved
    /// nothing. One the user asks for, and one for exclusions just changed, doesn't wait.
    pub(super) fn held_until(&self, reason: Rebuild) -> Option<Instant> {
        if matches!(reason, Rebuild::Requested) || self.next_rules.lock().is_some() {
            return None;
        }
        let now = Instant::now();
        self.left_out.lock().hold.filter(|at| *at > now)
    }

    /// After a build that saved nothing: it is tried again after `wait`, and other rebuilds wait
    /// until then too, whatever asks for them (the changes keep coming in, so one would start
    /// right away).
    pub(super) fn hold_builds(&self, reason: Rebuild, wait: Duration) {
        let now = Instant::now();
        let until = now + wait;
        {
            let mut left = self.left_out.lock();
            left.hold = Some(until);
            left.look_at = None;
        }
        // This one covers whatever else was scheduled, but what the user asked for while it ran
        // still comes next.
        let before = self.scheduled.lock().take();
        self.schedule(reason, until);
        if let Some((asked, at)) =
            before.filter(|&(r, at)| at <= now && self.held_until(r).is_none())
        {
            self.schedule(asked, at);
        }
    }

    /// Another failure in a row: how long to wait now.
    pub(super) fn count_failure(&self) -> Duration {
        let mut left = self.left_out.lock();
        left.failures = left.failures.saturating_add(1);
        retry_wait(left.failures)
    }

    /// Rebuilds no longer wait. Returns the reason of the one [`Self::hold_builds`] put off, which
    /// is no longer scheduled.
    fn end_hold(&self) -> Option<Rebuild> {
        let hold = self.left_out.lock().hold.take()?;
        self.scheduled
            .lock()
            .take_if(|(_, at)| *at == hold)
            .map(|(reason, _)| reason)
    }

    /// A build saved its index: rebuilds no longer wait, and the roots that are away are looked at
    /// again later.
    pub(super) fn build_saved(&self) {
        self.end_hold();
        self.plan_look();
    }

    /// Sets when to look again at the roots that are away, later each time. Those there is no
    /// permission for aren't looked at by the clock: at the next build, start or change of drives.
    fn plan_look(&self) {
        let mut left = self.left_out.lock();
        if left.roots.contains(&Some(RootFailure::Away)) {
            left.failures = left.failures.saturating_add(1);
            left.look_at = Some(Instant::now() + retry_wait(left.failures));
        } else {
            left.failures = 0;
            left.look_at = None;
        }
    }

    /// From the periodic check: looks at the roots that are away once it's time.
    pub(super) fn look_if_due(self: &Arc<Self>) {
        // A build looks at them itself.
        if self.building.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        let due = self.left_out.lock().look_at.take_if(|at| *at <= now);
        if due.is_some() {
            self.look_again();
        }
    }

    /// Looks whether a root left out can be listed now, and rebuilds only then: a look costs one
    /// listing per such root, a rebuild walks every drive. On a thread of its own: a drive that
    /// is failing can take long to answer.
    fn look_again(self: &Arc<Self>) {
        if self.looking.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        spawn("index-roots-look", &self.opts.thread_init, move || {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let mut back = false;
            for i in shared.left_out_roots() {
                match shared.probe_root(i) {
                    // Noted by the build, which then watches it again too.
                    None => back = true,
                    failure => shared.note_root(i, failure),
                }
            }
            if back {
                let reason = shared.end_hold().unwrap_or(Rebuild::RootReadable);
                shared.request_build(reason);
            } else {
                shared.plan_look();
            }
            shared.looking.store(false, Ordering::Release);
        });
    }
}

impl IndexService {
    /// Drives came, went or were unlocked: looks now whether a root the index was built without
    /// can be listed, and indexes it then. Nothing to do when none was left out. Only starts a
    /// thread, so fine on the UI thread.
    pub fn drives_changed(&self) {
        let shared = &self.shared;
        {
            let mut left = shared.left_out.lock();
            if left.roots.iter().all(Option::is_none) {
                return;
            }
            left.failures = 0;
        }
        shared.look_again();
    }
}

/// The roots the saved index was built without, a path per line (`index.bin` -> `index.left`); no
/// file when it has them all.
pub(super) fn left_out_path(cache: &Path) -> PathBuf {
    cache.with_extension("left")
}
