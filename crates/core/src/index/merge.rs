// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folding the delta into a new index without walking again, written as it is worked out
//! ([`MergePlan`]): the new index is never put together in memory first, so a merge holds the
//! delta and a few bits per item, not a second copy of the index.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::gone::bit_set;
use super::persist::{Counting, Head, PIECE, put_extensions};
use super::sizes::skipped_words;
use super::storage::{Column, NAME_CHUNK, Names, entry_name, push_name};
use super::{
    BuildRules, CHANGE_PART, Delta, FLAG_CLOUD, FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_PRUNED,
    Index, Look, MAX_ITEMS, NAME_MAX, NO_PARENT, Node, SIZE_BIG, SKIPPED_WORDS, Seen, attrs_of,
    lists_into, rel_components,
};
use crate::journal::Cursor;

/// Output of [`Index::merged`].
pub struct Merged {
    /// The index with the changes folded in.
    pub index: Index,
    /// Items of the delta it left out: their folder is one the index doesn't go into (or the
    /// index is full), so what is in it isn't kept.
    pub unplaced: Vec<PathBuf>,
}

/// No name of [`MergePlan::names`].
const NO_NAME: u32 = u32::MAX;

/// Whether `size` goes to an index's big sizes ([`SIZE_BIG`]).
fn is_big(size: u64) -> bool {
    !matches!(u32::try_from(size), Ok(small) if small != SIZE_BIG)
}

/// A delta item a merge places after the main index's items (or a main item moved since, or
/// below one: [`Placing`]).
struct Placed {
    /// Its global id in the delta (a main id for a main item).
    id: u32,
    /// Its folder's id in the new index.
    parent: u32,
    flags: u8,
    /// Its name among [`MergePlan::names`].
    name: u32,
}

/// The new index's name pool.
enum Pool {
    /// The old pool as it is, the new names after it.
    Kept,
    /// Made anew from the entries items still use, in their order, the new names after them
    /// (each once, sharing the entry there is of the same name).
    Anew {
        /// A bit per 4-byte slot of the old pool where an entry still used starts.
        used: Vec<u64>,
        /// Per 64 slots of the old pool: bytes of the entries still used before them.
        before: Vec<u32>,
        /// Bytes of the entries still used.
        len: usize,
        /// Where every [`NAME_CHUNK`]-th of them starts in the new pool.
        marks: Vec<u32>,
    },
}

/// The names a merge adds to the pool, each once ([`MergePlan::names`]).
#[derive(Default)]
struct NewNames<'a> {
    list: Vec<&'a str>,
    ids: HashMap<&'a str, u32>,
}

impl<'a> NewNames<'a> {
    fn add(&mut self, name: &'a str) -> u32 {
        let next = u32::try_from(self.list.len()).unwrap_or(NO_NAME);
        let id = *self.ids.entry(name).or_insert(next);
        if id == next {
            self.list.push(name);
        }
        id
    }
}

/// A merge worked out ([`Index::merge_plan`]): which main items stay (a bit each; an item's new
/// id is the number of bits before its own), the delta's items placed after them, and the new
/// name pool's layout, so [`Self::write_to`] writes the new index column after column straight
/// from the old one and the delta. What it holds: a bit per item and its rank (an eighth and a
/// sixteenth of a byte), a bit and a half per 32 bytes of name pool when the pool is made anew,
/// and what is proportional to the delta (its new names, its items placed); never the new index.
pub struct MergePlan<'a> {
    index: &'a Index,
    delta: Option<&'a Delta>,
    /// A bit per main item: in the new index.
    kept: Vec<u64>,
    /// Main items kept before each 64.
    rank: Vec<u32>,
    kept_count: u32,
    /// The delta's copies of main items, by main id: the copy's global id, and its new name
    /// among `names` when it was renamed ([`NO_NAME`] if not).
    copies: Vec<(u32, u32, u32)>,
    /// The delta's items placed after the main ones, in order.
    placed: Vec<Placed>,
    unplaced: Vec<PathBuf>,
    pool: Pool,
    /// Where each of the new names' entries starts in the new pool.
    name_at: Vec<u32>,
    /// The new names' entries the old pool doesn't have, after the old ones.
    tail: Names,
    /// Where every [`NAME_CHUNK`]-th entry of `tail` starts, in it.
    tail_marks: Column<u32>,
    /// Entries in the new pool.
    name_count: usize,
    big_count: usize,
    skipped: Vec<(u32, [u64; SKIPPED_WORDS])>,
    /// The new index's roots: the old one's, or the one root kept.
    roots: Vec<PathBuf>,
    cursors: Vec<Option<Cursor>>,
    skipped_build_dirs: bool,
    excluded_hash: u32,
    extensions: Vec<(u32, Vec<u8>)>,
}

/// An item of the new index as a merge writes it: a main item (with its copy in the delta when
/// it changed since) or one of the delta's placed after them.
enum Item<'a> {
    Main {
        id: u32,
        copy: Option<(Look<'a>, u32)>,
    },
    Placed(&'a Placed, Look<'a>),
}

