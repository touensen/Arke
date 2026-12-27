// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The changes since the saved index was built, as an index of their own ([`Delta`]): the same
//! columns as the saved one (nodes, sizes, times, attributes, a name pool with each name once),
//! so a search scans it with the same code, at the same cost per item, and about 50 bytes an
//! item instead of a path-keyed record's 200 to 300.
//!
//! Its items have ids of their own; their parents are global: below the main index's length an
//! item of the main index, from it on one of the delta's. An item of the main index that changed
//! is taken out of it (a bit, [`Index::forget_one`]) and copied here; its children stay where
//! they are, under its main id, which stays the folder's id for everything recorded inside it.
//! An item of the delta that changes again is changed in place, so a folder keeps its id too.
//!
//! Readers hold an `Arc<Delta>`; the one thread that records changes takes it with
//! [`Arc::make_mut`], which changes it in place unless a search holds it at that moment, and
//! copies it then.
//!
//! A folder renamed or moved ([`Delta::rename`]) keeps its id, and so everything below it stays
//! as it is: a main folder gets a copy under its new name in its new folder (one of the delta's
//! moves in place). Such a main item is [`Delta::is_moved`]: its old folder's children leave it
//! out, its new folder's take it in (`Delta::members`), and a path through it goes by its copy
//! ([`Delta::path_of`]). What is below it is found by name under its id as before, so a search,
//! the sizes and the items under a folder see the whole subtree in its new place at no cost.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::merge::seen_flags;
use super::search::{Search, SearchResult};
use super::storage::name_entry;
use super::{
    FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_PRUNED, Index, IndexHit, NO_PARENT, Seen,
    eq_ignore_case, is_cloud_file, is_indexable, name_hash, rel_components,
};

/// Each delta made anew (for an installed index, or compacted) gets the next one: its local ids
/// mean something else than the last one's.
static EPOCHS: AtomicU64 = AtomicU64::new(1);

/// Folders a path goes up through at most. A folder is never moved into itself
/// ([`Delta::rename`]), so a path always ends at its root; this only bounds a damaged log.
pub(super) const PATH_DEPTH_MAX: usize = 4096;

/// What an item holds now, the main index's or the delta's ([`Delta::look`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look<'a> {
    /// Its name.
    pub name: &'a str,
    /// Index flags (folder, hidden, link, pruned or cloud).
    pub flags: u8,
    /// Size in bytes (0 for a folder).
    pub size: u64,
    /// Modified time in Unix seconds, 0 if unknown.
    pub mtime: u32,
    /// The attribute byte the index keeps.
    pub attrs: u8,
}

impl Look<'_> {
    /// What a stat that saw this would have given.
    pub fn seen(&self) -> Seen {
        Seen {
            is_dir: self.flags & FLAG_DIR != 0,
            hidden: self.flags & FLAG_HIDDEN != 0,
            cloud: is_cloud_file(self.flags),
            attrs: self.attrs,
            size: self.size,
            modified: u64::from(self.mtime),
        }
    }

    /// A folder the index goes into by what it is (not a link, not left out).
    pub(super) const fn is_plain_folder(&self) -> bool {
        self.flags & (FLAG_DIR | FLAG_LINK | FLAG_PRUNED) == FLAG_DIR
    }
}

/// What [`Delta::record`] did: for a log of the changes, what replays it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// [`Delta::put`] with these (and the stat it was given).
    Put {
        /// The folder (a global id).
        parent: u32,
        /// The item's name.
        name: String,
        /// The main item it took the place of.
        replaces: Option<u32>,
    },
    /// [`Delta::remove`] of this id.
    Removed(u32),
    /// [`Delta::rename`] with these (and the stat it was given).
    Moved {
        /// The item moved, as [`Delta::find`] gives it (a main id, or a global one of the delta).
        id: u32,
        /// Its folder now (a global id).
        parent: u32,
        /// Its name now.
        name: String,
    },
    /// Nothing changed: gone already, not under a root, inside a folder the index doesn't go
    /// into, or a name it can't keep.
    Nothing,
    /// Its folder is in neither the index nor the delta: record that first.
    NoFolder,
}

/// The changes since the main index was built (see the module docs).
#[derive(Debug)]
pub struct Delta {
    /// The items: an index of their own whose `base` is the main index.
    items: Index,
    /// The main index.
    main: Arc<Index>,
    /// Its length: global ids from it on are the delta's (less it).
    len: u32,
    /// Main items changed since the build, each with its copy here (local id).
    replaced: HashMap<u32, u32>,
    /// The other way: each copy's main item (local id to main id).
    copy_of: HashMap<u32, u32>,
    /// Each item by its name in its folder: (the folder's global id, the hash of the lowercase
    /// name) to its local id. One item per name: one that changes again is changed in place.
    by_name: HashMap<(u32, u64), u32>,
    /// The items recorded in each folder (by its global id), local ids.
    kids: HashMap<u32, Vec<u32>>,
    /// Main items taken out with what is below them since the build, in order: what a log
    /// written anew says was removed ([`Self::removed_main`]).
    removed_main: Vec<u32>,
    /// Main items renamed or moved since the build ([`Self::is_moved`]): their copy is in
    /// another folder, or under another name, than they were built with.
    moved: HashSet<u32>,
    /// An item is in a folder of the delta recorded after it (moved there in place): a pass in
    /// id order no longer meets a folder before what it holds.
    disordered: bool,
    /// Which delta this is ([`Self::version`]).
    epoch: u64,
    /// Items changed in place that a search narrowing within earlier matches may have left out
    /// (taken out and back again, renamed).
    renewed: u64,
}

impl Delta {
    /// An empty delta over `main`, which must have its children table
    /// ([`Index::index_children`]) for removals to reach what is below a folder and for paths
    /// to be found.
    pub fn new(main: Arc<Index>) -> Self {
        let len = u32::try_from(main.len()).unwrap_or(u32::MAX);
        Self {
            items: Index {
                roots: main.roots.clone(),
                built_at: main.built_at,
                dedup: Some(hashbrown::HashTable::new()),
                base: Some((Arc::clone(&main), len)),
                ..Index::default()
            },
            main,
            len,
            replaced: HashMap::new(),
            copy_of: HashMap::new(),
            by_name: HashMap::new(),
            kids: HashMap::new(),
            removed_main: Vec::new(),
            moved: HashSet::new(),
            disordered: false,
            epoch: EPOCHS.fetch_add(1, Ordering::Relaxed),
            renewed: 0,
        }
    }

    /// Whether a folder was renamed or moved since the build: paths may then go through a copy
    /// ([`Self::path_of`]), and the delta's items may come after what they hold. Asked before
    /// the work that only moves need, so without them nothing costs more.
    pub fn has_moves(&self) -> bool {
        !self.moved.is_empty() || self.disordered
    }

    /// Whether main item `id` was renamed or moved since the build: its copy, in another folder
    /// or under another name, is where it is now ([`Self::rename`]).
    pub fn is_moved(&self, id: u32) -> bool {
        !self.moved.is_empty() && id < self.len && self.moved.contains(&id)
    }

