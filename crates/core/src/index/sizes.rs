// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folder sizes summed from the index instead of walking the disk, with the delta's changes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    Delta, FLAG_DIR, FLAG_LINK, Index, NO_PARENT, SKIPPED_UNKNOWN, SKIPPED_WORDS, is_cloud_file,
};

/// One subfolder's size from [`Index::child_dir_sizes`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedDirSize {
    /// Folder name as indexed.
    pub name: String,
    /// Files below it that the index knows of (changes since the build applied).
    pub size: crate::dirsize::DirSize,
    /// The same with categories, space on disk and folders, from [`Index::usage_below`] only.
    pub usage: crate::dirsize::Usage,
    /// Folders below it whose contents aren't indexed; walk them and add.
    pub unindexed: Vec<PathBuf>,
    /// Folders below it whose contents the index skips (build folders, exclusions) but counted
    /// when it was built from a whole-volume listing, with what they held then (space on disk for
    /// [`SKIPPED_CLUSTER`]-byte clusters). Not in `size` or `usage`: add them, or walk the ones
    /// changed since ([`crate::index_service::IndexService::usage_below`] does).
    ///
    /// [`SKIPPED_CLUSTER`]: super::SKIPPED_CLUSTER
    pub skipped: Vec<(PathBuf, crate::dirsize::Usage)>,
}

impl Index {
    /// Sizes of the subfolders of `dir`, summed from the index with `delta`'s changes (see the
    /// module docs; `delta` is this index's). Folders inside that the index has no contents for
    /// come back in [`IndexedDirSize::unindexed`]: walk those and add them for the same total as
    /// a full walk. The ones it counted from a listing come back in [`IndexedDirSize::skipped`]
    /// instead. `None` if the index doesn't have `dir`'s contents or `cancel` was set.
    ///
    /// Relies on parents being added before their children, which both build paths do.
    pub fn child_dir_sizes(
        &self,
        dir: &Path,
        delta: Option<&Delta>,
        cancel: &AtomicBool,
    ) -> Option<Vec<IndexedDirSize>> {
        self.sum_below(dir, delta, None, cancel)
            .map(|(_, children)| children)
    }

    /// Everything below `dir` counted as [`crate::dirsize::usage`] counts a walk: the files
    /// directly in it and the folder count in the first value, each subfolder's
    /// [`IndexedDirSize::usage`] (categories, and space on disk for clusters of `cluster` bytes)
    /// in the second. A cloud file that isn't on this device takes no space on disk, as in a walk
    /// ([`crate::dirsize::file_on_disk`]). Same `None` and unindexed folders as
    /// [`Self::child_dir_sizes`].
    pub fn usage_below(
        &self,
        dir: &Path,
        delta: Option<&Delta>,
        cluster: u64,
        cancel: &AtomicBool,
    ) -> Option<(crate::dirsize::Usage, Vec<IndexedDirSize>)> {
        self.sum_below(dir, delta, Some(cluster), cancel)
    }