impl Index {
    /// Works out a new index with `delta`'s changes folded in, without walking or reading the
    /// MFT again: what was taken out is dropped (`gone`, the bits of [`Self::gone_bits`] when the
    /// delta was taken, while changes go on being recorded; the bits now without it), a copy in
    /// the delta takes its main item's place, and the delta's new items are appended in id order
    /// (a folder before what it holds). Items whose folder the index doesn't go into come back in
    /// [`MergePlan::unplaced`]. `None` if cancelled. One pass over the items and, when the name
    /// pool is made anew, one over the pool; nothing of the new index is made yet
    /// ([`MergePlan::write_to`] writes it).
    ///
    /// The result keeps the walk time plus one second: it stays as stale as the walk for volumes
    /// that miss changes while Arke is closed, yet sorts after the index it came from, so the
    /// newer file is loaded and old checkpoints don't apply to it.
    pub fn merge_plan<'a>(
        &'a self,
        delta: Option<&'a Delta>,
        gone: Option<&[u64]>,
        rules: &BuildRules,
        cancel: &AtomicBool,
    ) -> Option<MergePlan<'a>> {
        self.plan(delta, gone, rules, cancel, None)
    }

    /// [`Self::merge_plan`] for root `root` alone (its place in [`Self::roots`]): a saved index of
    /// that drive by itself, with its journal position, what the delta changed below it, and a
    /// name pool of its own names only. How an index of several drives is split into one file
    /// per drive without walking any of them. `None` if cancelled or there is no such root.
    pub fn merge_plan_of_root<'a>(
        &'a self,
        delta: Option<&'a Delta>,
        gone: Option<&[u64]>,
        rules: &BuildRules,
        cancel: &AtomicBool,
        root: usize,
    ) -> Option<MergePlan<'a>> {
        self.roots.get(root)?;
        self.plan(delta, gone, rules, cancel, Some(root))
    }

    /// [`Self::merge_plan`], of root `root` alone when given ([`Self::merge_plan_of_root`]).
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the index, then one over the delta and one over the pool"
    )]
    fn plan<'a>(
        &'a self,
        delta: Option<&'a Delta>,
        gone: Option<&[u64]>,
        rules: &BuildRules,
        cancel: &AtomicBool,
        root: Option<usize>,
    ) -> Option<MergePlan<'a>> {
        debug_assert!(delta.is_none_or(|d| Arc::as_ptr(d.main()) == std::ptr::from_ref(self)));
        // The root kept, when only one is: its node's name is its path.
        let only = root.and_then(|r| self.roots.get(r));
        let only_name = only.map(|r| r.to_string_lossy().into_owned());
        let was_gone = |id: u32| match gone {
            Some(bits) => bit_set(bits, id),
            None => self.is_gone(id),
        };
        let mut copies: Vec<(u32, u32, u32)> = delta
            .map_or_else(Vec::new, Delta::copies)
            .into_iter()
            .map(|(main, copy)| (main, copy, NO_NAME))
            .collect();
        let mut names = NewNames::default();
        let pool: &str = &self.names;
        // The pool entries kept items use, a bit per 4-byte slot (1/32 of the pool).
        let mut used = vec![0u64; (pool.len() / 4 + 1).div_ceil(64)];
        let mut kept = vec![0u64; self.nodes.len().div_ceil(64)];
        let mut big_count = 0;
        let mut c = 0;
        // Folders renamed or moved since: placed where they are now with all they hold, after
        // the main items ([`Self::place_moved`]); left out where they were.
        let reshaped = delta.filter(|d| d.has_moves());
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let id = u32::try_from(i).ok()?;
            while copies.get(c).is_some_and(|&(main, _, _)| main < id) {
                c += 1;
            }
            if let Some(d) = reshaped
                && d.is_moved(id)
            {
                continue;
            }
            // Changed since the build: its copy in the delta takes its place.
            let copy = copies
                .get(c)
                .filter(|&&(main, _, _)| main == id)
                .and_then(|&(_, copy, _)| delta.and_then(|d| d.look(copy)));
            // Taken out since the build (removed, or inside a folder left out since).
            if copy.is_none() && was_gone(id) {
                continue;
            }
            let parent = node.parent();
            if parent == NO_PARENT {
                // Another root than the one kept: nothing below it is either.
                if only_name
                    .as_deref()
                    .is_some_and(|only| self.name(node) != only)
                {
                    continue;
                }
            } else if !bit_set(&kept, parent) {
                continue;
            }
            // Renamed in letter case only: the name it has now.
            let renamed = copy.filter(|look| look.name != self.name(node));
            if renamed.is_some_and(|look| look.name.len() > NAME_MAX) {
                return None;
            }
            kept[i / 64] |= 1 << (i % 64);
            if let Some(look) = renamed {
                copies[c].2 = names.add(look.name);
            } else {
                let slot = node.name as usize / 4;
                if let Some(word) = used.get_mut(slot / 64) {
                    *word |= 1 << (slot % 64);
                }
            }
            if is_big(copy.map_or_else(|| self.size(i), |look| look.size)) {
                big_count += 1;
            }
        }
        let mut rank = Vec::with_capacity(kept.len());
        let mut kept_count = 0u32;
        for word in &kept {
            rank.push(kept_count);
            kept_count += word.count_ones();
        }
        let new_id = |id: u32| {
            let i = id as usize;
            rank[i / 64] + (kept[i / 64] & ((1u64 << (i % 64)) - 1)).count_ones()
        };
        let copy_of = |id: u32| {
            let k = copies
                .binary_search_by_key(&id, |&(main, _, _)| main)
                .ok()?;
            delta.and_then(|d| d.look(copies[k].1))
        };
        // What a kept main item is in the new index.
        let flags_of = |id: u32| self.merged_flags(id, copy_of(id).as_ref());
        // Skipped folders still there, and still folders, keep their totals (what changed inside
        // them since is the index service's to follow); so do the ones left out since the build,
        // with the totals counted then.
        let mut skipped: Vec<(u32, [u64; SKIPPED_WORDS])> = Vec::new();
        let still = |id: u32| {
            bit_set(&kept, id)
                && flags_of(id) & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR | FLAG_PRUNED
        };
        for (k, &id) in self.skipped_ids.iter().enumerate() {
            if still(id)
                && let Some(words) = self.skipped.get(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)
                && let Ok(words) = <[u64; SKIPPED_WORDS]>::try_from(words)
            {
                skipped.push((new_id(id), words));
            }
        }
        for (id, usage) in self.late_rules().left_out {
            if still(id)
                && let Some(usage) = usage
            {
                skipped.push((new_id(id), skipped_words(&usage)));
            }
        }
        skipped.sort_unstable_by_key(|(id, _)| *id);
        skipped.dedup_by_key(|(id, _)| *id);
        // The delta's new items, in id order (a folder before what it holds).
        let mut placed: Vec<Placed> = Vec::new();
        let mut unplaced = Vec::new();
        if let Some(delta) = reshaped {
            let mut placing = Placing {
                index: self,
                delta,
                rules,
                kept_count,
                placed: &mut placed,
                names: &mut names,
                skipped: &mut skipped,
                big_count: &mut big_count,
            };
            let reached = placing.place_moved(
                &|id| bit_set(&kept, id),
                &new_id,
                &flags_of,
                &was_gone,
                cancel,
            )?;
            // What hangs under nothing kept: below a folder the index doesn't go into.
            for local in 0..u32::try_from(delta.len()).ok()? {
                let id = delta.global(local);
                if reached[local as usize] || !delta.is_there(id) || delta.is_copy(id) {
                    continue;
                }
                let path = delta.path_of(id);
                if only.is_none_or(|only| rel_components(&path, only).is_some()) {
                    unplaced.push(path);
                }
            }
        } else if let Some(delta) = delta {
            let base = delta.main_len();
            // Local id -> new id and flags.
            let mut moved = vec![(NO_PARENT, 0u8); delta.len()];
            for local in 0..u32::try_from(delta.len()).ok()? {
                if local % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let id = delta.global(local);
                // A copy took its main item's place above.
                if !delta.is_there(id) || delta.is_copy(id) {
                    continue;
                }
                let Some(look) = delta.look(id) else {
                    continue;
                };
                let p = delta.parent_of(id);
                let parent = match p.checked_sub(base) {
                    Some(at) => moved.get(at as usize).copied(),
                    None => bit_set(&kept, p).then(|| (new_id(p), flags_of(p))),
                }
                .filter(|&(new, flags)| {
                    new != NO_PARENT && flags & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR
                });
                let new = kept_count as usize + placed.len();
                let Some((parent, _)) = parent.filter(|_| new < MAX_ITEMS) else {
                    let path = delta.path_of(id);
                    // Below another root than the one kept: that root's own file has it.
                    if only.is_none_or(|only| rel_components(&path, only).is_some()) {
                        unplaced.push(path);
                    }
                    continue;
                };
                let mut flags = look.flags;
                // Gone into by the same rules as a build's: what the folder is (a hidden system
                // folder isn't, `lists_into`) and what the rules leave out (build folders beside
                // their project file, exclusions). The changes inside one that isn't are dropped
                // as they come, so it is marked as having no contents.
                let entered = || {
                    let entry = crate::entry::Entry::new(
                        look.name,
                        crate::entry::EntryKind::Dir,
                        0,
                        None,
                        attrs_of(look.attrs),
                    );
                    lists_into(&entry)
                        && !rules.skips_folder(
                            &entry.sort_key,
                            || delta.path_of(id),
                            |marks| delta.any_file_in(p, marks),
                        )
                };
                if flags & FLAG_DIR != 0 && flags & FLAG_LINK == 0 && !entered() {
                    flags |= FLAG_PRUNED;
                }
                let new = u32::try_from(new).ok()?;
                if is_big(look.size) {
                    big_count += 1;
                }
                placed.push(Placed {
                    id,
                    parent,
                    flags,
                    name: names.add(look.name),
                });
                moved[local as usize] = (new, flags);
            }
        }
        if reshaped.is_some() {
            // Skipped folders moved since are placed after the others.
            skipped.sort_unstable_by_key(|(id, _)| *id);
            skipped.dedup_by_key(|(id, _)| *id);
        }
        // Names no item uses any more pile up in the pool with each merge (removed items,
        // temporary files): past 1/16 of it the pool is made anew without them. Otherwise it is
        // kept as it is and the new names appended.
        let mut dead = 0;
        let mut at = 0;
        while at < pool.len() {
            let Some((_, next)) = entry_name(pool, at) else {
                break;
            };
            if !bit_set(&used, u32::try_from(at / 4).ok()?) {
                dead += next - at;
            }
            at = next;
        }
        // One root of several: its pool has its own names only, not every drive's.
        let anew = root.is_some() || dead * CHANGE_PART >= pool.len().max(1);
        // Where an entry the pool keeps already has a new name, in the new pool.
        let mut found = vec![NO_NAME; names.list.len()];
        let (pool_plan, start, count) = if anew {
            let mut before = vec![0u32; used.len()];
            let (mut len, mut count, mut marks) = (0usize, 0usize, Vec::new());
            let (mut at, mut group) = (0, 0);
            while at < pool.len() {
                if at % (1 << 20) == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let Some((name, next)) = entry_name(pool, at) else {
                    break;
                };
                let slot = at / 4;
                while group <= slot / 64 && group < before.len() {
                    before[group] = u32::try_from(len).ok()?;
                    group += 1;
                }
                if bit_set(&used, u32::try_from(slot).ok()?) {
                    if count.is_multiple_of(NAME_CHUNK) {
                        marks.push(u32::try_from(len).ok()?);
                    }
                    count += 1;
                    if let Some(&k) = names.ids.get(name)
                        && found[k as usize] == NO_NAME
                    {
                        found[k as usize] = u32::try_from(len).ok()?;
                    }
                    len += next - at;
                }
                at = next;
            }
            while group < before.len() {
                before[group] = u32::try_from(len).ok()?;
                group += 1;
            }
            (
                Pool::Anew {
                    used,
                    before,
                    len,
                    marks,
                },
                len,
                count,
            )
        } else {
            (Pool::Kept, pool.len(), self.name_count)
        };
        // The new names the pool doesn't have yet, after it.
        let mut tail = Names::default();
        let mut tail_marks = Column::default();
        let mut name_count = count;
        let mut name_at = Vec::with_capacity(names.list.len());
        for (k, name) in names.list.iter().enumerate() {
            if found[k] != NO_NAME {
                name_at.push(found[k]);
                continue;
            }
            name_at.push(u32::try_from(start + tail.len()).ok()?);
            push_name(&mut tail, &mut tail_marks, &mut name_count, name);
        }
        u32::try_from(start + tail.len()).ok()?;
        Some(MergePlan {
            index: self,
            delta,
            kept,
            rank,
            kept_count,
            copies,
            placed,
            unplaced,
            pool: pool_plan,
            name_at,
            tail,
            tail_marks,
            name_count,
            big_count,
            skipped,
            roots: only.map_or_else(|| self.roots.clone(), |only| vec![only.clone()]),
            cursors: match root {
                Some(r) => vec![self.cursor(r)],
                None => self.cursors.clone(),
            },
            // The rules changed since the build are in it now ([`Index::leave_out`]).
            skipped_build_dirs: rules.skip_build_dirs,
            excluded_hash: rules.fingerprint(),
            // What this version doesn't know of goes on as it was.
            extensions: self.extensions.clone(),
        })
    }

    /// A new index with `delta`'s changes folded in ([`Self::merge_plan`]), in memory: written
    /// into memory of its own, which it then reads as a saved file. What the index service saves
    /// right away it writes straight to the file instead ([`MergePlan::write_to`]). `None` if
    /// cancelled.
    pub fn merged(
        &self,
        delta: Option<&Delta>,
        gone: Option<&[u64]>,
        rules: &BuildRules,
        cancel: &AtomicBool,
    ) -> Option<Merged> {
        let plan = self.merge_plan(delta, gone, rules, cancel)?;
        let index = plan.in_memory(cancel).ok()?;
        Some(Merged {
            index,
            unplaced: plan.unplaced,
        })
    }

    /// What kept main item `id` is in a merged index: its flags (`copy`'s when it changed since
    /// the build), with a folder's contents left out or gone into again as the rules changed
    /// since.
    fn merged_flags(&self, id: u32, copy: Option<&Look<'_>>) -> u8 {
        let mut flags = copy.map_or_else(
            || self.nodes.get(id as usize).map_or(0, |n| n.flags()),
            |look| look.flags,
        );
        if flags & (FLAG_DIR | FLAG_LINK) == FLAG_DIR {
            if self.is_left_out_late(id) {
                flags |= FLAG_PRUNED;
            } else if self.is_taken_back(id) {
                flags &= !FLAG_PRUNED;
            }
        }
        flags
    }
}

