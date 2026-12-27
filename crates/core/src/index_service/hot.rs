// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the index status shows (#884): which folders changed the most in the last hour, and what
//! each root holds and when it last changed. Counted as changes are recorded, read without
//! touching the disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use super::{HOT_BUCKETS, HOT_FOLDERS_KEPT, IndexService, Shared};

/// Changes of one folder, in [`HOT_BUCKETS`] slices of the window.
#[derive(Clone, Copy, Debug)]
struct Counts {
    /// The slice (time since the start divided by the slice length) of the last change.
    last: u64,
    /// Changes per slice, as a ring indexed by slice number.
    slices: [u32; HOT_BUCKETS],
}

impl Counts {
    /// Moves the ring to slice `now`: the slices that passed since are empty.
    fn advance(&mut self, now: u64) {
        let passed = now.saturating_sub(self.last);
        if passed >= HOT_BUCKETS as u64 {
            self.slices = [0; HOT_BUCKETS];
        } else {
            for slice in self.last + 1..=now {
                self.slices[(slice % HOT_BUCKETS as u64) as usize] = 0;
            }
        }
        self.last = self.last.max(now);
    }

    /// Changes in the window ending at slice `now`.
    fn total(&self, now: u64) -> u32 {
        let mut copy = *self;
        copy.advance(now);
        copy.slices.iter().fold(0, |sum, n| sum.saturating_add(*n))
    }
}

/// Changes per folder over the last window (an hour): a small table, [`HOT_FOLDERS_KEPT`]
/// folders at most, updated with one hash lookup per recorded change.
#[derive(Debug)]
pub(super) struct HotFolders {
    start: Instant,
    /// Length of one slice.
    slice: Duration,
    folders: HashMap<PathBuf, Counts>,
}

impl HotFolders {
    /// A table counting over `window` (an hour; shorter in tests), starting at `start`.
    pub(super) fn new(window: Duration, start: Instant) -> Self {
        Self {
            start,
            slice: (window / HOT_BUCKETS as u32).max(Duration::from_millis(1)),
            folders: HashMap::new(),
        }
    }

    fn slice_of(&self, at: Instant) -> u64 {
        let since = at.saturating_duration_since(self.start);
        (since.as_nanos() / self.slice.as_nanos()) as u64
    }

    /// Counts one change of an item in `folder` at `at`.
    pub(super) fn add(&mut self, folder: &Path, at: Instant) {
        let now = self.slice_of(at);
        if let Some(counts) = self.folders.get_mut(folder) {
            counts.advance(now);
            let slot = &mut counts.slices[(now % HOT_BUCKETS as u64) as usize];
            *slot = slot.saturating_add(1);
            return;
        }
        if self.folders.len() >= HOT_FOLDERS_KEPT {
            self.shrink(now);
        }
        let mut counts = Counts {
            last: now,
            slices: [0; HOT_BUCKETS],
        };
        counts.slices[(now % HOT_BUCKETS as u64) as usize] = 1;
        self.folders.insert(folder.to_path_buf(), counts);
    }

    /// Makes room: drops the folders with nothing in the window, then all but the busiest half.
    fn shrink(&mut self, now: u64) {
        self.folders.retain(|_, c| c.total(now) > 0);
        if self.folders.len() < HOT_FOLDERS_KEPT {
            return;
        }
        let mut totals: Vec<u32> = self.folders.values().map(|c| c.total(now)).collect();
        let keep = HOT_FOLDERS_KEPT / 2;
        let (_, &mut cut, _) = totals.select_nth_unstable_by(keep, |a, b| b.cmp(a));
        // Folders tied with the cut fill what the busier ones leave.
        let mut room = keep.saturating_sub(totals.iter().filter(|&&n| n > cut).count());
        self.folders.retain(|_, c| {
            let total = c.total(now);
            let stays = total > cut || (total == cut && room > 0);
            if total == cut && stays {
                room -= 1;
            }
            stays
        });
    }

    /// Folders in the table (tests check it stays bounded).
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.folders.len()
    }

    /// The folders with more than `threshold` changes in the window ending at `at`, the most
    /// changed first, at most `max`.
    pub(super) fn busiest(&self, threshold: u32, max: usize, at: Instant) -> Vec<(PathBuf, u32)> {
        let now = self.slice_of(at);
        let mut over: Vec<(PathBuf, u32)> = self
            .folders
            .iter()
            .map(|(dir, c)| (dir, c.total(now)))
            .filter(|&(_, n)| n > threshold)
            .map(|(dir, n)| (dir.clone(), n))
            .collect();
        over.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        over.truncate(max);
        over
    }
}