    /// The main items renamed or moved since the build, in id order.
    pub fn moved_items(&self) -> Vec<u32> {
        let mut out: Vec<u32> = self.moved.iter().copied().collect();
        out.sort_unstable();
        out
    }

    /// Where item `id` (a global id) is now: its folder and its name, a main item moved since
    /// by its copy's.
    fn place_of(&self, id: u32) -> Option<(u32, &str)> {
        let local = match self.local(id) {
            Some(local) => Some(local),
            None if self.is_moved(id) => self.replaced.get(&id).copied(),
            None => None,
        };
        if let Some(local) = local {
            let node = self.items.nodes.get(local as usize)?;
            return Some((node.parent(), self.items.name(node)));
        }
        let node = self.main.nodes.get(id as usize)?;
        Some((node.parent(), self.main.name(node)))
    }

    /// What is in folder `folder` (a global id) now, taken out or not: the main index's
    /// children but those moved elsewhere since, then the items recorded here. A copy of a main
    /// item counts as that item when it was moved here (the main id stays the folder of what is
    /// below it); one changed where it is already counts among the main children.
    pub(super) fn members(&self, folder: u32) -> impl Iterator<Item = u32> + '_ {
        let main: &[u32] = match &self.main.children {
            Some(children) if folder < self.len => children.of_folder(folder),
            _ => &[],
        };
        let recorded = self.kids.get(&folder).into_iter().flatten();
        main.iter()
            .copied()
            .filter(move |&id| !self.is_moved(id))
            .chain(
                recorded.filter_map(move |&local| match self.copy_of.get(&local) {
                    None => Some(self.global(local)),
                    Some(&item) => self.is_moved(item).then_some(item),
                }),
            )
    }

    /// The main index it records the changes of.
    pub const fn main(&self) -> &Arc<Index> {
        &self.main
    }

    /// The main index's length: global ids from it on are the delta's.
    pub const fn main_len(&self) -> u32 {
        self.len
    }

    /// Items recorded (taken out again ones too).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Nothing recorded.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Items recorded and still there.
    pub fn live_len(&self) -> usize {
        self.items.live_len()
    }

    /// Items recorded and taken out again: what [`Self::compacted`] drops.
    pub fn dead_len(&self) -> usize {
        self.len().saturating_sub(self.live_len())
    }

    /// Which delta this is and how often items were changed in place: a search narrowing
    /// within its earlier matches here may do so while both are the same.
    pub const fn version(&self) -> (u64, u64) {
        (self.epoch, self.renewed)
    }

    /// The global id of local item `local`.
    pub const fn global(&self, local: u32) -> u32 {
        self.len + local
    }

    /// The local id of global id `id`, if it is the delta's.
    const fn local(&self, id: u32) -> Option<u32> {
        id.checked_sub(self.len)
    }

    /// The item recorded as `name` (any letter case) in folder `parent` (a global id), if it is
    /// still there: its global id.
    pub fn lookup(&self, parent: u32, name: &str) -> Option<u32> {
        let local = *self
            .by_name
            .get(&(parent, name_hash(&name.to_lowercase())))?;
        (!self.items.is_gone(local)).then(|| self.global(local))
    }

    /// The copy of main item `id`, if it changed since the build: its global id.
    pub fn replacement(&self, id: u32) -> Option<u32> {
        self.replaced
            .get(&id)
            .filter(|&&local| !self.items.is_gone(local))
            .map(|&local| self.global(local))
    }

    /// The main items changed since the build, each with its copy here (a global id), by main
    /// id: what a merge puts in their place ([`Index::merge_plan`]).
    pub fn copies(&self) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = self
            .replaced
            .iter()
            .filter(|&(_, &local)| !self.items.is_gone(local))
            .map(|(&main, &local)| (main, self.global(local)))
            .collect();
        out.sort_unstable_by_key(|&(main, _)| main);
        out
    }

    /// Whether item `id` (global) is a copy of a main item.
    pub fn is_copy(&self, id: u32) -> bool {
        self.local(id)
            .is_some_and(|local| self.copy_of.contains_key(&local))
    }

    /// Whether item `id` (global) is there now: a main item not taken out or changed since, or
    /// a delta item not taken out again.
    pub fn is_there(&self, id: u32) -> bool {
        match self.local(id) {
            Some(local) => !self.items.is_gone(local),
            None => !self.main.is_gone(id) || self.replacement(id).is_some(),
        }
    }

    /// What item `id` (global) holds as recorded: for a main item, as built.
    pub fn look(&self, id: u32) -> Option<Look<'_>> {
        match self.local(id) {
            Some(local) => self.items.look(local),
            None => self.main.look(id),
        }
    }

    /// What item `id` (global) holds now: a main item changed since, its copy's.
    pub fn look_now(&self, id: u32) -> Option<Look<'_>> {
        match self.local(id) {
            Some(local) => self.items.look(local),
            None => self.main.look_now(id, Some(self)),
        }
    }

    /// The folder item `id` (global) is in now (a global id): a main item moved since, its
    /// copy's.
    pub fn parent_of(&self, id: u32) -> u32 {
        self.place_of(id).map_or(NO_PARENT, |(parent, _)| parent)
    }

    /// Whether the index goes into folder `id` (global) now.
    pub fn enters(&self, id: u32) -> bool {
        match self.local(id) {
            Some(local) => {
                !self.items.is_gone(local)
                    && self.items.look(local).is_some_and(|l| l.is_plain_folder())
            }
            None => self.main.goes_into_now(id, Some(self)),
        }
    }

    /// The items recorded in folder `folder` (a global id) that are there and aren't copies
    /// (those stand in their main item's place): global ids.
    pub fn fresh_in(&self, folder: u32) -> impl Iterator<Item = u32> + '_ {
        self.kids
            .get(&folder)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&local| !self.items.is_gone(local) && !self.copy_of.contains_key(&local))
            .map(|local| self.global(local))
    }

    /// Whether folder `folder` (a global id) holds a file whose lowercase name `marks` accepts,
    /// in the main index or here: a build folder is known by its project file beside it.
    pub fn any_file_in(&self, folder: u32, marks: fn(&str) -> bool) -> bool {
        let file = |look: Option<Look<'_>>| {
            look.is_some_and(|l| l.flags & FLAG_DIR == 0 && marks(&l.name.to_lowercase()))
        };
        if folder < self.len
            && let Some(children) = &self.main.children
            && children
                .of_folder(folder)
                .iter()
                .any(|&id| !self.main.is_gone(id) && file(self.main.look(id)))
        {
            return true;
        }
        self.kids.get(&folder).is_some_and(|kids| {
            kids.iter()
                .any(|&local| !self.items.is_gone(local) && file(self.items.look(local)))
        })
    }

    /// Item `name` (any letter case) in folder `folder` (a global id) now: its main id when the
    /// main index has it (changed since or not), else its global id here. Both by a hash of the
    /// case-folded name under the folder: the delta's own table, then the main index's
    /// ([`Index::child_named`], a table for a large folder).
    pub fn child(&self, folder: u32, name: &str) -> Option<u32> {
        if let Some(found) = self.lookup(folder, name) {
            // A copy stands for its main item, whose id stays the folder's.
            let main = self
                .local(found)
                .and_then(|local| self.copy_of.get(&local).copied());
            return Some(main.unwrap_or(found));
        }
        if folder >= self.len {
            return None;
        }
        self.main
            .child_named(folder, name, |id| !self.main.is_gone(id))
    }

    /// The item at `path` (any letter case) now: its main id when the main index has it
    /// (changed since or not), else its global id here. `None` when neither has it.
    pub fn find(&self, path: &Path) -> Option<u32> {
        let (root, rel) = self
            .main
            .roots
            .iter()
            .find_map(|r| rel_components(path, r).map(|rel| (r, rel)))?;
        let mut cur = self.main.root_id(root)?;
        for part in &rel {
            cur = self.child(cur, part)?;
        }
        Some(cur)
    }

    /// What folder `dir` holds now, each item's name as it is now and its id ([`Self::find`]'s
    /// kind); `None` when neither has the folder.
    pub fn names_in(&self, dir: &Path) -> Option<Vec<(String, u32)>> {
        let folder = self.find(dir)?;
        let mut out = Vec::new();
        if folder < self.len
            && let Some(children) = &self.main.children
        {
            for &id in children.of_folder(folder) {
                // One changed since is among the delta's items below, by the name it has now.
                if !self.main.is_gone(id) {
                    out.push((self.main.name(&self.main.nodes[id as usize]).to_owned(), id));
                }
            }
        }
        if let Some(kids) = self.kids.get(&folder) {
            for &local in kids {
                if self.items.is_gone(local) {
                    continue;
                }
                let id = self
                    .copy_of
                    .get(&local)
                    .copied()
                    .unwrap_or_else(|| self.global(local));
                if let Some(look) = self.items.look(local) {
                    out.push((look.name.to_owned(), id));
                }
            }
        }
        Some(out)
    }

    /// Records what a stat saw at `path` (`seen`), or that nothing is there any more (`None`):
    /// its folder found by name ([`Self::find`]), then [`Self::put`] or [`Self::remove`].
    pub fn record(&mut self, path: &Path, seen: Option<&Seen>) -> Recorded {
        let Some(seen) = seen else {
            return match self.find(path) {
                Some(id) => {
                    self.remove(id);
                    Recorded::Removed(id)
                }
                None => Recorded::Nothing,
            };
        };
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Recorded::Nothing;
        };
        let name = name.to_string_lossy();
        let Some(parent) = self.find(dir) else {
            return if self
                .main
                .roots
                .iter()
                .any(|r| rel_components(dir, r).is_some())
            {
                Recorded::NoFolder
            } else {
                Recorded::Nothing
            };
        };
        // Inside a folder the index doesn't go into: what is there isn't kept.
        if !self.enters(parent) {
            return Recorded::Nothing;
        }
        // The main item it is, if the main index has it (changed since the build or not).
        let replaces = self.child(parent, &name).filter(|&id| id < self.len);
        match self.put(parent, &name, seen, replaces) {
            Some(_) => Recorded::Put {
                parent,
                name: name.into_owned(),
                replaces,
            },
            None => Recorded::Nothing,
        }
    }

    /// [`Self::record`], putting in the folders missing on the way to `path` as plain ones
    /// (their own change never came, or was lost): for changes kept as paths, which can't be
    /// stat'ed again.
    pub fn record_filling(&mut self, path: &Path, seen: Option<&Seen>) -> Recorded {
        match self.record(path, seen) {
            // A folder no rule goes into (a snapshot, the recycle bin) isn't made up.
            Recorded::NoFolder if is_indexable(&self.main.roots, path) => {}
            Recorded::NoFolder => return Recorded::Nothing,
            done => return done,
        }
        let folder = Seen {
            is_dir: true,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 0,
            modified: 0,
        };
        // The nearest folder there is, then each one below it.
        let mut missing: Vec<&Path> = Vec::new();
        let mut up = path.parent();
        while let Some(dir) = up {
            if self.find(dir).is_some() {
                break;
            }
            missing.push(dir);
            up = dir.parent();
        }
        if up.is_none() {
            return Recorded::Nothing;
        }
        for dir in missing.into_iter().rev() {
            if !matches!(self.record(dir, Some(&folder)), Recorded::Put { .. }) {
                return Recorded::Nothing;
            }
        }
        self.record(path, seen)
    }

    /// Records changes kept as paths in no particular order (a log of an earlier version): the
    /// last of each path counts, folders come before what they hold ([`Self::record_filling`]),
    /// and removals last. A removal under another spelling than the item's (a rename in letter
    /// case only, kept as the old spelling removed and the new one there) takes nothing out.
    /// Returns how many were put.
    pub fn record_all(
        &mut self,
        changes: impl IntoIterator<Item = (PathBuf, Option<Seen>)>,
    ) -> usize {
        let mut last: HashMap<PathBuf, Option<Seen>> = HashMap::new();
        for (path, seen) in changes {
            last.insert(path, seen);
        }
        let mut there: Vec<(PathBuf, Seen)> = Vec::new();
        let mut gone: Vec<PathBuf> = Vec::new();
        for (path, seen) in last {
            match seen {
                Some(seen) => there.push((path, seen)),
                None => gone.push(path),
            }
        }
        // By components: a folder before what it holds.
        there.sort_by(|a, b| a.0.cmp(&b.0));
        let mut put = 0;
        for (path, seen) in &there {
            if matches!(self.record_filling(path, Some(seen)), Recorded::Put { .. }) {
                put += 1;
            }
        }
        for path in &gone {
            let spelled = path.file_name().map(|n| n.to_string_lossy());
            let exact = self.find(path).is_some_and(|id| {
                self.look_now(id)
                    .is_some_and(|look| spelled.as_deref() == Some(look.name))
            });
            if exact {
                self.record(path, None);
            }
        }
        put
    }

    /// Records `name` in folder `parent` (a global id) as `seen`, in place of main item
    /// `replaces` (changed since the build), which is first taken out of the main index, so a
    /// search in between may miss it but never finds it twice. The item the delta has there by
    /// that name (any letter case) is changed in place instead, taken out or not: a folder
    /// keeps its id, which what is inside it was recorded under. A folder that is a file now
    /// loses what was below it. Its global id; `None` when the index is full or the name too
    /// long.
    pub fn put(
        &mut self,
        parent: u32,
        name: &str,
        seen: &Seen,
        replaces: Option<u32>,
    ) -> Option<u32> {
        let key = (parent, name_hash(&name.to_lowercase()));
        let before = self.by_name.get(&key).copied();
        // Changed again: the copy stands for the same main item.
        let replaces = replaces.or_else(|| before.and_then(|old| self.copy_of.get(&old).copied()));
        // A link or a folder left out stays one while it stays a folder (`seen_flags`).
        let old_flags = match (before, replaces) {
            (Some(old), _) => self.items.nodes.get(old as usize).map(|n| n.flags()),
            (None, Some(id)) => self.main.nodes.get(id as usize).map(|n| n.flags()),
            (None, None) => None,
        };
        let flags = seen_flags(seen, old_flags.unwrap_or(0));
        let mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
        let emptied = old_flags.is_some_and(|f| f & FLAG_DIR != 0) && !seen.is_dir;
        if let Some(id) = replaces {
            self.main.forget_one(id);
            if emptied {
                self.take_out_below(id);
            }
        }
        let local = if let Some(old) = before {
            if emptied {
                self.take_out_below(self.global(old));
            }
            let renamed = self.items.look(old).is_some_and(|look| look.name != name);
            // Back, or under another spelling: a search narrowing within earlier matches may
            // not have it.
            if self.items.put_back(old) || renamed {
                self.renewed += 1;
            }
            self.items
                .set_item(old, name, flags, seen.size, mtime, seen.attrs)?;
            old
        } else {
            let local = self
                .items
                .push_item(parent, name, flags, seen.size, mtime, seen.attrs)?;
            self.items.since.grow(self.items.len());
            self.by_name.insert(key, local);
            self.kids.entry(parent).or_default().push(local);
            local
        };
        if let Some(id) = replaces {
            self.replaced.insert(id, local);
            self.copy_of.insert(local, id);
        }
        Some(self.global(local))
    }

    /// Takes item `id` (a global id) out with everything below it: of the main index its
    /// subtree (and their copies here), and the items recorded here inside any of them. Bits
    /// only, no disk access: what is below a folder is found through the main index's children
    /// table and the delta's own. Returns how many of the delta's items were taken out.
    pub fn remove(&mut self, id: u32) -> usize {
        match self.local(id) {
            // A copy taken out directly: its main item is removed, for a log written anew.
            Some(local) => {
                if let Some(&main) = self.copy_of.get(&local) {
                    self.removed_main.push(main);
                }
            }
            None => self.removed_main.push(id),
        }
        self.take_out_one(id) + self.take_out_below(id)
    }

    /// Takes out everything below folder `id` (a global id), not the folder: what is inside a
    /// folder the rules leave out now. Returns how many of the delta's items were taken out.
    pub fn forget_inside(&mut self, id: u32) -> usize {
        self.take_out_below(id)
    }

    /// Takes item `at` alone out; how many of the delta's items that was (its copy's too).
    fn take_out_one(&self, at: u32) -> usize {
        if let Some(local) = self.local(at) {
            return usize::from(self.items.since.take_out(local));
        }
        self.main.forget_one(at);
        self.replaced
            .get(&at)
            .map_or(0, |&copy| usize::from(self.items.since.take_out(copy)))
    }

    /// Takes everything below `id` out; how many of the delta's items.
    fn take_out_below(&self, id: u32) -> usize {
        let mut stack = Vec::new();
        self.push_below(id, &mut stack);
        let mut taken = 0;
        let mut left = self.walk_bound();
        while let Some(at) = stack.pop() {
            let Some(rest) = left.checked_sub(1) else {
                break;
            };
            left = rest;
            taken += self.take_out_one(at);
            self.push_below(at, &mut stack);
        }
        taken
    }

    /// Items a walk down the folders as they are now ([`Self::members`]) visits at most: each
    /// one once. Moves never put a folder in its own subtree ([`Self::rename`]); the bound only
    /// keeps a damaged log from making such a walk endless while it holds the index.
    pub(super) fn walk_bound(&self) -> usize {
        self.len as usize + self.items.len() + 1
    }

    /// Pushes what is directly in `at` now ([`Self::members`]).
    fn push_below(&self, at: u32, stack: &mut Vec<u32>) {
        stack.extend(self.members(at));
    }

    /// Full path of item `id` (a global id) now: up through its folders as they are now, a main
    /// folder renamed or moved since by its copy. Builds nothing when nothing moved but what the
    /// path is made of.
    pub fn path_of(&self, id: u32) -> PathBuf {
        let mut parts: Vec<&str> = Vec::new();
        let mut cur = id;
        while let Some((parent, name)) = self.place_of(cur) {
            parts.push(name);
            if parent == NO_PARENT || parts.len() > PATH_DEPTH_MAX {
                break;
            }
            cur = parent;
        }
        parts.iter().rev().collect()
    }

    /// Moves item `id` (as [`Self::find`] gives it) to `name` in folder `parent` (a global id),
    /// as `seen`, with everything below it: nothing is listed and nothing below it changes. A
    /// main item gets a copy there, or its copy moves, and stays the folder of what is below it
    /// by its main id; one of the delta's moves in place. What else is there by that name goes.
    /// Its id; `None` when `parent` is it or inside it, or the index is full or the name too
    /// long.
    pub fn rename(&mut self, id: u32, parent: u32, name: &str, seen: &Seen) -> Option<u32> {
        // Never into itself: its path would go round.
        let mut up = parent;
        for _ in 0..=PATH_DEPTH_MAX {
            if up == id {
                return None;
            }
            if up == NO_PARENT {
                break;
            }
            up = self.parent_of(up);
        }
        if up != NO_PARENT {
            return None;
        }
        if let Some(other) = self.child(parent, name).filter(|&other| other != id) {
            self.remove(other);
        }
        let mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
        let copy = self.local(id).or_else(|| self.replaced.get(&id).copied());
        if let Some(local) = copy {
            let old = self.items.nodes.get(local as usize)?.flags();
            if self.local(parent).is_some_and(|p| p > local) {
                self.disordered = true;
            }
            self.relocate(local, parent, name);
            self.items.set_item(
                local,
                name,
                seen_flags(seen, old),
                seen.size,
                mtime,
                seen.attrs,
            )?;
        } else {
            let old = self.main.nodes.get(id as usize)?.flags();
            let local = self.items.push_item(
                parent,
                name,
                seen_flags(seen, old),
                seen.size,
                mtime,
                seen.attrs,
            )?;
            // Taken out after the copy is in: a search in between may miss it, never finds it
            // twice.
            self.main.forget_one(id);
            self.items.since.grow(self.items.len());
            self.by_name
                .insert((parent, name_hash(&name.to_lowercase())), local);
            self.kids.entry(parent).or_default().push(local);
            self.replaced.insert(id, local);
            self.copy_of.insert(local, id);
        }
        if id < self.len {
            self.note_moved(id, parent, name);
        }
        // Another name: a search narrowing within earlier matches may not have it.
        self.renewed += 1;
        Some(id)
    }

    /// Records that the folder at `from` is at `to` now, as `seen` ([`Self::rename`]): moved by
    /// its id with everything below it. [`Recorded::Nothing`] when it can't be moved so: nothing
    /// at `from`, not a folder there or here, `to`'s folder not there or not gone into, or `to`
    /// inside it. The caller records both paths as plain changes then.
    pub fn record_move(&mut self, from: &Path, to: &Path, seen: &Seen) -> Recorded {
        let Some(id) = self.find(from) else {
            return Recorded::Nothing;
        };
        if !seen.is_dir || self.look_now(id).is_none_or(|l| l.flags & FLAG_DIR == 0) {
            return Recorded::Nothing;
        }
        let (Some(dir), Some(name)) = (to.parent(), to.file_name()) else {
            return Recorded::Nothing;
        };
        let name = name.to_string_lossy();
        let Some(parent) = self.find(dir).filter(|&p| self.enters(p)) else {
            return Recorded::Nothing;
        };
        match self.rename(id, parent, &name, seen) {
            Some(_) => Recorded::Moved {
                id,
                parent,
                name: name.into_owned(),
            },
            None => Recorded::Nothing,
        }
    }

    /// Puts item `local` of the delta in folder `parent` (a global id) under `name`: its place
    /// among its folder's items and by name (its values are the caller's).
    fn relocate(&mut self, local: u32, parent: u32, name: &str) {
        let Some(&node) = self.items.nodes.get(local as usize) else {
            return;
        };
        let from = node.parent();
        let old = (from, name_hash(&self.items.name(&node).to_lowercase()));
        if self.by_name.get(&old) == Some(&local) {
            self.by_name.remove(&old);
        }
        if from != parent {
            if let Some(kids) = self.kids.get_mut(&from) {
                kids.retain(|&k| k != local);
            }
            self.kids.entry(parent).or_default().push(local);
            self.items.set_parent(local, parent);
        }
        self.by_name
            .insert((parent, name_hash(&name.to_lowercase())), local);
    }

    /// Notes whether main item `main`, whose copy is `name` in folder `parent`, is where it was
    /// built (any letter case) or moved ([`Self::is_moved`]).
    fn note_moved(&mut self, main: u32, parent: u32, name: &str) {
        let home = self
            .main
            .nodes
            .get(main as usize)
            .is_some_and(|n| n.parent() == parent && eq_ignore_case(self.main.name(n), name));
        if home {
            self.moved.remove(&main);
        } else {
            self.moved.insert(main);
        }
    }

    /// A query over the items recorded, by the same scan as the main index's (items taken out
    /// skipped); ids in [`SearchResult::matched`] are local. Paths as they are now
    /// ([`Self::path_of`]).
    pub fn search(&self, s: &Search) -> SearchResult {
        self.items.search_with(s, Some(self))
    }

    /// The same changes without the items taken out again (a temporary file made and deleted
    /// leaves one behind): a new delta, whose local ids are others ([`Self::version`]). One pass
    /// over the items; a parent always comes before what is in it.
    #[must_use]
    pub fn compacted(&self) -> Self {
        const UNKNOWN: u8 = 0;
        const STAYS: u8 = 1;
        const GOES: u8 = 2;
        let count = self.items.len();
        // Which items stay: there, in a folder that stays. A folder moved since may come after
        // what it holds now, so each one's folders are looked up, once each.
        let mut verdict = vec![UNKNOWN; count];
        let mut chain: Vec<usize> = Vec::new();
        for local in 0..count {
            chain.clear();
            let mut at = local;
            let stays = loop {
                match verdict[at] {
                    STAYS => break true,
                    GOES => break false,
                    _ => {}
                }
                if self.items.is_gone(u32::try_from(at).unwrap_or(u32::MAX)) || chain.len() > count
                {
                    break false;
                }
                chain.push(at);
                let parent = self.items.nodes[at].parent();
                match self.local(parent) {
                    Some(p) if (p as usize) < count => at = p as usize,
                    Some(_) => break false,
                    None => break parent != NO_PARENT,
                }
            };
            for &c in &chain {
                verdict[c] = if stays { STAYS } else { GOES };
            }
            if verdict[local] == UNKNOWN {
                verdict[local] = GOES;
            }
        }
        // Their ids in the new delta, in the same order.
        let mut new_local = vec![NO_PARENT; count];
        let mut next = 0u32;
        for (local, v) in verdict.iter().enumerate() {
            if *v == STAYS {
                new_local[local] = next;
                next += 1;
            }
        }
        let mut out = Self::new(Arc::clone(&self.main));
        for local in 0..u32::try_from(count).unwrap_or(u32::MAX) {
            if verdict[local as usize] != STAYS {
                continue;
            }
            let Some(look) = self.items.look(local) else {
                continue;
            };
            let parent = self.items.nodes[local as usize].parent();
            let parent = match self.local(parent) {
                Some(p) => out.global(new_local[p as usize]),
                None => parent,
            };
            out.push_raw(parent, &look, self.copy_of.get(&local).copied());
        }
        out.removed_main.clone_from(&self.removed_main);
        out
    }

    /// Adds an item as it is (`look`), a copy of main item `copy_of` when given (which is taken
    /// out of the main index): for a delta made again ([`Self::compacted`], a log read back).
    /// Its global id.
    pub fn push_raw(&mut self, parent: u32, look: &Look<'_>, copy_of: Option<u32>) -> Option<u32> {
        let local = self.items.push_item(
            parent, look.name, look.flags, look.size, look.mtime, look.attrs,
        )?;
        // In a folder recorded after it: one moved in place, as it was recorded.
        if self.local(parent).is_some_and(|p| p > local) {
            self.disordered = true;
        }
        self.items.since.grow(self.items.len());
        self.by_name
            .insert((parent, name_hash(&look.name.to_lowercase())), local);
        self.kids.entry(parent).or_default().push(local);
        if let Some(main) = copy_of {
            self.main.forget_one(main);
            self.replaced.insert(main, local);
            self.copy_of.insert(local, main);
            // A copy elsewhere than its main item was built: a move, as it was recorded.
            self.note_moved(main, parent, look.name);
        }
        Some(self.global(local))
    }

    /// Takes item `id` (a global id) out as a log read back says, without what is below it:
    /// that is in the log too.
    pub fn take_out_as_saved(&mut self, id: u32) {
        if let Some(local) = self.local(id) {
            self.items.since.take_out(local);
        }
    }

    /// Takes main item `id` and its subtree out as a log read back says (removed since the
    /// build; what the delta had inside is in the log as it was).
    pub fn removed_as_saved(&mut self, id: u32) {
        if id < self.len {
            // What it holds now: a folder moved out of it since stays (the log's items, read
            // before, made it one).
            self.main.forget_one(id);
            self.main.forget_below_now(id, Some(&*self));
            self.removed_main.push(id);
        }
    }

    /// Each item recorded, in id order, for a log written anew: its folder (a global id), what
    /// it holds, the main item it is a copy of, and whether it was taken out again.
    pub fn each_item(&self, mut f: impl FnMut(u32, &Look<'_>, Option<u32>, bool)) {
        for local in 0..u32::try_from(self.items.len()).unwrap_or(u32::MAX) {
            let Some(look) = self.items.look(local) else {
                continue;
            };
            let parent = self.items.nodes[local as usize].parent();
            f(
                parent,
                &look,
                self.copy_of.get(&local).copied(),
                self.items.is_gone(local),
            );
        }
    }

    /// Removals of main items recorded (about how many [`Self::removed_main`] gives).
    pub const fn removed_len(&self) -> usize {
        self.removed_main.len()
    }

    /// The main items removed since the build with what was below them, each once.
    pub fn removed_main(&self) -> Vec<u32> {
        let mut seen = HashSet::new();
        self.removed_main
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect()
    }

    /// The folders changes were recorded in, and the folders recorded themselves: an
    /// incremental rewalk lists these again whatever their times say (the times came from
    /// separate looks at the server and may not match a listing's).
    pub fn folders_touched(&self) -> Vec<PathBuf> {
        let mut folders: HashSet<u32> = HashSet::new();
        for local in 0..u32::try_from(self.items.len()).unwrap_or(u32::MAX) {
            let node = self.items.nodes[local as usize];
            folders.insert(node.parent());
            if node.flags() & FLAG_DIR != 0 && !self.items.is_gone(local) {
                folders.insert(self.global(local));
            }
        }
        // Main items removed or moved since: the folder they were in.
        for &id in self.removed_main.iter().chain(&self.moved) {
            if let Some(node) = self.main.nodes.get(id as usize) {
                folders.insert(node.parent());
            }
        }
        folders.remove(&NO_PARENT);
        folders.into_iter().map(|id| self.path_of(id)).collect()
    }

    /// The changes below `roots` as paths (`None`: removed), removals first, then what is
    /// there now with folders before what they hold: what a new index that took those roots
    /// over from the old one as they were records again.
    pub fn changes_below(&self, roots: &[PathBuf]) -> Vec<(PathBuf, Option<Seen>)> {
        if roots.is_empty() {
            return Vec::new();
        }
        let within = |path: &Path| roots.iter().any(|r| rel_components(path, r).is_some());
        let mut out = Vec::new();
        for id in self.removed_main() {
            let path = self.main.path_of(id);
            if within(&path) {
                out.push((path, None));
            }
        }
        // A main folder moved since: gone from where it was built, and what it holds as built
        // there where it is now (its copy and the delta's items inside come below).
        let mut below: Vec<(PathBuf, Option<Seen>)> = Vec::new();
        for id in self.moved_items() {
            if !self.is_there(id) {
                continue;
            }
            let old = self.main.path_of(id);
            if within(&old) {
                out.push((old, None));
            }
            let mut stack = vec![id];
            while let Some(at) = stack.pop() {
                for child in self.members(at) {
                    // The delta's own items (moved ones included) come with the others.
                    if child >= self.len || self.is_moved(child) {
                        continue;
                    }
                    if !self.main.is_gone(child)
                        && let Some(look) = self.main.look(child)
                    {
                        let path = self.path_of(child);
                        if within(&path) {
                            below.push((path, Some(look.seen())));
                        }
                    }
                    if self.is_there(child) {
                        stack.push(child);
                    }
                }
            }
        }
        out.append(&mut below);
        for local in 0..u32::try_from(self.items.len()).unwrap_or(u32::MAX) {
            if self.items.is_gone(local) {
                continue;
            }
            let path = self.path_of(self.global(local));
            if within(&path)
                && let Some(look) = self.items.look(local)
            {
                out.push((path, Some(look.seen())));
            }
        }
        out
    }

    /// Bytes it holds: its columns and name pool, and its lookup tables (about).
    pub fn heap_bytes(&self) -> usize {
        self.items.heap_bytes()
            + self
                .items
                .dedup
                .as_ref()
                .map_or(0, |d| d.capacity() * size_of::<u32>())
            + (self.replaced.len() + self.copy_of.len()) * 16
            + self.by_name.len() * 24
            + self.kids.values().map(|k| 32 + k.len() * 4).sum::<usize>()
            + self.removed_main.len() * 4
            + self.moved.len() * 8
    }

    /// Bytes of its name pool.
    pub fn name_bytes(&self) -> usize {
        self.items.name_bytes()
    }
}