/// A merge placing what is below the main items kept when folders were renamed or moved since
/// the build ([`Delta::has_moves`]): the delta's items are then no longer a folder before what it
/// holds, and a main folder moved goes where it is now with all it holds. Each item hung under a
/// main item kept is placed with what it holds now, folder by folder ([`Delta::members`]), so a
/// folder always comes before what it holds in the new index. Costs a pass over the delta and
/// one over what the moved folders hold, as many items as are placed.
struct Placing<'a, 'p> {
    index: &'a Index,
    delta: &'a Delta,
    rules: &'p BuildRules,
    kept_count: u32,
    placed: &'p mut Vec<Placed>,
    names: &'p mut NewNames<'a>,
    skipped: &'p mut Vec<(u32, [u64; SKIPPED_WORDS])>,
    big_count: &'p mut usize,
}

impl Placing<'_, '_> {
    /// Places what hangs under the main items kept (`kept`; their new ids `new_id`, and what
    /// they are in the new index `flags_of`): the delta's new items, and the main folders moved
    /// since with what they hold (taken out as `was_gone` says). Which of the delta's items
    /// were placed, by local id; `None` if cancelled.
    fn place_moved(
        &mut self,
        kept: &dyn Fn(u32) -> bool,
        new_id: &dyn Fn(u32) -> u32,
        flags_of: &dyn Fn(u32) -> u8,
        was_gone: &dyn Fn(u32) -> bool,
        cancel: &AtomicBool,
    ) -> Option<Vec<bool>> {
        let delta = self.delta;
        let base = delta.main_len();
        let there = |id: u32| {
            if id < base {
                delta.replacement(id).is_some() || !was_gone(id)
            } else {
                delta.is_there(id)
            }
        };
        let entered =
            |p: u32| kept(p) && flags_of(p) & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR;
        // What hangs under a main item kept: the delta's new items there, the folders moved
        // there; with the folder's new id.
        let mut starts: Vec<(u32, u32)> = Vec::new();
        for local in 0..u32::try_from(delta.len()).ok()? {
            let id = delta.global(local);
            if !delta.is_there(id) || delta.is_copy(id) {
                continue;
            }
            let p = delta.parent_of(id);
            if p < base && entered(p) {
                starts.push((id, new_id(p)));
            }
        }
        for id in delta.moved_items() {
            let p = delta.parent_of(id);
            if there(id) && p < base && entered(p) {
                starts.push((id, new_id(p)));
            }
        }
        let mut reached = vec![false; delta.len()];
        let mut stack: Vec<(u32, u32)> = Vec::new();
        for start in starts {
            stack.push(start);
            while let Some((id, parent)) = stack.pop() {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let Some((new, flags)) = self.place(id, parent, base) else {
                    continue;
                };
                if let Some(local) = id.checked_sub(base) {
                    reached[local as usize] = true;
                }
                if flags & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR {
                    // In the order they are in, the first on top.
                    let at = stack.len();
                    stack.extend(
                        delta
                            .members(id)
                            .filter(|&child| there(child))
                            .map(|child| (child, new)),
                    );
                    stack[at..].reverse();
                }
            }
        }
        Some(reached)
    }