    /// One pass for [`Self::child_dir_sizes`] (`detail` `None`: sizes and counts only, as fast as
    /// before) and [`Self::usage_below`] (`detail`: the cluster size; categories and space on
    /// disk too, and the files directly in `dir`): over the nodes after `dir`'s, an item changed
    /// since the build counted as its copy in `delta` says, then over the delta's new items.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the index's items, then one over the delta's"
    )]
    fn sum_below(
        &self,
        dir: &Path,
        delta: Option<&Delta>,
        detail: Option<u64>,
        cancel: &AtomicBool,
    ) -> Option<(crate::dirsize::Usage, Vec<IndexedDirSize>)> {
        const NONE: u32 = u32::MAX;
        let mut direct = crate::dirsize::Usage::default();
        let target = self.resolve(dir, delta, cancel)?;
        let first = target as usize + 1;
        // Per node after `target`: which child of `target` it is under (NONE: not under one).
        let mut slots = vec![NONE; self.nodes.len().saturating_sub(first)];
        let mut out: Vec<IndexedDirSize> = Vec::new();
        // Folders renamed or moved since the build: counted where they are now, after the pass
        // over the index ([`Tally`]), which leaves them out where they were.
        let moves = delta.filter(|d| d.has_moves());
        for (i, node) in self.nodes.iter().enumerate().skip(first) {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let p = node.parent();
            let mut slot = if p == target {
                NONE
            } else if p != NO_PARENT && p > target {
                let slot = slots[p as usize - first];
                if slot == NONE {
                    continue;
                }
                slot
            } else {
                continue;
            };
            let id = u32::try_from(i).ok()?;
            // Moved since: not here, nor what is below it.
            if let Some(d) = moves
                && d.is_moved(id)
            {
                continue;
            }
            // Taken out since the build: nothing below counts either (all taken out with it).
            // Changed since: what its copy holds.
            let Some(look) = self.look_now(id, delta) else {
                continue;
            };
            let is_dir = look.flags & FLAG_DIR != 0;
            if look.flags & FLAG_LINK != 0 {
                continue;
            }
            if p == target {
                if !is_dir {
                    if let Some(cluster) = detail {
                        let cloud = is_cloud_file(look.flags);
                        count_indexed(&mut direct, look.name, look.size, cluster, cloud);
                    }
                    continue;
                }
                direct.folders += u64::from(detail.is_some());
                slot = u32::try_from(out.len()).ok()?;
                out.push(IndexedDirSize {
                    name: look.name.to_string(),
                    ..IndexedDirSize::default()
                });
            }
            let child = &mut out[slot as usize];
            if is_dir {
                if p != target {
                    child.usage.folders += u64::from(detail.is_some());
                }
                if self.goes_into_now(id, delta) {
                    slots[i - first] = slot;
                } else {
                    // Counted while building from a listing (a skipped build folder) or when it
                    // was left out since, or walked.
                    let path = self.path_of(id);
                    match self.skipped_usage(id).or_else(|| self.late_usage(id)) {
                        Some(usage) => child.skipped.push((path, usage)),
                        None => child.unindexed.push(path),
                    }
                }
            } else {
                child.size.bytes += look.size;
                child.size.files += 1;
                if let Some(cluster) = detail {
                    let cloud = is_cloud_file(look.flags);
                    count_indexed(&mut child.usage, look.name, look.size, cluster, cloud);
                }
            }
        }
        if let Some(delta) = moves {
            let mut tally = Tally {
                index: self,
                delta,
                detail,
                direct: &mut direct,
                out: &mut out,
            };
            tally.moved_since(target, first, &slots, cancel)?;
        } else if let Some(delta) = delta {
            // The delta's new items, a folder before what it holds: under `target` through a
            // folder of the index's (its slot) or one of the delta's.
            let base = delta.main_len();
            let mut fresh_slots = vec![NONE; delta.len()];
            for local in 0..u32::try_from(delta.len()).ok()? {
                if local % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let id = delta.global(local);
                if !delta.is_there(id) || delta.is_copy(id) {
                    continue;
                }
                let p = delta.parent_of(id);
                let mut slot = if p == target {
                    NONE
                } else if let Some(at) = p.checked_sub(base) {
                    match fresh_slots.get(at as usize) {
                        Some(&slot) if slot != NONE => slot,
                        _ => continue,
                    }
                } else if p > target {
                    match slots.get(p as usize - first) {
                        Some(&slot) if slot != NONE => slot,
                        _ => continue,
                    }
                } else {
                    continue;
                };
                let Some(look) = delta.look(id) else {
                    continue;
                };
                let is_dir = look.flags & FLAG_DIR != 0;
                if look.flags & FLAG_LINK != 0 {
                    continue;
                }
                if p == target {
                    if !is_dir {
                        if let Some(cluster) = detail {
                            let cloud = is_cloud_file(look.flags);
                            count_indexed(&mut direct, look.name, look.size, cluster, cloud);
                        }
                        continue;
                    }
                    direct.folders += u64::from(detail.is_some());
                    slot = u32::try_from(out.len()).ok()?;
                    out.push(IndexedDirSize {
                        name: look.name.to_string(),
                        ..IndexedDirSize::default()
                    });
                }
                let child = &mut out[slot as usize];
                if is_dir {
                    if p != target {
                        child.usage.folders += u64::from(detail.is_some());
                    }
                    if look.is_plain_folder() {
                        fresh_slots[local as usize] = slot;
                    } else {
                        child.unindexed.push(delta.path_of(id));
                    }
                } else {
                    child.size.bytes += look.size;
                    child.size.files += 1;
                    if let Some(cluster) = detail {
                        let cloud = is_cloud_file(look.flags);
                        count_indexed(&mut child.usage, look.name, look.size, cluster, cloud);
                    }
                }
            }
        }
        Some((direct, out))
    }

    /// The totals of skipped folder `id` (`skipped`), if the index has them.
    pub(super) fn skipped_usage(&self, id: u32) -> Option<crate::dirsize::Usage> {
        let k = self.skipped_ids.binary_search(&id).ok()?;
        let words = self
            .skipped
            .get(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)?;
        if words[0] == SKIPPED_UNKNOWN {
            return None;
        }
        let mut usage = crate::dirsize::Usage {
            bytes: words[0],
            on_disk: words[1],
            files: words[2],
            folders: words[3],
            ..crate::dirsize::Usage::default()
        };
        usage.categories.copy_from_slice(&words[4..]);
        Some(usage)
    }
}