/// What the status shows of one root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootStatus {
    /// The root, as given in the options.
    pub root: PathBuf,
    /// Items under it in the current index (changes since the last merge not counted); `None`
    /// until counted for this index (done in the background; `on_change` is called after).
    pub items: Option<usize>,
    /// When the index last changed under it: the last recorded change or when its walk began,
    /// whichever is later; `None` before the first index.
    pub changed_at: Option<SystemTime>,
}

impl Shared {
    /// Counts the changes in one batch (each path once) for the hot folders table and notes
    /// which roots they were under.
    pub(super) fn count_changes(&self, paths: &[(PathBuf, bool)]) {
        if paths.is_empty() {
            return;
        }
        let now = Instant::now();
        {
            let mut hot = self.hot.lock();
            for (path, _) in paths {
                if let Some(folder) = path.parent() {
                    hot.add(folder, now);
                }
            }
        }
        let roots = &self.opts.roots;
        let mut touched = vec![false; roots.len()];
        for (path, _) in paths {
            if let Some(i) = roots.iter().position(|r| crate::path::is_within(path, r)) {
                touched[i] = true;
            }
        }
        let stamp = SystemTime::now();
        let mut changed = self.root_changed.lock();
        changed.resize(roots.len(), None);
        for (slot, touched) in changed.iter_mut().zip(touched) {
            if touched {
                *slot = Some(stamp);
            }
        }
    }
}

impl IndexService {
    /// Folders with more than `threshold` recorded changes in the last hour, the most changed
    /// first, at most `max`. Reads a small table: no disk access, fine on the UI thread.
    /// Folders the user excluded never show up: their changes aren't recorded.
    pub fn hot_folders(&self, threshold: u32, max: usize) -> Vec<(PathBuf, u32)> {
        self.hot_folders_at(threshold, max, Instant::now())
    }

    /// [`Self::hot_folders`] with at most `per_root` folders of each root, so a busy system drive
    /// doesn't hide the others, and none a default exclusion covers (those changes aren't
    /// recorded any more; some may still be counted from before).
    pub fn hot_folders_per_root(&self, threshold: u32, per_root: usize) -> Vec<(PathBuf, u32)> {
        let all = self.hot_folders_at(threshold, usize::MAX, Instant::now());
        let roots = &self.shared.opts.roots;
        let defaults = self.shared.rules().defaults.clone();
        let mut taken = vec![0usize; roots.len()];
        all.into_iter()
            .filter(|(dir, _)| {
                if !defaults.is_empty() && dir.ancestors().any(|a| defaults.excludes(a)) {
                    return false;
                }
                let Some(i) = roots.iter().position(|r| crate::path::is_within(dir, r)) else {
                    return false;
                };
                taken[i] += 1;
                taken[i] <= per_root
            })
            .collect()
    }

    pub(super) fn hot_folders_at(
        &self,
        threshold: u32,
        max: usize,
        at: Instant,
    ) -> Vec<(PathBuf, u32)> {
        self.shared.hot.lock().busiest(threshold, max, at)
    }

    /// Each root with its item count and when it last changed, from what the index already
    /// knows; fine on the UI thread. The first call for a new index starts counting its items
    /// in the background (`items` is `None` until then, and `on_change` is called when done).
    pub fn root_status(&self) -> Vec<RootStatus> {
        let shared = &self.shared;
        let index = shared.index.read().clone();
        let counts = index.as_ref().and_then(|index| {
            // Counted again once items are taken out (a folder left out since, say).
            let key = (Arc::as_ptr(index) as usize, index.live_len());
            if let Some((known, counts)) = &*shared.root_counts.lock()
                && *known == key
            {
                return Some(counts.clone());
            }
            if !shared.root_counting.swap(true, Ordering::AcqRel) {
                let weak = Arc::downgrade(shared);
                let index = Arc::clone(index);
                super::spawn("index-root-count", &shared.opts.thread_init, move || {
                    let counts = index.count_per_root();
                    if let Some(shared) = weak.upgrade() {
                        let key = (Arc::as_ptr(&index) as usize, index.live_len());
                        *shared.root_counts.lock() = Some((key, counts));
                        shared.root_counting.store(false, Ordering::Release);
                        (shared.on_change)();
                    }
                });
            }
            None
        });
        let built = index.as_ref().map(|index| index.built_at());
        let changed = shared.root_changed.lock().clone();
        shared
            .opts
            .roots
            .iter()
            .enumerate()
            .map(|(i, root)| {
                let seen = changed.get(i).copied().flatten();
                RootStatus {
                    root: root.clone(),
                    items: counts.as_ref().and_then(|c| c.get(i).copied()),
                    changed_at: built.into_iter().chain(seen).max(),
                }
            })
            .collect()
    }
}
