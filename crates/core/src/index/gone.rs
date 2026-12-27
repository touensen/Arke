// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What changed in an installed index without making a new one: items taken out since it was
//! built (a bit per item, so a search skips them; removed, or changed with a copy in the delta,
//! [`super::Delta`]), and folders whose contents the rules leave out now, or go into again,
//! since the exclusions changed. Excluding a folder, or adding one back, needs no rebuild: what
//! was inside is taken out (its totals counted first, so folder sizes stay right), or the folder
//! is listed again into the delta. A merge bakes all of it into the next saved index.
//!
//! Only the installed index's children table can find a subtree, so all of it needs
//! [`Index::index_children`] first; without it nothing is ever taken out.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use parking_lot::RwLock;

use super::{
    ATTR_HIDDEN, ATTR_SYSTEM, BuildRules, Delta, FLAG_DIR, FLAG_LINK, FLAG_PRUNED, Index,
    NO_PARENT, SKIPPED_CLUSTER, attrs_of, is_cloud_file, rel_components,
};
use crate::dirsize::Usage;

/// The changes of an installed index ([`Index::since`]).
#[derive(Debug, Default)]
pub(super) struct Since {
    /// A bit per item: taken out.
    gone: Vec<AtomicU64>,
    /// Items taken out.
    count: AtomicUsize,
    /// Anything in `late` or `back`: lets the passes over every folder skip the lookups.
    rules_changed: AtomicBool,
    /// Folders whose contents are left out since the build, with what they held then (`None`:
    /// not known, walk it).
    late: RwLock<HashMap<u32, Option<Usage>>>,
    /// Folders the build left out that are gone into again.
    back: RwLock<HashSet<u32>>,
}

impl Since {
    /// Room for `items` items.
    /// Room for `items` items in all (a delta grows as changes come).
    pub(super) fn grow(&mut self, items: usize) {
        while self.gone.len() < items.div_ceil(64) {
            self.gone.push(AtomicU64::new(0));
        }
    }

    pub(super) fn sized(items: usize) -> Self {
        Self {
            gone: (0..items.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            ..Self::default()
        }
    }

    fn is_gone(&self, id: u32) -> bool {
        self.gone
            .get(id as usize / 64)
            .is_some_and(|w| w.load(Ordering::Relaxed) & (1 << (id % 64)) != 0)
    }

    /// Takes `id` out; whether it wasn't already.
    pub(super) fn take_out(&self, id: u32) -> bool {
        let Some(word) = self.gone.get(id as usize / 64) else {
            return false;
        };
        let bit = 1u64 << (id % 64);
        let fresh = word.fetch_or(bit, Ordering::Relaxed) & bit == 0;
        if fresh {
            self.count.fetch_add(1, Ordering::Relaxed);
        }
        fresh
    }

    /// Puts `id` back (a delta's item there again); whether it was taken out.
    fn put_back(&self, id: u32) -> bool {
        let Some(word) = self.gone.get(id as usize / 64) else {
            return false;
        };
        let bit = 1u64 << (id % 64);
        let was = word.fetch_and(!bit, Ordering::Relaxed) & bit != 0;
        if was {
            self.count.fetch_sub(1, Ordering::Relaxed);
        }
        was
    }

    /// The bits as they are now ([`Index::gone_bits`]).
    fn bits(&self) -> Vec<u64> {
        self.gone
            .iter()
            .map(|w| w.load(Ordering::Relaxed))
            .collect()
    }
}

/// Whether bit `id` is set in `bits` (from [`Index::gone_bits`]).
pub(super) fn bit_set(bits: &[u64], id: u32) -> bool {
    bits.get(id as usize / 64)
        .is_some_and(|w| w & (1 << (id % 64)) != 0)
}

/// The rules an installed index follows beyond its build, as saved with its changes: the folders
/// left out since (with their totals) and the ones gone into again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LateRules {
    /// Folders whose contents are left out since the build, by id, with their totals.
    pub left_out: Vec<(u32, Option<Usage>)>,
    /// Folders the build left out that are gone into again, by id.
    pub back: Vec<u32>,
}