/// No slot: directly in the folder summed.
const NO_SLOT: u32 = u32::MAX;

/// [`Index::sum_below`]'s count of the delta when folders were renamed or moved since the build
/// ([`Delta::has_moves`]): the delta's items are then no longer a folder before what it holds,
/// so each item hung under what was counted (`target` itself, or a folder the pass over the
/// index counted) is counted with everything it holds now, folder by folder
/// ([`Delta::members`]): the delta's new items and the main folders moved since, which the pass
/// over the index left out where they were. Whatever else is below them is reached from them,
/// so each item is counted once.
struct Tally<'a> {
    index: &'a Index,
    delta: &'a Delta,
    detail: Option<u64>,
    direct: &'a mut crate::dirsize::Usage,
    out: &'a mut Vec<IndexedDirSize>,
}

impl Tally<'_> {
    /// Counts the delta's items and the moved folders below `target`; `slots` are the pass
    /// over the index's (for the items from `first` on). `None` when cancelled.
    fn moved_since(
        &mut self,
        target: u32,
        first: usize,
        slots: &[u32],
        cancel: &AtomicBool,
    ) -> Option<()> {
        let delta = self.delta;
        let base = delta.main_len();
        // Where an item in folder `p` goes: directly in `target`, or in a folder the pass over
        // the index counted (one moved, or below one, it left out).
        let slot_in = |p: u32| {
            if p == target {
                Some(NO_SLOT)
            } else if p < base && p > target {
                slots
                    .get(p as usize - first)
                    .copied()
                    .filter(|&slot| slot != NO_SLOT)
            } else {
                None
            }
        };
        for local in 0..u32::try_from(delta.len()).ok()? {
            if local % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let id = delta.global(local);
            if !delta.is_there(id) || delta.is_copy(id) {
                continue;
            }
            if let Some(slot) = slot_in(delta.parent_of(id)) {
                self.tree(id, slot);
            }
        }
        for id in delta.moved_items() {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if delta.is_there(id)
                && let Some(slot) = slot_in(delta.parent_of(id))
            {
                self.tree(id, slot);
            }
        }
        Some(())
    }

    /// Counts item `id` (a global id) and all it holds now into `slot` (a folder directly in
    /// the one summed; [`NO_SLOT`]: `id` is directly in it).
    fn tree(&mut self, id: u32, slot: u32) {
        let Some(slot) = self.one(id, slot) else {
            return;
        };
        let mut folders = vec![id];
        while let Some(folder) = folders.pop() {
            let delta = self.delta;
            for child in delta.members(folder) {
                if delta.is_there(child) && self.one(child, slot).is_some() {
                    folders.push(child);
                }
            }
        }
    }

    /// Counts item `id` alone into `slot` (as [`Self::tree`]); the slot what is below it goes
    /// to when it is a folder the index goes into, else `None`.
    fn one(&mut self, id: u32, slot: u32) -> Option<u32> {
        let delta = self.delta;
        let look = delta.look_now(id)?;
        if look.flags & FLAG_LINK != 0 {
            return None;
        }
        let is_dir = look.flags & FLAG_DIR != 0;
        if slot == NO_SLOT {
            if !is_dir {
                if let Some(cluster) = self.detail {
                    let cloud = is_cloud_file(look.flags);
                    count_indexed(self.direct, look.name, look.size, cluster, cloud);
                }
                return None;
            }
            self.direct.folders += u64::from(self.detail.is_some());
            let top = u32::try_from(self.out.len()).ok()?;
            self.out.push(IndexedDirSize {
                name: look.name.to_string(),
                ..IndexedDirSize::default()
            });
            return self.enters(id, top);
        }
        let child = self.out.get_mut(slot as usize)?;
        if is_dir {
            child.usage.folders += u64::from(self.detail.is_some());
            return self.enters(id, slot);
        }
        child.size.bytes += look.size;
        child.size.files += 1;
        if let Some(cluster) = self.detail {
            let cloud = is_cloud_file(look.flags);
            count_indexed(&mut child.usage, look.name, look.size, cluster, cloud);
        }
        None
    }

    /// For folder `id` counted into `slot`: `slot` when the index goes into it, else it is
    /// noted as counted when it was left out, or to walk, and `None`.
    fn enters(&mut self, id: u32, slot: u32) -> Option<u32> {
        let delta = self.delta;
        if delta.enters(id) {
            return Some(slot);
        }
        let path = delta.path_of(id);
        let held = (id < delta.main_len())
            .then(|| {
                self.index
                    .skipped_usage(id)
                    .or_else(|| self.index.late_usage(id))
            })
            .flatten();
        let child = self.out.get_mut(slot as usize)?;
        match held {
            Some(usage) => child.skipped.push((path, usage)),
            None => child.unindexed.push(path),
        }
        None
    }
}