impl Clone for Delta {
    /// A copy to change while a search holds this one ([`Arc::make_mut`]): its columns, which
    /// items were taken out, and its lookup tables, its name pool's dedup table made again.
    fn clone(&self) -> Self {
        let mut items = self.items.snapshot();
        let mut dedup = hashbrown::HashTable::with_capacity(items.len());
        {
            let names: &str = &items.names;
            let nodes = &*items.nodes;
            let name_of = |id: u32| name_entry(names, nodes[id as usize].name).unwrap_or("");
            for (i, node) in nodes.iter().enumerate() {
                let Ok(id) = u32::try_from(i) else {
                    break;
                };
                let name = name_entry(names, node.name).unwrap_or("");
                let hash = name_hash(name);
                if dedup.find(hash, |&other| name_of(other) == name).is_none() {
                    dedup.insert_unique(hash, id, |&other| name_hash(name_of(other)));
                }
            }
        }
        items.dedup = Some(dedup);
        items.since.grow(items.len());
        for local in 0..u32::try_from(items.len()).unwrap_or(u32::MAX) {
            if self.items.is_gone(local) {
                items.since.take_out(local);
            }
        }
        Self {
            items,
            main: Arc::clone(&self.main),
            len: self.len,
            replaced: self.replaced.clone(),
            copy_of: self.copy_of.clone(),
            by_name: self.by_name.clone(),
            kids: self.kids.clone(),
            removed_main: self.removed_main.clone(),
            moved: self.moved.clone(),
            disordered: self.disordered,
            epoch: self.epoch,
            renewed: self.renewed,
        }
    }
}