/// What [`Index::align`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Aligned {
    /// Items taken out: inside folders the rules leave out now.
    pub left_out: usize,
    /// The folders whose contents are left out now.
    pub folders_left_out: Vec<PathBuf>,
    /// The folders gone into again: what they hold now is to be listed into the delta.
    pub taken_back: Vec<PathBuf>,
    /// About how many items they hold, from the totals counted when they were left out; `None`
    /// when not known for one of them (left out by a walk, which doesn't count them).
    pub taken_back_items: Option<u64>,
}

impl Default for Aligned {
    fn default() -> Self {
        Self {
            left_out: 0,
            folders_left_out: Vec::new(),
            taken_back: Vec::new(),
            taken_back_items: Some(0),
        }
    }
}

impl LateRules {
    /// Nothing changed since the build.
    pub fn is_empty(&self) -> bool {
        self.left_out.is_empty() && self.back.is_empty()
    }
}

impl Index {
    /// Whether item `id` was taken out since the build.
    pub fn is_gone(&self, id: u32) -> bool {
        self.since.is_gone(id)
    }

    /// Takes item `id` alone out (changed since the build: its copy is in the delta, and what is
    /// below it stays). Whether it wasn't already.
    pub fn forget_one(&self, id: u32) -> bool {
        self.since.take_out(id)
    }

    /// Puts item `id` back (only a delta's: one of its items there again). Whether it was out.
    pub(super) fn put_back(&self, id: u32) -> bool {
        self.since.put_back(id)
    }

    /// Which items are taken out now, a bit each: what a merge goes by while changes go on
    /// being recorded ([`Self::merged`]). 1/8 of a byte per item.
    pub fn gone_bits(&self) -> Vec<u64> {
        self.since.bits()
    }

    /// Items taken out since the build.
    pub fn gone_count(&self) -> usize {
        self.since.count.load(Ordering::Relaxed)
    }

    /// Items that are still there: [`Self::len`] less the ones taken out.
    pub fn live_len(&self) -> usize {
        self.len().saturating_sub(self.gone_count())
    }

    /// Whether anything was taken out (searches skip the bit test when not).
    pub(super) fn any_gone(&self) -> bool {
        self.gone_count() > 0
    }

    /// Whether the index goes into folder `id` now: a plain folder, not taken out, and not one
    /// whose contents are left out (by the build, unless gone into again since, or since).
    pub(super) fn goes_into(&self, id: u32) -> bool {
        let Some(node) = self.nodes.get(id as usize) else {
            return false;
        };
        !self.is_gone(id) && self.goes_into_flags(id, node.flags())
    }

    /// [`Self::goes_into`] with `delta`'s changes: a folder changed since the build is taken out
    /// of the index, and its copy in the delta says what it is now.
    pub(super) fn goes_into_now(&self, id: u32, delta: Option<&Delta>) -> bool {
        if !self.is_gone(id) {
            return self.goes_into(id);
        }
        delta
            .and_then(|d| d.replacement(id).and_then(|copy| d.look(copy)))
            .is_some_and(|copy| self.goes_into_flags(id, copy.flags))
    }

    /// Whether the index goes into folder `id` when it is what `flags` say, by the rules now.
    fn goes_into_flags(&self, id: u32, flags: u8) -> bool {
        if flags & (FLAG_DIR | FLAG_LINK) != FLAG_DIR {
            return false;
        }
        if !self.since.rules_changed.load(Ordering::Relaxed) {
            return flags & FLAG_PRUNED == 0;
        }
        if flags & FLAG_PRUNED != 0 {
            self.since.back.read().contains(&id)
        } else {
            !self.since.late.read().contains_key(&id)
        }
    }

    /// Whether folder `id`'s contents are left out since the build ([`Self::leave_out`]).
    pub(super) fn is_left_out_late(&self, id: u32) -> bool {
        self.since.rules_changed.load(Ordering::Relaxed) && self.since.late.read().contains_key(&id)
    }

    /// Whether folder `id`, left out by the build, is gone into again ([`Self::take_back`]).
    pub(super) fn is_taken_back(&self, id: u32) -> bool {
        self.since.rules_changed.load(Ordering::Relaxed) && self.since.back.read().contains(&id)
    }

    /// The totals of folder `id` as it was when its contents were left out since the build.
    pub(super) fn late_usage(&self, id: u32) -> Option<Usage> {
        if !self.since.rules_changed.load(Ordering::Relaxed) {
            return None;
        }
        self.since.late.read().get(&id).copied().flatten()
    }