/// A skipped folder's words as the index keeps them ([`Index::skipped_usage`] back); totals that
/// are partial count as unknown, so the folder is walked.
pub(super) fn skipped_words(usage: &crate::dirsize::Usage) -> [u64; SKIPPED_WORDS] {
    let mut words = [0; SKIPPED_WORDS];
    words[0] = if usage.partial {
        SKIPPED_UNKNOWN
    } else {
        usage.bytes
    };
    words[1] = usage.on_disk;
    words[2] = usage.files;
    words[3] = usage.folders;
    words[4..].copy_from_slice(&usage.categories);
    words
}

/// Counts a file the index knows of (`name`, `size` bytes) into `usage`, as
/// [`crate::dirsize::count_file`] counts a listed one: a cloud file that isn't on this device
/// (`cloud`) takes no space on disk.
pub(super) fn count_indexed(
    usage: &mut crate::dirsize::Usage,
    name: &str,
    size: u64,
    cluster: u64,
    cloud: bool,
) {
    let ext = name.rsplit_once('.').map_or_default(|(_, e)| e);
    let mut buf = [0; crate::filetype::EXT_MAX];
    let ext = crate::filetype::ext_lowercase(ext, &mut buf);
    usage.bytes += size;
    if !cloud {
        usage.on_disk += crate::dirsize::round_to_clusters(size, cluster);
    }
    usage.files += 1;
    usage.categories[crate::dirsize::Category::of_extension(ext).index()] += size;
}