    /// Places item `id` (a global id) in the folder of new id `parent`: its new id and flags;
    /// `None` when the index is full or it has nothing to place.
    fn place(&mut self, id: u32, parent: u32, base: u32) -> Option<(u32, u8)> {
        let (delta, rules) = (self.delta, self.rules);
        let look = delta.look_now(id)?;
        let new = self.kept_count as usize + self.placed.len();
        if new >= MAX_ITEMS {
            return None;
        }
        let new = u32::try_from(new).ok()?;
        let flags = if id < base {
            let copy = delta.replacement(id).and_then(|c| delta.look(c));
            self.index.merged_flags(id, copy.as_ref())
        } else {
            // Gone into by the same rules as a build's, as the delta's items are below.
            let p = delta.parent_of(id);
            let entered = || {
                let entry = crate::entry::Entry::new(
                    look.name,
                    crate::entry::EntryKind::Dir,
                    0,
                    None,
                    attrs_of(look.attrs),
                );
                lists_into(&entry)
                    && !rules.skips_folder(
                        &entry.sort_key,
                        || delta.path_of(id),
                        |marks| delta.any_file_in(p, marks),
                    )
            };
            let mut flags = look.flags;
            if flags & FLAG_DIR != 0 && flags & FLAG_LINK == 0 && !entered() {
                flags |= FLAG_PRUNED;
            }
            flags
        };
        if is_big(look.size) {
            *self.big_count += 1;
        }
        // A skipped folder keeps its totals where it is now.
        if id < base
            && flags & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR | FLAG_PRUNED
            && let Some(words) = self.index.skipped_words_of(id)
        {
            self.skipped.push((new, words));
        }
        let name = self.names.add(look.name);
        self.placed.push(Placed {
            id,
            parent,
            flags,
            name,
        });
        Some((new, flags))
    }
}