    /// The node of `path`, file or folder, if the index has it and it wasn't taken out. Goes
    /// down from its root by name through the children table; `None` without one.
    pub fn locate(&self, path: &Path) -> Option<u32> {
        let (root, rel) = self
            .roots
            .iter()
            .find_map(|r| rel_components(path, r).map(|rel| (r, rel)))?;
        let mut cur = self.root_id(root)?;
        for part in &rel {
            cur = self.child_named(cur, part, |id| !self.is_gone(id))?;
        }
        (!self.is_gone(cur)).then_some(cur)
    }

    /// The node of root `root` (one of [`Self::roots`]), through the children table.
    pub(super) fn root_id(&self, root: &Path) -> Option<u32> {
        let children = self.children.as_ref()?;
        let root_name = root.to_string_lossy();
        children
            .roots
            .iter()
            .copied()
            .find(|&id| self.name(&self.nodes[id as usize]) == root_name)
    }

    /// Takes item `id` and everything below it out (removed since the build): searches, folder
    /// sizes and the items under a folder leave them out from now on. Returns how many were
    /// taken out. Bits in memory only, no disk access.
    pub fn forget_tree(&self, id: u32) -> usize {
        let mut taken = usize::from(self.since.take_out(id));
        taken += self.forget_below(id);
        taken
    }

    /// Takes everything below folder `id` out (not the folder); returns how many.
    fn forget_below(&self, id: u32) -> usize {
        let Some(children) = self.children.as_ref() else {
            return 0;
        };
        let mut taken = 0;
        let mut folders = vec![id];
        while let Some(folder) = folders.pop() {
            for &kid in children.of_folder(folder) {
                if self.since.take_out(kid) {
                    taken += 1;
                }
                folders.push(kid);
            }
        }
        taken
    }

    /// Leaves out what is inside folder `id` from now on, as a build with the new rules would:
    /// what it holds is counted first (as a build from a listing counts a folder it skips), so
    /// the sizes of the folders above it stay right, then taken out. The folder itself stays
    /// findable. Returns how many items were taken out.
    pub fn leave_out(&self, id: u32) -> usize {
        self.leave_out_now(id, None)
    }

    /// [`Self::leave_out`] with `delta`'s changes (a folder changed since the build is still
    /// there, as its copy).
    fn leave_out_now(&self, id: u32, delta: Option<&Delta>) -> usize {
        if !self.goes_into_now(id, delta) {
            return 0;
        }
        let usage = self.usage_of_tree_now(id, delta);
        self.since.late.write().insert(id, usage);
        self.since.back.write().remove(&id);
        self.since.rules_changed.store(true, Ordering::Relaxed);
        self.forget_below_now(id, delta)
    }

    /// [`Self::forget_below`] with `delta`'s moves: what is in folder `id` now goes ([`Delta`]'s
    /// members: a folder moved out of it stays, one moved into it goes), this index's items only
    /// (the delta's own are the caller's to take out). Without moves, as `forget_below`.
    pub(super) fn forget_below_now(&self, id: u32, delta: Option<&Delta>) -> usize {
        let Some(delta) = delta.filter(|d| d.has_moves()) else {
            return self.forget_below(id);
        };
        let len = delta.main_len();
        let mut taken = 0;
        let mut folders = vec![id];
        // Each item is gone into once at most; the bound only stops a damaged delta (an item in
        // its own subtree) from holding the index forever.
        let mut left = delta.walk_bound();
        while let Some(folder) = folders.pop() {
            let Some(rest) = left.checked_sub(1) else {
                break;
            };
            left = rest;
            for kid in delta.members(folder) {
                if kid < len && self.since.take_out(kid) {
                    taken += 1;
                }
                folders.push(kid);
            }
        }
        taken
    }