impl Index {
    /// What item `id` holds as recorded here.
    pub(super) fn look(&self, id: u32) -> Option<Look<'_>> {
        let i = id as usize;
        let node = self.nodes.get(i)?;
        Some(Look {
            name: self.name(node),
            flags: node.flags(),
            size: self.size(i),
            mtime: self.mtimes.get(i).copied().unwrap_or(0),
            attrs: self.attrs.get(i).copied().unwrap_or(0),
        })
    }

    /// What item `id` holds now with `delta`'s changes: its own values, its copy's when it
    /// changed since the build, `None` when it is gone.
    pub(super) fn look_now<'a>(&'a self, id: u32, delta: Option<&'a Delta>) -> Option<Look<'a>> {
        if !self.is_gone(id) {
            return self.look(id);
        }
        let delta = delta?;
        delta.replacement(id).and_then(|copy| delta.look(copy))
    }

    /// Whether item `id` is there with `delta`'s changes: not taken out, or changed since the
    /// build.
    pub(super) fn is_there(&self, id: u32, delta: Option<&Delta>) -> bool {
        !self.is_gone(id) || delta.is_some_and(|d| d.replacement(id).is_some())
    }
}

/// The hits of the main index and of its delta as one list, best first, at most `limit`: each
/// list comes sorted by score, and at equal scores the main index's keep their place ahead (as
/// the changes recorded before them were merged in).
pub fn merge_hits(main: Vec<IndexHit>, delta: Vec<IndexHit>, limit: usize) -> Vec<IndexHit> {
    let mut all = main;
    all.extend(delta);
    // Stable: equal scores keep their order.
    all.sort_by_key(|hit| Reverse(hit.score));
    all.truncate(limit);
    all
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::index::{FLAG_DIR, NO_PARENT};
    use crate::index_query::{Clock, Query};

    fn seen(size: u64) -> Seen {
        Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size,
            modified: 1_700_000_000,
        }
    }

    /// `C:\Users\me` with `docs\plan.txt` and `report.txt`, installed (children table).
    fn main() -> (Arc<Index>, u32, u32, u32) {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        let users = index.push(root, "Users", FLAG_DIR, 0, 0).unwrap();
        let me = index.push(users, "me", FLAG_DIR, 0, 0).unwrap();
        let docs = index.push(me, "docs", FLAG_DIR, 0, 0).unwrap();
        index.push(docs, "plan.txt", 0, 1, 0).unwrap();
        let report = index.push(me, "report.txt", 0, 1, 0).unwrap();
        index.index_children();
        (Arc::new(index), me, docs, report)
    }

    fn found(index: &Index, delta: &Delta, text: &str) -> Vec<String> {
        let query = Query::parse(text, Clock::default());
        let cancel = AtomicBool::new(false);
        let search = Search {
            query: &query,
            limit: 10,
            show_hidden: true,
            threads: 1,
            within: None,
            collect_matched: false,
            cancel: Some(&cancel),
        };
        // The main index's hits with their paths as the delta says, as the service searches.
        let main = index.search_with(&search, Some(delta)).hits;
        let mine = delta.search(&search).hits;
        merge_hits(main, mine, 10)
            .into_iter()
            .map(|hit| hit.path.display().to_string())
            .collect()
    }

    /// A new item is found by the same scan, with its path going on into the main index, also
    /// by a folder part.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_new_item_is_found_with_its_whole_path() {
        let (main, me, docs, _) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        let id = delta.put(docs, "notes.txt", &seen(5), None).unwrap();
        assert_eq!(id, delta.global(0));
        assert_eq!(
            delta.path_of(id),
            PathBuf::from(r"C:\Users\me\docs\notes.txt")
        );
        assert_eq!(
            found(&main, &delta, "notes"),
            [r"C:\Users\me\docs\notes.txt"]
        );
        assert_eq!(
            found(&main, &delta, r"docs\notes"),
            [r"C:\Users\me\docs\notes.txt"]
        );
        // A folder made since, with an item inside it.
        let made = delta
            .put(
                me,
                "made",
                &Seen {
                    is_dir: true,
                    ..seen(0)
                },
                None,
            )
            .unwrap();
        delta.put(made, "inside.txt", &seen(1), None).unwrap();
        assert_eq!(
            found(&main, &delta, "inside"),
            [r"C:\Users\me\made\inside.txt"]
        );
        assert_eq!(delta.lookup(me, "MADE"), Some(made));
    }

    /// A main item that changed is found once, with what it is now.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_changed_item_is_found_once_as_it_is_now() {
        let (main, me, _, report) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        let copy = delta
            .put(me, "report.txt", &seen(99), Some(report))
            .unwrap();
        assert!(main.is_gone(report));
        assert_eq!(delta.replacement(report), Some(copy));
        assert_eq!(found(&main, &delta, "report"), [r"C:\Users\me\report.txt"]);
        // Changed again: the same copy, changed in place.
        let again = delta.put(me, "report.txt", &seen(100), None).unwrap();
        assert_eq!(again, copy);
        assert_eq!(delta.lookup(me, "report.txt"), Some(again));
        assert_eq!(
            delta.replacement(report),
            Some(again),
            "still the main item's copy"
        );
        assert_eq!(delta.live_len(), 1);
        assert_eq!(delta.look_now(report).map(|l| l.size), Some(100));
        assert_eq!(found(&main, &delta, "report"), [r"C:\Users\me\report.txt"]);
    }

    /// A removed folder takes out its subtree in the main index and what was recorded inside it.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_removed_folder_takes_its_contents_with_it() {
        let (main, _, docs, _) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        delta.put(docs, "notes.txt", &seen(5), None).unwrap();
        delta.remove(docs);
        assert!(found(&main, &delta, "plan").is_empty());
        assert!(found(&main, &delta, "notes").is_empty());
        assert_eq!(delta.live_len(), 0);
        assert!(delta.lookup(docs, "notes.txt").is_none());
    }

    /// Changed while a search holds it, it is copied: the search's stays as it was.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_delta_held_by_a_search_is_copied_to_change() {
        let (main, me, docs, _) = main();
        let mut shared = Arc::new(Delta::new(Arc::clone(&main)));
        Arc::make_mut(&mut shared)
            .put(docs, "first.txt", &seen(1), None)
            .unwrap();
        let held = Arc::clone(&shared);
        let changed = Arc::make_mut(&mut shared);
        let first = changed.lookup(docs, "first.txt").unwrap();
        changed.remove(first);
        changed.put(me, "second.txt", &seen(1), None).unwrap();
        // The same name again shares the pool's entry in the copy too.
        let names = changed.items.name_bytes();
        changed.put(docs, "second.txt", &seen(1), None).unwrap();
        assert_eq!(changed.items.name_bytes(), names);
        assert_eq!(held.live_len(), 1);
        assert_eq!(shared.live_len(), 2);
        assert_eq!(
            found(&main, &held, "first"),
            [r"C:\Users\me\docs\first.txt"]
        );
        assert!(found(&main, &shared, "first").is_empty());
    }

    /// Changes come by path: a folder changed since keeps its main id for what is recorded
    /// inside it, a folder made since keeps its id when it changes again, and a file that was a
    /// folder takes nothing below it along.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn changes_by_path_keep_each_folder_one_id() {
        let (main, me, docs, _) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        let folder = Seen {
            is_dir: true,
            ..seen(0)
        };
        // The folder itself changed (its time), then something inside it.
        assert!(matches!(
            delta.record(Path::new(r"C:\Users\me\docs"), Some(&folder)),
            Recorded::Put { replaces: Some(id), .. } if id == docs
        ));
        assert_eq!(delta.find(Path::new(r"C:\Users\ME\Docs")), Some(docs));
        delta.record(Path::new(r"C:\Users\me\docs\new.txt"), Some(&seen(3)));
        assert_eq!(found(&main, &delta, "new"), [r"C:\Users\me\docs\new.txt"]);
        assert_eq!(found(&main, &delta, "plan"), [r"C:\Users\me\docs\plan.txt"]);
        // A folder made since, changed again: the same id.
        let made = Path::new(r"C:\Users\me\made");
        delta.record(made, Some(&folder));
        let id = delta.find(made).unwrap();
        delta.record(&made.join("in.txt"), Some(&seen(1)));
        delta.record(made, Some(&folder));
        assert_eq!(delta.find(made), Some(id));
        assert_eq!(found(&main, &delta, "in.txt"), [r"C:\Users\me\made\in.txt"]);
        // Inside a folder missing on the way: filled in.
        assert_eq!(
            delta.record(Path::new(r"C:\Users\me\a\b.txt"), Some(&seen(1))),
            Recorded::NoFolder
        );
        delta.record_filling(Path::new(r"C:\Users\me\a\b.txt"), Some(&seen(1)));
        assert_eq!(found(&main, &delta, "b.txt"), [r"C:\Users\me\a\b.txt"]);
        // `docs` is a file now: nothing below it stays.
        delta.record(Path::new(r"C:\Users\me\docs"), Some(&seen(9)));
        assert!(found(&main, &delta, "plan").is_empty());
        assert!(found(&main, &delta, "new").is_empty());
        assert_eq!(delta.find(Path::new(r"C:\Users\me\docs")), Some(docs));
        // Removed by path, and back: in place, so a narrowing search knows to look again.
        let before = delta.version();
        let inside = delta.lookup(id, "in.txt").unwrap();
        assert_eq!(
            delta.record(&made.join("in.txt"), None),
            Recorded::Removed(inside)
        );
        delta.record(&made.join("in.txt"), Some(&seen(2)));
        assert_ne!(delta.version(), before);
        assert_eq!(delta.lookup(me, "made"), Some(id));
    }

    /// A main folder moved into a folder made since, under another name: what it holds (as built
    /// and recorded since) is found, listed and counted there and not where it was, a merge and
    /// a compacted delta keep it there, and it can't be moved into itself.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_moved_folder_takes_what_it_holds_along() {
        let (main, me, docs, _) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        let folder = Seen {
            is_dir: true,
            ..seen(0)
        };
        let archive = delta.put(me, "archive", &folder, None).unwrap();
        delta.put(docs, "notes.txt", &seen(5), None).unwrap();
        assert!(!delta.has_moves());
        assert_eq!(delta.rename(docs, archive, "papers", &folder), Some(docs));
        assert!(delta.is_moved(docs) && delta.has_moves());
        let plan = r"C:\Users\me\archive\papers\plan.txt";
        assert_eq!(found(&main, &delta, "plan"), [plan]);
        assert_eq!(
            found(&main, &delta, "notes"),
            [r"C:\Users\me\archive\papers\notes.txt"]
        );
        assert_eq!(found(&main, &delta, r"papers\plan"), [plan]);
        assert!(found(&main, &delta, r"docs\plan").is_empty());
        assert_eq!(delta.find(Path::new(r"C:\Users\me\docs")), None);
        assert_eq!(
            delta.find(Path::new(r"C:\Users\me\archive\Papers")),
            Some(docs)
        );

        let cancel = AtomicBool::new(false);
        let mut rels = Vec::new();
        main.items_under(
            Path::new(r"C:\Users\me"),
            Some(&delta),
            true,
            &cancel,
            &mut |item| {
                rels.push(item.rel.to_owned());
                std::ops::ControlFlow::Continue(())
            },
        )
        .unwrap();
        rels.sort();
        assert_eq!(
            rels,
            [
                "archive",
                r"archive\papers",
                r"archive\papers\notes.txt",
                r"archive\papers\plan.txt",
                "report.txt"
            ]
        );
        let sizes = main
            .child_dir_sizes(Path::new(r"C:\Users\me"), Some(&delta), &cancel)
            .unwrap();
        assert_eq!(
            sizes
                .iter()
                .map(|s| (s.name.as_str(), s.size.files, s.size.bytes))
                .collect::<Vec<_>>(),
            [("archive", 2, 6)]
        );

        // A merge puts it where it is now, a folder before what it holds.
        let merged = main
            .merged(
                Some(&delta),
                None,
                &crate::index::BuildRules::default(),
                &cancel,
            )
            .unwrap();
        assert!(merged.unplaced.is_empty(), "{:?}", merged.unplaced);
        let index = merged.index;
        for (i, node) in index.nodes.iter().enumerate() {
            assert!(node.parent() == NO_PARENT || (node.parent() as usize) < i);
        }
        let query = Query::parse("plan", Clock::default());
        let hits: Vec<String> = index
            .find(&query, 10, true, 1)
            .into_iter()
            .map(|hit| hit.path.display().to_string())
            .collect();
        assert_eq!(hits, [plan]);
        assert_eq!(found(&main, &delta.compacted(), "notes").len(), 1);
        assert_eq!(found(&main, &delta.compacted(), "plan"), [plan]);

        // Never into itself.
        let papers = delta
            .find(Path::new(r"C:\Users\me\archive\papers"))
            .unwrap();
        assert_eq!(delta.rename(archive, papers, "loop", &folder), None);
        assert_eq!(delta.rename(docs, docs, "self", &folder), None);
    }

    /// Excluding a folder goes by what it holds now: a folder moved out of it before stays, and
    /// its totals count only what is still in it.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn leaving_out_a_folder_goes_by_what_it_holds_now() {
        let (main, me, docs, _) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        let folder = Seen {
            is_dir: true,
            ..seen(0)
        };
        let users = delta.parent_of(me);
        assert_eq!(delta.rename(docs, users, "docs2", &folder), Some(docs));
        let rules = crate::index::BuildRules {
            excluded: vec![PathBuf::from(r"C:\Users\me")],
            ..crate::index::BuildRules::default()
        };
        let aligned = main
            .align_with(
                &crate::index::BuildRules::default(),
                &rules,
                &AtomicBool::new(false),
                Some(&delta),
            )
            .unwrap();
        assert_eq!(aligned.folders_left_out, [PathBuf::from(r"C:\Users\me")]);
        assert!(found(&main, &delta, "report").is_empty());
        assert_eq!(
            found(&main, &delta, "plan"),
            [r"C:\Users\docs2\plan.txt"],
            "moved out before: stays"
        );
        assert_eq!(main.late_usage(me).map(|u| u.files), Some(1));
    }

    /// Compacting drops what was taken out again and keeps the rest as it was.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_compacted_delta_keeps_what_is_there() {
        let (main, me, _, report) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        for i in 0..5 {
            let id = delta.put(me, &format!("~tmp{i}"), &seen(1), None).unwrap();
            delta.remove(id);
        }
        delta.put(me, "report.txt", &seen(7), Some(report)).unwrap();
        let made = delta
            .put(
                me,
                "made",
                &Seen {
                    is_dir: true,
                    ..seen(0)
                },
                None,
            )
            .unwrap();
        delta.put(made, "inside.txt", &seen(1), None).unwrap();
        assert_eq!(delta.dead_len(), 5);
        let compact = delta.compacted();
        assert_eq!(compact.len(), 3);
        assert_eq!(compact.dead_len(), 0);
        assert_ne!(compact.version().0, delta.version().0);
        assert_eq!(
            found(&main, &compact, "inside"),
            [r"C:\Users\me\made\inside.txt"]
        );
        assert_eq!(compact.look_now(report).map(|l| l.size), Some(7));
        assert!(found(&main, &compact, "~tmp").is_empty());
    }
}