impl Index {
    /// The totals skipped folder `id` keeps in a merged index: counted by the build, or when it
    /// was left out since.
    fn skipped_words_of(&self, id: u32) -> Option<[u64; SKIPPED_WORDS]> {
        if let Ok(k) = self.skipped_ids.binary_search(&id) {
            return self
                .skipped
                .get(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)
                .and_then(|words| <[u64; SKIPPED_WORDS]>::try_from(words).ok());
        }
        self.late_usage(id).map(|usage| skipped_words(&usage))
    }
}

impl MergePlan<'_> {
    /// Items of the delta it leaves out: their folder is one the index doesn't go into (or the
    /// index is full), so what is in it isn't kept.
    pub fn unplaced(&self) -> &[PathBuf] {
        &self.unplaced
    }

    /// Items of the new index.
    pub fn len(&self) -> usize {
        self.kept_count as usize + self.placed.len()
    }

    /// No items at all.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Records each root's journal position (same order as the roots), as
    /// [`Index::with_cursors`].
    pub fn set_cursors(&mut self, cursors: Vec<Option<Cursor>>) {
        self.cursors = cursors;
    }

    /// Says in the new index's file that it follows the rules the old one was built with (build
    /// folders, exclusions), not the ones given: a file split off an index that isn't installed,
    /// whose rules aren't known otherwise.
    pub fn keep_build_rules(&mut self) {
        self.skipped_build_dirs = self.index.skipped_build_dirs;
        self.excluded_hash = self.index.excluded_hash;
    }

    /// Sets extension `tag` of the new index's file, as [`Index::set_extension`].
    pub fn set_extension(&mut self, tag: u32, bytes: Vec<u8>) {
        match self.extensions.iter_mut().find(|(t, _)| *t == tag) {
            Some(slot) => slot.1 = bytes,
            None => self.extensions.push((tag, bytes)),
        }
    }

    /// Whether it makes the name pool anew (else it keeps the old one and appends).
    #[cfg(test)]
    pub(super) const fn pool_made_anew(&self) -> bool {
        matches!(self.pool, Pool::Anew { .. })
    }

    /// Bytes it holds while it writes the new index (about): what the merge costs in memory.
    pub fn heap_bytes(&self) -> usize {
        let pool = match &self.pool {
            Pool::Kept => 0,
            Pool::Anew {
                used,
                before,
                marks,
                ..
            } => used.capacity() * 8 + before.capacity() * 4 + marks.capacity() * 4,
        };
        self.kept.capacity() * 8
            + self.rank.capacity() * 4
            + self.copies.capacity() * 12
            + self.placed.capacity() * size_of::<Placed>()
            + self.name_at.capacity() * 4
            + self.tail.heap_capacity()
            + self.tail_marks.heap_capacity() * 4
            + self.skipped.capacity() * (4 + SKIPPED_WORDS * 8)
            + pool
            + PIECE
    }

    /// The new index's header.
    fn head(&self) -> Head<'_> {
        let (start, marks) = match &self.pool {
            Pool::Kept => (self.index.names.len(), self.index.name_marks.len()),
            Pool::Anew { len, marks, .. } => (*len, marks.len()),
        };
        Head {
            built_at: self.index.built_at + 1,
            skipped_build_dirs: self.skipped_build_dirs,
            excluded_hash: self.excluded_hash,
            roots: &self.roots,
            cursors: &self.cursors,
            names_len: start + self.tail.len(),
            count: self.len(),
            big_count: self.big_count,
            name_count: self.name_count,
            mark_count: marks + self.tail_marks.len(),
            skipped_count: self.skipped.len(),
        }
    }

    /// Bytes of the new index's file.
    pub fn file_len(&self) -> usize {
        self.head().file_len(&self.extensions)
    }

    /// The new index's id of kept main item `id`: the kept items before it.
    fn new_id(&self, id: u32) -> u32 {
        let i = id as usize;
        self.rank[i / 64] + (self.kept[i / 64] & ((1u64 << (i % 64)) - 1)).count_ones()
    }

    /// Where the entry at `at` in the old pool is in the new one.
    fn pool_at(&self, at: u32) -> u32 {
        let Pool::Anew { used, before, .. } = &self.pool else {
            return at;
        };
        let pool: &str = &self.index.names;
        let slot = at as usize / 4;
        let group = slot / 64;
        let mut out = before.get(group).copied().unwrap_or(0);
        // The entries still used that start in the same 64 slots before it.
        let mut word = used.get(group).copied().unwrap_or(0) & ((1u64 << (slot % 64)) - 1);
        while word != 0 {
            let from = (group * 64 + word.trailing_zeros() as usize) * 4;
            out += entry_name(pool, from).map_or(0, |(_, next)| (next - from) as u32);
            word &= word - 1;
        }
        out
    }

    /// The new index's items in id order: the main items kept (with their copies), then the
    /// delta's placed.
    fn items(&self) -> impl Iterator<Item = Item<'_>> + '_ {
        let mut c = 0;
        let main = (0..u32::try_from(self.index.nodes.len()).unwrap_or(u32::MAX))
            .filter(move |&id| bit_set(&self.kept, id))
            .map(move |id| {
                while self.copies.get(c).is_some_and(|&(main, _, _)| main < id) {
                    c += 1;
                }
                let copy = self
                    .copies
                    .get(c)
                    .filter(|&&(main, _, _)| main == id)
                    .and_then(|&(_, copy, name)| {
                        self.delta
                            .and_then(|d| d.look(copy))
                            .map(|look| (look, name))
                    });
                Item::Main { id, copy }
            });
        // A main item placed (moved since) holds what its copy holds now.
        let placed = self.placed.iter().filter_map(move |p| {
            self.delta
                .and_then(|d| d.look_now(p.id))
                .map(|look| Item::Placed(p, look))
        });
        main.chain(placed)
    }

    /// Item `item`'s node in the new index.
    fn node_of(&self, item: &Item<'_>) -> Node {
        match item {
            Item::Main { id, copy } => {
                let node = self.index.nodes[*id as usize];
                let parent = match node.parent() {
                    NO_PARENT => NO_PARENT,
                    parent => self.new_id(parent),
                };
                let name = match copy {
                    Some((_, name)) if *name != NO_NAME => self.name_at[*name as usize],
                    _ => self.pool_at(node.name),
                };
                let flags = self
                    .index
                    .merged_flags(*id, copy.as_ref().map(|(look, _)| look));
                Node::new(parent, name, flags)
            }
            Item::Placed(placed, _) => Node::new(
                placed.parent,
                self.name_at[placed.name as usize],
                placed.flags,
            ),
        }
    }

    /// Item `item`'s size, time and attribute byte.
    fn values_of(&self, item: &Item<'_>) -> (u64, u32, u8) {
        match item {
            Item::Main {
                copy: Some((look, _)),
                ..
            }
            | Item::Placed(_, look) => (look.size, look.mtime, look.attrs),
            Item::Main { id, copy: None } => {
                let i = *id as usize;
                (
                    self.index.size(i),
                    self.index.mtimes.get(i).copied().unwrap_or(0),
                    self.index.attrs.get(i).copied().unwrap_or(0),
                )
            }
        }
    }

    /// Writes the new index as a saved file ([`Index::write_to`]'s format): its header, the name
    /// pool (the old one's entries still used, then the new names), then each column in one pass
    /// over the items, [`PIECE`] bytes at a time. Writes [`Self::file_len`] bytes; an error of
    /// kind `Interrupted` once `cancel` is set.
    pub fn write_to(&self, w: &mut impl Write, cancel: &AtomicBool) -> io::Result<()> {
        let mut w = Counting::new(w);
        let head = self.head();
        head.put(&mut w)?;
        let pool: &str = &self.index.names;
        match &self.pool {
            Pool::Kept => w.put(pool.as_bytes())?,
            Pool::Anew { used, .. } => {
                // Runs of entries still used, each in one write.
                let mut run = 0..0;
                let mut at = 0;
                while at < pool.len() {
                    let Some((_, next)) = entry_name(pool, at) else {
                        break;
                    };
                    if bit_set(used, u32::try_from(at / 4).unwrap_or(u32::MAX)) {
                        if run.end != at || run.len() >= PIECE {
                            w.put(&pool.as_bytes()[run.clone()])?;
                            run = at..at;
                        }
                        run.end = next;
                    }
                    at = next;
                }
                w.put(&pool.as_bytes()[run])?;
            }
        }
        w.put(self.tail.as_bytes())?;
        w.align()?;
        let stop = || -> io::Result<()> {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        };
        let mut buf = Vec::with_capacity(PIECE);
        stop()?;
        w.column(&mut buf, self.items().map(|item| self.node_of(&item)))?;
        stop()?;
        // The big sizes, as few as there are files of 4 GiB and more.
        let mut bigs: Vec<(u32, u64)> = Vec::with_capacity(self.big_count);
        let sizes = self.items().enumerate().map(|(new, item)| {
            let size = self.values_of(&item).0;
            if is_big(size) {
                bigs.push((u32::try_from(new).unwrap_or(u32::MAX), size));
                SIZE_BIG
            } else {
                u32::try_from(size).unwrap_or(SIZE_BIG)
            }
        });
        w.column(&mut buf, sizes)?;
        stop()?;
        w.column(&mut buf, self.items().map(|item| self.values_of(&item).1))?;
        w.column(&mut buf, bigs.iter().map(|&(id, _)| id))?;
        w.column(&mut buf, bigs.iter().map(|&(_, size)| size))?;
        let (start, marks): (usize, &[u32]) = match &self.pool {
            Pool::Kept => (pool.len(), &self.index.name_marks[..]),
            Pool::Anew { len, marks, .. } => (*len, marks.as_slice()),
        };
        let tail_marks = self
            .tail_marks
            .iter()
            .map(|&at| u32::try_from(start + at as usize).unwrap_or(u32::MAX));
        w.column(&mut buf, marks.iter().copied().chain(tail_marks))?;
        stop()?;
        w.column(&mut buf, self.items().map(|item| self.values_of(&item).2))?;
        w.column(&mut buf, self.skipped.iter().map(|(id, _)| *id))?;
        w.column(&mut buf, self.skipped.iter().flat_map(|(_, words)| *words))?;
        put_extensions(&mut w, &self.extensions)?;
        if w.written() != head.file_len(&self.extensions) {
            return Err(io::Error::other(
                "merged index of another length than planned",
            ));
        }
        Ok(())
    }

    /// The new index in memory of its own (anonymous, as much as the file would take), read as
    /// a saved file: what [`Index::merged`] gives, and what a merge that can't be saved installs.
    pub fn in_memory(&self, cancel: &AtomicBool) -> io::Result<Index> {
        let mut map = memmap2::MmapMut::map_anon(self.file_len())?;
        let mut out: &mut [u8] = &mut map[..];
        self.write_to(&mut out, cancel)?;
        let map = map.make_read_only()?;
        Index::from_map(Arc::new(map), |_| {})
    }
}