    /// [`Self::usage_of_tree`] with `delta`'s changes when folders moved since the build: what
    /// folder `id` holds now, the folders moved into it counted and the ones moved out not, and
    /// the delta's items in it as they are. Without moves, as `usage_of_tree`.
    fn usage_of_tree_now(&self, id: u32, delta: Option<&Delta>) -> Option<Usage> {
        let Some(delta) = delta.filter(|d| d.has_moves()) else {
            return self.usage_of_tree(id);
        };
        let mut usage = Usage::default();
        let mut folders = vec![id];
        // As in `forget_below_now`: a damaged delta can't hold the index forever (not known).
        let mut left = delta.walk_bound();
        while let Some(folder) = folders.pop() {
            left = left.checked_sub(1)?;
            for kid in delta.members(folder) {
                if !delta.is_there(kid) {
                    continue;
                }
                let Some(look) = delta.look_now(kid) else {
                    continue;
                };
                let flags = look.flags;
                if flags & FLAG_LINK != 0 {
                    continue;
                }
                if flags & FLAG_DIR == 0 {
                    super::sizes::count_indexed(
                        &mut usage,
                        look.name,
                        look.size,
                        SKIPPED_CLUSTER,
                        is_cloud_file(flags),
                    );
                    continue;
                }
                usage.folders += 1;
                if delta.enters(kid) {
                    folders.push(kid);
                } else if kid < delta.main_len() {
                    usage += self.skipped_usage(kid).or_else(|| self.late_usage(kid))?;
                } else {
                    // One of the delta's the index doesn't go into: what it holds isn't known.
                    return None;
                }
            }
        }
        Some(usage)
    }

    /// Goes into folder `id` again, which the rules left out (an exclusion removed): what it
    /// holds now is listed again by the caller into the delta. Whether anything changed.
    pub fn take_back(&self, id: u32) -> bool {
        self.take_back_now(id, None)
    }

    /// [`Self::take_back`] with `delta`'s changes (a folder changed since the build is still
    /// there, as its copy).
    fn take_back_now(&self, id: u32, delta: Option<&Delta>) -> bool {
        let Some(flags) = self.look_now(id, delta).map(|look| look.flags) else {
            return false;
        };
        if flags & (FLAG_DIR | FLAG_LINK) != FLAG_DIR {
            return false;
        }
        let late = self.since.late.write().remove(&id).is_some();
        let back = flags & FLAG_PRUNED != 0 && self.since.back.write().insert(id);
        if back {
            self.since.rules_changed.store(true, Ordering::Relaxed);
        }
        late || back
    }

    /// The folders left out or gone into again since the build, to save with the changes.
    pub fn late_rules(&self) -> LateRules {
        let mut left_out: Vec<(u32, Option<Usage>)> = self
            .since
            .late
            .read()
            .iter()
            .map(|(&id, &usage)| (id, usage))
            .collect();
        left_out.sort_unstable_by_key(|(id, _)| *id);
        let mut back: Vec<u32> = self.since.back.read().iter().copied().collect();
        back.sort_unstable();
        LateRules { left_out, back }
    }

    /// Puts back what [`Self::late_rules`] saved for this index: the folders left out (what was
    /// inside them taken out again) and the ones gone into again.
    pub fn restore_late_rules(&self, rules: &LateRules) {
        if rules.is_empty() {
            return;
        }
        {
            let mut late = self.since.late.write();
            for &(id, usage) in &rules.left_out {
                if (id as usize) < self.nodes.len() {
                    late.insert(id, usage);
                }
            }
        }
        {
            let mut back = self.since.back.write();
            back.extend(
                rules
                    .back
                    .iter()
                    .copied()
                    .filter(|&id| (id as usize) < self.nodes.len()),
            );
        }
        self.since.rules_changed.store(true, Ordering::Relaxed);
        for &(id, _) in &rules.left_out {
            self.forget_below(id);
        }
    }

    /// [`Self::locate`], if the item's own name is spelled as in `path` (any letter case on the
    /// way to it).
    pub fn locate_exactly(&self, path: &Path) -> Option<u32> {
        let id = self.locate(path)?;
        let name = path.file_name()?.to_string_lossy();
        (self.name(&self.nodes[id as usize]) == name).then_some(id)
    }

    /// Brings the installed index in line with `rules`, where it followed `before` (as built, or
    /// as brought in line last time): a folder `rules` leave out and the index goes into has its
    /// contents taken out ([`Self::leave_out`]), and one `before` left out that `rules` don't is
    /// gone into again ([`Self::take_back`]): list what those hold now into the delta. Each
    /// folder is judged by [`BuildRules::skips_folder`], the one rule a build goes by, so this
    /// does what a rebuild with `rules` would without one: for exclusions changed, default ones
    /// changed or added back, and build folders skipped. One pass over the folders; `None` if
    /// cancelled.
    pub fn align(
        &self,
        before: &BuildRules,
        rules: &BuildRules,
        cancel: &AtomicBool,
    ) -> Option<Aligned> {
        self.align_with(before, rules, cancel, None)
    }

    /// [`Self::align`] with `delta`'s changes: a folder changed since the build is judged by
    /// what its copy says it is now. What the delta recorded inside the folders left out is the
    /// caller's to take out ([`Delta::forget_inside`]).
    pub fn align_with(
        &self,
        before: &BuildRules,
        rules: &BuildRules,
        cancel: &AtomicBool,
        delta: Option<&Delta>,
    ) -> Option<Aligned> {
        let children = self.children.as_ref()?;
        let mut out = Aligned::default();
        let hidden_system = ATTR_HIDDEN | ATTR_SYSTEM;
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let id = u32::try_from(i).ok()?;
            let gone = self.is_gone(id);
            if node.parent() == NO_PARENT
                || (!gone && node.flags() & (FLAG_DIR | FLAG_LINK) != FLAG_DIR)
            {
                continue;
            }
            // Changed since the build: what its copy says it is now; taken out otherwise.
            let Some(look) = self.look_now(id, delta) else {
                continue;
            };
            if look.flags & (FLAG_DIR | FLAG_LINK) != FLAG_DIR {
                continue;
            }
            let name = look.name.to_lowercase();
            // Where it is now: it, or a folder above it, may have moved since.
            let moves = delta.filter(|d| d.has_moves());
            let parent = moves.map_or_else(|| node.parent(), |d| d.parent_of(id));
            // The other names in its folder, for a build folder known by its project file.
            let beside = |marks: fn(&str) -> bool| match moves {
                Some(d) => d.any_file_in(parent, marks),
                None => children.of_folder(parent).iter().any(|&s| {
                    let sibling = self.nodes[s as usize];
                    sibling.flags() & FLAG_DIR == 0 && marks(&self.name(&sibling).to_lowercase())
                }),
            };
            let path = || moves.map_or_else(|| self.path_of(id), |d| d.path_of(id));
            let skip = rules.skips_folder(&name, path, beside);
            if self.goes_into_now(id, delta) {
                if skip {
                    out.left_out += self.leave_out_now(id, delta);
                    out.folders_left_out.push(path());
                }
            } else if !skip
                // What it is still keeps it out (a hidden system folder).
                && attrs_of(look.attrs) & hidden_system != hidden_system
                && before.skips_folder(&name, path, beside)
            {
                // What it held when it was counted: how much listing it again takes.
                let held = self.skipped_usage(id).or_else(|| self.late_usage(id));
                if self.take_back_now(id, delta) {
                    out.taken_back_items = match (out.taken_back_items, held) {
                        (Some(sum), Some(usage)) => Some(sum + usage.files + usage.folders),
                        _ => None,
                    };
                    out.taken_back.push(path());
                }
            }
        }
        Some(out)
    }

    /// What everything below folder `id` holds, counted as [`crate::dirsize::usage`] counts a
    /// walk (space on disk for [`SKIPPED_CLUSTER`]-byte clusters); `None` if a folder inside has
    /// contents the index doesn't know.
    fn usage_of_tree(&self, id: u32) -> Option<Usage> {
        let children = self.children.as_ref()?;
        let mut usage = Usage::default();
        let mut folders = vec![id];
        while let Some(folder) = folders.pop() {
            for &kid in children.of_folder(folder) {
                if self.is_gone(kid) {
                    continue;
                }
                let node = self.nodes[kid as usize];
                let flags = node.flags();
                if flags & FLAG_LINK != 0 {
                    continue;
                }
                if flags & FLAG_DIR == 0 {
                    super::sizes::count_indexed(
                        &mut usage,
                        self.name(&node),
                        self.size(kid as usize),
                        SKIPPED_CLUSTER,
                        is_cloud_file(flags),
                    );
                    continue;
                }
                usage.folders += 1;
                if self.goes_into(kid) {
                    folders.push(kid);
                } else {
                    usage += self.skipped_usage(kid).or_else(|| self.late_usage(kid))?;
                }
            }
        }
        Some(usage)
    }
}