#[cfg(test)]
impl Index {
    /// The merge as it was before it wrote as it went: the whole new index made in memory.
    /// Kept to check [`Self::merge_plan`] against.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the index, then one over the delta"
    )]
    pub(super) fn merged_in_memory(
        &self,
        delta: Option<&Delta>,
        gone: Option<&[u64]>,
        rules: &BuildRules,
    ) -> Option<Merged> {
        let was_gone = |id: u32| match gone {
            Some(bits) => bit_set(bits, id),
            None => self.is_gone(id),
        };
        let added = delta.map_or(0, Delta::live_len);
        let dead = self.pool_waste();
        let anew = dead * CHANGE_PART >= self.names.len().max(1);
        let mut out = Self {
            roots: self.roots.clone(),
            built_at: self.built_at + 1,
            cursors: self.cursors.clone(),
            skipped_build_dirs: rules.skip_build_dirs,
            excluded_hash: rules.fingerprint(),
            extensions: self.extensions.clone(),
            names: Names::Owned(String::with_capacity(
                self.names.len().saturating_sub(if anew { dead } else { 0 }) + added * 16,
            )),
            ..Self::default()
        };
        if anew {
            out.dedup = Some(hashbrown::HashTable::with_capacity(self.name_count));
        } else {
            out.names.push_str(&self.names);
            out.name_marks = Column::Owned(self.name_marks.to_vec());
            out.name_count = self.name_count;
        }
        let mut new_id = vec![NO_PARENT; self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            let id = u32::try_from(i).ok()?;
            let copy = delta.and_then(|d| d.replacement(id).and_then(|c| d.look(c)));
            if copy.is_none() && was_gone(id) {
                continue;
            }
            let name = self.name(node);
            let parent = if node.parent() == NO_PARENT {
                NO_PARENT
            } else {
                let parent = new_id[node.parent() as usize];
                if parent == NO_PARENT {
                    continue;
                }
                parent
            };
            let (size, mtime, attrs) = match &copy {
                Some(copy) => (copy.size, copy.mtime, copy.attrs),
                None => (self.size(i), self.mtimes[i], self.attrs[i]),
            };
            let flags = self.merged_flags(id, copy.as_ref());
            let renamed = copy.as_ref().map(|c| c.name).filter(|now| *now != name);
            let new = if anew {
                out.push_item(parent, renamed.unwrap_or(name), flags, size, mtime, attrs)?
            } else {
                let name_start = match renamed {
                    Some(now) => {
                        let start = u32::try_from(out.names.len()).ok()?;
                        push_name(
                            &mut out.names,
                            &mut out.name_marks,
                            &mut out.name_count,
                            now,
                        );
                        start
                    }
                    None => node.name,
                };
                let new = u32::try_from(out.nodes.len()).ok()?;
                out.nodes.push(Node::new(parent, name_start, flags));
                out.push_size(new, size);
                out.mtimes.push(mtime);
                out.attrs.push(attrs);
                new
            };
            new_id[i] = new;
        }
        let mut skipped: Vec<(u32, [u64; SKIPPED_WORDS])> = Vec::new();
        let still = |new: u32| {
            out.nodes.get(new as usize).is_some_and(|n| {
                n.flags() & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR | FLAG_PRUNED
            })
        };
        for (k, &id) in self.skipped_ids.iter().enumerate() {
            let new = new_id.get(id as usize).copied().unwrap_or(NO_PARENT);
            if still(new)
                && let Some(words) = self.skipped.get(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)
                && let Ok(words) = <[u64; SKIPPED_WORDS]>::try_from(words)
            {
                skipped.push((new, words));
            }
        }
        for (id, usage) in self.late_rules().left_out {
            let new = new_id.get(id as usize).copied().unwrap_or(NO_PARENT);
            if still(new)
                && let Some(usage) = usage
            {
                skipped.push((new, skipped_words(&usage)));
            }
        }
        skipped.sort_unstable_by_key(|(id, _)| *id);
        skipped.dedup_by_key(|(id, _)| *id);
        for (id, words) in skipped {
            out.skipped_ids.push(id);
            for word in words {
                out.skipped.push(word);
            }
        }
        let mut unplaced = Vec::new();
        if let Some(delta) = delta {
            let base = delta.main_len();
            let mut placed = vec![NO_PARENT; delta.len()];
            for local in 0..u32::try_from(delta.len()).ok()? {
                let id = delta.global(local);
                if !delta.is_there(id) || delta.is_copy(id) {
                    continue;
                }
                let Some(look) = delta.look(id) else {
                    continue;
                };
                let p = delta.parent_of(id);
                let parent = match p.checked_sub(base) {
                    Some(at) => placed.get(at as usize).copied(),
                    None => new_id.get(p as usize).copied(),
                }
                .unwrap_or(NO_PARENT);
                let parent_ok = parent != NO_PARENT
                    && out.nodes[parent as usize].flags() & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK)
                        == FLAG_DIR;
                if !parent_ok {
                    unplaced.push(delta.path_of(id));
                    continue;
                }
                let mut flags = look.flags;
                let entered = || {
                    let entry = crate::entry::Entry::new(
                        look.name,
                        crate::entry::EntryKind::Dir,
                        0,
                        None,
                        attrs_of(look.attrs),
                    );
                    lists_into(&entry)
                        && !rules.skips_folder(
                            &entry.sort_key,
                            || delta.path_of(id),
                            |marks| delta.any_file_in(p, marks),
                        )
                };
                if flags & FLAG_DIR != 0 && flags & FLAG_LINK == 0 && !entered() {
                    flags |= FLAG_PRUNED;
                }
                let Some(new) =
                    out.push_item(parent, look.name, flags, look.size, look.mtime, look.attrs)
                else {
                    unplaced.push(delta.path_of(id));
                    continue;
                };
                placed[local as usize] = new;
            }
        }
        out.dedup = None;
        Some(Merged {
            index: out,
            unplaced,
        })
    }

    /// Bytes of the name pool that no item uses any more (removed since, or taken out).
    fn pool_waste(&self) -> usize {
        let pool: &str = &self.names;
        let mut used = vec![0u64; (pool.len() / 4 + 1).div_ceil(64)];
        for (i, node) in self.nodes.iter().enumerate() {
            if self.is_gone(u32::try_from(i).unwrap_or(NO_PARENT)) {
                continue;
            }
            let slot = node.name as usize / 4;
            if let Some(word) = used.get_mut(slot / 64) {
                *word |= 1 << (slot % 64);
            }
        }
        let mut dead = 0;
        let mut at = 0;
        while at < pool.len() {
            let Some((_, next)) = entry_name(pool, at) else {
                break;
            };
            let slot = at / 4;
            if used
                .get(slot / 64)
                .is_none_or(|word| word & (1 << (slot % 64)) == 0)
            {
                dead += next - at;
            }
            at = next;
        }
        dead
    }
}

/// Index flags for a stat result; the link mark carries over from `old`, and so does the pruned
/// mark of a folder that stays one. A file's cloud mark comes from the stat.
pub(super) const fn seen_flags(seen: &Seen, old: u8) -> u8 {
    let mut flags = old & FLAG_LINK;
    if seen.is_dir {
        flags |= FLAG_DIR;
        if old & FLAG_DIR != 0 {
            flags |= old & FLAG_PRUNED;
        }
    } else if seen.cloud && old & FLAG_LINK == 0 {
        flags |= FLAG_CLOUD;
    }
    if seen.hidden {
        flags |= FLAG_HIDDEN;
    }
    flags
}
