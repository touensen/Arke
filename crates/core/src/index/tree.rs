// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the index holds below a folder: the children table, finding a folder's node, and the
//! items under it with the changes since the build applied.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::RwLock;

use super::{
    ATTR_HIDDEN, ATTR_RECALL_ON_DATA_ACCESS, Delta, FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_PRUNED,
    Index, IndexedTree, ItemSink, Look, NO_PARENT, Node, TreeItem, attrs_of, eq_ignore_case,
    is_cloud_file, is_skipped_dir, name_hash, rel_components, to_system_time,
};
use crate::entry::{Entry, EntryKind};

/// Each folder's children, so a search visits just a folder's subtree instead of going over the
/// whole index (#563). Kept beside an installed index ([`Index::index_children`]), never saved:
/// a `u32` per item, a `u32` per folder that has children, and a bit and a half per item for
/// finding a folder's place.
#[derive(Debug, Default)]
pub(super) struct Children {
    /// A bit per node id: the node has children.
    parents: Vec<u64>,
    /// Folders with children among the ids before each 64 (where `parents` ranks them).
    rank: Vec<u32>,
    /// Where each folder with children has them in `kids`, in id order; one more at the end.
    starts: Vec<u32>,
    /// Every child, folder by folder, each folder's in id order (the order they were listed).
    kids: Vec<u32>,
    /// The roots' nodes.
    pub(super) roots: Vec<u32>,
    /// The large folders' children by case-folded name, each made the first time one of them is
    /// looked up by name ([`Index::child_named`]) and kept as long as the table.
    pub(super) named: RwLock<HashMap<u32, hashbrown::HashTable<u32>>>,
}

/// A folder's children are found by name through a table of their own past this many (made the
/// first time one is looked up, kept with the children table): below it a pass over them costs
/// less than the table would.
const NAMED_FROM: usize = 64;

impl Children {
    /// The table for `nodes` (parents before children): three passes over them.
    fn of(nodes: &[Node]) -> Self {
        let words = nodes.len().div_ceil(64);
        let mut parents = vec![0u64; words];
        let mut roots = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let parent = node.parent() as usize;
            if node.parent() == NO_PARENT {
                roots.push(u32::try_from(i).unwrap_or(NO_PARENT));
            } else if let Some(word) = parents.get_mut(parent / 64) {
                *word |= 1 << (parent % 64);
            }
        }
        let mut rank = Vec::with_capacity(words);
        let mut total = 0u32;
        for word in &parents {
            rank.push(total);
            total += word.count_ones();
        }
        let mut table = Self {
            parents,
            rank,
            starts: Vec::new(),
            kids: Vec::new(),
            roots,
            named: RwLock::default(),
        };
        let folders = total as usize;
        let mut starts = vec![0u32; folders + 1];
        for node in nodes {
            if let Some(slot) = table.slot(node.parent()) {
                starts[slot + 1] += 1;
            }
        }
        for slot in 0..folders {
            starts[slot + 1] += starts[slot];
        }
        let mut next = starts.clone();
        let mut kids = vec![0u32; starts[folders] as usize];
        for (i, node) in nodes.iter().enumerate() {
            if let Some(slot) = table.slot(node.parent()) {
                kids[next[slot] as usize] = u32::try_from(i).unwrap_or(NO_PARENT);
                next[slot] += 1;
            }
        }
        table.starts = starts;
        table.kids = kids;
        table
    }

    /// Where folder `id` is among the folders with children, if it has any.
    fn slot(&self, id: u32) -> Option<usize> {
        let id = id as usize;
        let word = *self.parents.get(id / 64)?;
        let bit = 1u64 << (id % 64);
        (word & bit != 0)
            .then(|| self.rank[id / 64] as usize + (word & (bit - 1)).count_ones() as usize)
    }

    /// The children of node `id` (none for a file or an empty folder).
    pub(super) fn of_folder(&self, id: u32) -> &[u32] {
        let Some(slot) = self.slot(id) else {
            return &[];
        };
        &self.kids[self.starts[slot] as usize..self.starts[slot + 1] as usize]
    }
}

/// What a listing says of an item the index holds as `look`: its kind, and its attributes (the
/// ones the Attributes column shows, Hidden as the index knows it and, for a file, whether it's a
/// cloud placeholder). One place for [`Index::items_under`] and [`Index::entry_of`], so an item
/// kept by its id reads back as it was handed over.
fn listed_as(look: &Look<'_>) -> (EntryKind, u32) {
    let flags = look.flags;
    let is_dir = flags & FLAG_DIR != 0;
    let kind = if flags & FLAG_LINK != 0 {
        EntryKind::Link { is_dir }
    } else if is_dir {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    let mut attributes = attrs_of(look.attrs) & !ATTR_HIDDEN;
    if flags & FLAG_HIDDEN != 0 {
        attributes |= ATTR_HIDDEN;
    }
    if is_cloud_file(flags) && kind == EntryKind::File {
        attributes |= ATTR_RECALL_ON_DATA_ACCESS;
    }
    (kind, attributes)
}

/// What [`Index::items_under`] keeps while it goes over the items below a folder.
struct Below<'a> {
    show_hidden: bool,
    tree: IndexedTree,
    /// The index handed over with each item it holds as it is now ([`TreeItem::kept`]).
    kept: Option<&'a Arc<Index>>,
}

/// What [`Below::visit`] made of a node.
enum Visited {
    /// Handed over, or left out.
    Item,
    /// Handed over, and a folder the index has the contents of: its contents come next.
    Folder,
    /// `found` broke.
    Stop,
}

impl Below<'_> {
    /// Hands an item (`look`: what it holds now), inside the folder at `parent_rel`, to `found`,
    /// or leaves it out (hidden). `enters`: the index goes into it, so its contents come next.
    /// `id`: its id in this index when the index holds it as it is now (not changed since the
    /// build). Leaves its relative path in `rel`.
    fn visit(
        &mut self,
        look: &Look<'_>,
        id: Option<u32>,
        enters: bool,
        parent_rel: &str,
        rel: &mut String,
        found: &mut ItemSink<'_>,
    ) -> Visited {
        rel.clear();
        if !parent_rel.is_empty() {
            rel.push_str(parent_rel);
            rel.push('\\');
        }
        rel.push_str(look.name);
        let hidden = look.flags & FLAG_HIDDEN != 0;
        // What is inside a hidden folder isn't gone into either, as a walk leaves it.
        if hidden && !self.show_hidden {
            return Visited::Item;
        }
        let (kind, attributes) = listed_as(look);
        let mut folder = false;
        if kind == EntryKind::Dir {
            if enters {
                folder = true;
            } else if !is_skipped_dir(&look.name.to_lowercase()) {
                // Not entered by the index (build folders, exclusions, hidden system folders),
                // but a walk would find what's inside.
                self.tree.unindexed.push(rel.clone());
            }
        }
        let item = TreeItem {
            rel: rel.as_str(),
            name: &rel[rel.len() - look.name.len()..],
            kind,
            size: look.size,
            modified: to_system_time(look.mtime),
            attributes,
            kept: self.kept.zip(id),
        };
        if found(&item).is_break() {
            Visited::Stop
        } else if folder {
            Visited::Folder
        } else {
            Visited::Item
        }
    }
}

impl Index {
    /// Builds the table of each folder's children, so [`Self::items_under`] visits just a folder's
    /// subtree and finds the folder without a pass over the whole index. Call it once the index is
    /// complete and before sharing it, on a background thread (the index service does when it
    /// installs one): three passes over the nodes.
    pub fn index_children(&mut self) {
        self.children = Some(Children::of(&self.nodes));
        // A bit per item for what is taken out once installed (1.2 MB for 10 million items).
        self.since = super::gone::Since::sized(self.nodes.len());
    }

    /// Child `name` (any letter case) of folder `folder` that `there` accepts: the first of that
    /// name in the order they were listed, as a pass over the children finds it. Past
    /// [`NAMED_FROM`] children through a table of them by case-folded name, made the first time
    /// and kept with the children table, so a change in a folder of tens of thousands costs a
    /// hash, not a pass over them; what finds an item by its path (the delta, [`Self::locate`],
    /// [`Self::resolve`]) goes through this. `None` without the children table.
    pub(super) fn child_named(
        &self,
        folder: u32,
        name: &str,
        there: impl Fn(u32) -> bool,
    ) -> Option<u32> {
        let children = self.children.as_ref()?;
        let kids = children.of_folder(folder);
        let name_of = |id: u32| self.name(&self.nodes[id as usize]);
        let fits = |id: u32| there(id) && eq_ignore_case(name_of(id), name);
        if kids.len() <= NAMED_FROM {
            return kids.iter().copied().find(|&id| fits(id));
        }
        // Names equal in any letter case have the same case-folded hash; the lowest id is the
        // first listed.
        let hash = name_hash(&name.to_lowercase());
        let pick = |table: &hashbrown::HashTable<u32>| {
            table.iter_hash(hash).copied().filter(|&id| fits(id)).min()
        };
        let named = children.named.read();
        if let Some(table) = named.get(&folder) {
            let found = pick(table);
            drop(named);
            return found;
        }
        drop(named);
        let key_of = |id: u32| name_hash(&name_of(id).to_lowercase());
        let mut table = hashbrown::HashTable::with_capacity(kids.len());
        for &id in kids {
            table.insert_unique(key_of(id), id, |&other| key_of(other));
        }
        let found = pick(&table);
        children.named.write().entry(folder).or_insert(table);
        found
    }

    /// Whether [`Self::index_children`] ran.
    pub const fn has_children(&self) -> bool {
        self.children.is_some()
    }

    /// Everything the index has below `dir`, at any depth, with `delta`'s changes (this index's
    /// delta), handed to `found` one item at a time as they are found (nothing is collected
    /// first): each item's path relative to `dir` and an entry like a listing gives (attributes:
    /// the ones the Attributes column shows, and whether a file is a cloud placeholder). Without
    /// `show_hidden`, hidden items and everything inside hidden folders are left out, as a walk
    /// leaves them. Folders below that the index doesn't enter are listed in
    /// [`IndexedTree::unindexed`]. `None` when the index doesn't have `dir`'s contents (not under
    /// a root, a folder it doesn't enter, gone since the build), before anything is handed over;
    /// also when cancelled or when `found` breaks.
    ///
    /// With the children table ([`Self::index_children`]) only `dir`'s subtree is visited, folder
    /// by folder, the delta's items in each folder after the index's; without it, one pass goes
    /// over every node after `dir`'s, and the delta (which needs the table) isn't looked at.
    pub fn items_under(
        &self,
        dir: &Path,
        delta: Option<&Delta>,
        show_hidden: bool,
        cancel: &AtomicBool,
        found: &mut ItemSink<'_>,
    ) -> Option<IndexedTree> {
        self.items_below(None, dir, delta, show_hidden, cancel, found)
    }

    /// [`Self::items_under`] that hands each item this index holds as it is now with the index
    /// and its id here ([`TreeItem::kept`]): what takes them can keep the index and 4 bytes per
    /// item instead of the items (a search's results, #1912).
    pub fn items_under_kept(
        self: &Arc<Self>,
        dir: &Path,
        delta: Option<&Delta>,
        show_hidden: bool,
        cancel: &AtomicBool,
        found: &mut ItemSink<'_>,
    ) -> Option<IndexedTree> {
        self.items_below(Some(self), dir, delta, show_hidden, cancel, found)
    }

    /// The entry [`Self::items_under`] hands over for item `id` (the name, kind, size, time and
    /// attributes as this index holds them), as [`TreeItem::kept`] promises. `None` past the end.
    pub fn entry_of(&self, id: u32) -> Option<Entry> {
        let look = self.look(id)?;
        let (kind, attributes) = listed_as(&look);
        Some(Entry::new(
            look.name,
            kind,
            look.size,
            to_system_time(look.mtime),
            attributes,
        ))
    }

    /// [`Self::items_under`], with `kept` (this index) handed over with what it holds as it is
    /// now.
    fn items_below(
        &self,
        kept: Option<&Arc<Self>>,
        dir: &Path,
        delta: Option<&Delta>,
        show_hidden: bool,
        cancel: &AtomicBool,
        found: &mut ItemSink<'_>,
    ) -> Option<IndexedTree> {
        let top = self.resolve(dir, delta, cancel)?;
        let mut below = Below {
            show_hidden,
            tree: IndexedTree::default(),
            kept,
        };
        // The current item's relative path, reused so an item costs no allocation of its own.
        let mut rel = String::new();
        if let Some(children) = &self.children {
            // Folders still to go into, with their relative path.
            let mut folders = vec![(top, String::new())];
            let mut visited = 0usize;
            while let Some((folder, folder_rel)) = folders.pop() {
                // The index's items there (changed since the build: as their copy is now), then
                // the delta's new ones and the folders moved in since; a folder of the delta's
                // has only those ([`Delta::members`]).
                let now = delta.map(|d| d.members(folder));
                let built = delta
                    .is_none()
                    .then(|| children.of_folder(folder).iter().copied());
                for child in now.into_iter().flatten().chain(built.into_iter().flatten()) {
                    visited += 1;
                    if visited.is_multiple_of(64 * 1024) && cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let (look, id, enters) = if (child as usize) < self.nodes.len() {
                        let Some(look) = self.look_now(child, delta) else {
                            continue;
                        };
                        // Not changed since the build: what this index holds is how it is now.
                        let id = (!self.is_gone(child)).then_some(child);
                        (look, id, self.goes_into_now(child, delta))
                    } else {
                        let Some(look) = delta
                            .filter(|d| d.is_there(child))
                            .and_then(|d| d.look(child))
                        else {
                            continue;
                        };
                        (look, None, look.is_plain_folder())
                    };
                    match below.visit(&look, id, enters, &folder_rel, &mut rel, found) {
                        Visited::Stop => return None,
                        Visited::Folder => folders.push((child, rel.clone())),
                        Visited::Item => {}
                    }
                }
            }
        } else {
            // Folders inside `dir` that are gone into, with their relative path, and a bit per
            // node id for the cheap "not one of them" (almost every node when `dir` is small).
            let mut folders: HashMap<u32, String> = HashMap::from([(top, String::new())]);
            let mut entered = vec![0u64; self.nodes.len().div_ceil(64)];
            let enter = |entered: &mut [u64], id: u32| {
                let id = id as usize;
                if let Some(word) = entered.get_mut(id / 64) {
                    *word |= 1 << (id % 64);
                }
            };
            enter(&mut entered, top);
            for (i, node) in self.nodes.iter().enumerate().skip(top as usize + 1) {
                if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let parent = node.parent() as usize;
                if entered
                    .get(parent / 64)
                    .is_none_or(|word| word & (1 << (parent % 64)) == 0)
                {
                    continue;
                }
                let Some(parent_rel) = folders.get(&node.parent()) else {
                    continue;
                };
                let id = u32::try_from(i).ok()?;
                // Taken out since the build (removed, or inside a folder left out since).
                let Some(look) = self.look(id).filter(|_| !self.is_gone(id)) else {
                    continue;
                };
                match below.visit(
                    &look,
                    Some(id),
                    self.goes_into(id),
                    parent_rel,
                    &mut rel,
                    found,
                ) {
                    Visited::Stop => return None,
                    Visited::Folder => {
                        folders.insert(id, rel.clone());
                        enter(&mut entered, id);
                    }
                    Visited::Item => {}
                }
            }
        }
        Some(below.tree)
    }

    /// Node of `dir` (any letter case), if the index has its contents (with `delta`'s changes: a
    /// folder changed since the build is there as its copy). With the children table it goes
    /// down from the root by name; without, one pass over the nodes up to `dir`'s.
    pub(super) fn resolve(
        &self,
        dir: &Path,
        delta: Option<&Delta>,
        cancel: &AtomicBool,
    ) -> Option<u32> {
        let (root, rel) = self
            .roots
            .iter()
            .find_map(|r| rel_components(dir, r).map(|rel| (r, rel)))?;
        let root_name = root.to_string_lossy();
        let entered = |flags: u8| flags & (FLAG_PRUNED | FLAG_LINK) == 0;
        // Folders renamed or moved since: found where they are now, by the delta's own way down
        // (by name in each folder as it is now), which also finds a folder made since.
        if self.children.is_some()
            && let Some(delta) = delta.filter(|d| d.has_moves())
        {
            let cur = delta.find(dir)?;
            let flags = delta.look_now(cur)?.flags;
            let now = if flags & FLAG_DIR == 0 {
                entered(flags)
            } else {
                delta.enters(cur)
            };
            return now.then_some(cur);
        }
        if self.children.is_some() {
            let mut cur = self.root_id(root)?;
            for part in &rel {
                // The first of that name there, as the pass below finds it.
                cur = self.child_named(cur, part, |id| self.is_there(id, delta))?;
            }
            // Gone into as the rules are now (a file has no children, as before).
            let flags = self.look_now(cur, delta)?.flags;
            let now = if flags & FLAG_DIR == 0 {
                entered(flags)
            } else {
                self.goes_into_now(cur, delta)
            };
            return now.then_some(cur);
        }
        let mut cur = NO_PARENT;
        let mut depth = 0;
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let hit = if cur == NO_PARENT {
                node.parent() == NO_PARENT && self.name(node) == root_name
            } else {
                node.parent() == cur
                    && depth < rel.len()
                    && eq_ignore_case(self.name(node), &rel[depth])
            };
            if hit {
                if cur != NO_PARENT {
                    depth += 1;
                }
                cur = u32::try_from(i).ok()?;
                if depth == rel.len() {
                    break;
                }
            }
        }
        let node = self.nodes.get(cur as usize)?;
        (depth == rel.len() && entered(node.flags())).then_some(cur)
    }

    /// What the index holds directly inside each folder of `dirs`: (name, is a folder) per entry,
    /// for the folders the index has with their contents (others are left out). With the children
    /// table ([`Self::index_children`]) each folder is found by name from its root and only its
    /// children are read (#2006: a pass over every node per batch of changes kept a core busy on
    /// a large index); without it, one pass over the index for all of them.
    ///
    /// Relies on parents being added before their children, which both build paths do.
    pub fn children_of(
        &self,
        dirs: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Vec<(PathBuf, Vec<(String, bool)>)> {
        if let Some(children) = &self.children {
            let mut out = Vec::new();
            for (k, dir) in dirs.iter().enumerate() {
                if k % 256 == 0 && cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let Some(id) = self.resolve(dir, None, cancel) else {
                    continue;
                };
                if self.nodes[id as usize].flags() & FLAG_DIR == 0 {
                    continue;
                }
                // Items taken out since the build too: their removal records must stay, or a
                // restart would bring them back.
                let kids = children
                    .of_folder(id)
                    .iter()
                    .map(|&kid| {
                        let node = self.nodes[kid as usize];
                        (self.name(&node).to_owned(), node.flags() & FLAG_DIR != 0)
                    })
                    .collect();
                out.push((dir.clone(), kids));
            }
            return out;
        }
        self.children_of_by_pass(dirs, cancel)
    }

    /// The folders this index doesn't go into ([`PrunedFolders`]): folders it has without their
    /// contents (build folders, exclusions, hidden system folders, cloud placeholder folders, as
    /// built or as the rules changed since) and links to folders. One pass over the nodes, and
    /// the path of each such folder.
    pub fn pruned_folders(&self) -> PrunedFolders {
        self.pruned_folders_with(None)
    }

    /// [`Self::pruned_folders`] with `delta`'s changes: a folder changed since the build (its
    /// time, when something inside it changed) is still one, as its copy says.
    pub fn pruned_folders_with(&self, delta: Option<&Delta>) -> PrunedFolders {
        let mut keys = HashSet::new();
        let mut ids = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            let flags = node.flags();
            let id = u32::try_from(i).unwrap_or(NO_PARENT);
            if flags & FLAG_DIR == 0 || node.parent() == NO_PARENT {
                continue;
            }
            let pruned = flags & (FLAG_PRUNED | FLAG_LINK) != 0;
            let left_out = if pruned {
                !self.is_taken_back(id)
            } else {
                self.is_left_out_late(id)
            };
            if !left_out || !self.is_there(id, delta) {
                continue;
            }
            // Never gone into by any rule: `is_indexable` drops those already.
            if is_skipped_dir(&self.name(node).to_lowercase()) {
                continue;
            }
            // Where it is now: a folder above it may have moved since.
            let path = match delta {
                Some(delta) if delta.has_moves() => delta.path_of(id),
                _ => self.path_of(id),
            };
            let key = crate::path::key(&path);
            keys.insert(crate::hash::fnv1a(key.as_bytes()));
            ids.push(id);
        }
        keys.shrink_to_fit();
        ids.shrink_to_fit();
        PrunedFolders { keys, ids }
    }

    /// [`Self::children_of`] without the children table: one pass over the index for all of
    /// `dirs`.
    fn children_of_by_pass(
        &self,
        dirs: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Vec<(PathBuf, Vec<(String, bool)>)> {
        #[derive(Default)]
        struct Step {
            next: HashMap<String, usize>,
            /// Index into `dirs` when this step is one of them.
            target: Option<usize>,
        }
        // The folders as paths of lowercase names under their root's step.
        let mut steps: Vec<Step> = Vec::new();
        let mut root_steps: Vec<(String, usize)> = Vec::new();
        for (target, dir) in dirs.iter().enumerate() {
            let Some((root, rel)) = self
                .roots
                .iter()
                .find_map(|r| rel_components(dir, r).map(|rel| (r, rel)))
            else {
                continue;
            };
            let root_name = root.to_string_lossy().into_owned();
            let mut cur = if let Some(&(_, step)) = root_steps.iter().find(|(n, _)| *n == root_name)
            {
                step
            } else {
                steps.push(Step::default());
                root_steps.push((root_name, steps.len() - 1));
                steps.len() - 1
            };
            for part in rel {
                let key = part.to_lowercase();
                cur = if let Some(&next) = steps[cur].next.get(&key) {
                    next
                } else {
                    steps.push(Step::default());
                    let next = steps.len() - 1;
                    steps[cur].next.insert(key, next);
                    next
                };
            }
            steps[cur].target = Some(target);
        }
        if steps.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<Option<Vec<(String, bool)>>> = vec![None; dirs.len()];
        // Nodes on the way to a folder: a bit per node id for the cheap "no" (almost every node),
        // their steps in id order for the rest.
        let mut on_bits = vec![0u64; self.nodes.len().div_ceil(64)];
        let mut on: Vec<(u32, usize)> = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let name = self.name(node);
            let step = if node.parent() == NO_PARENT {
                root_steps.iter().find(|(n, _)| n == name).map(|&(_, s)| s)
            } else {
                let p = node.parent() as usize;
                if on_bits.get(p / 64).is_none_or(|w| w & (1 << (p % 64)) == 0) {
                    continue;
                }
                let Ok(at) = on.binary_search_by_key(&node.parent(), |&(id, _)| id) else {
                    continue;
                };
                let parent_step = on[at].1;
                if let Some(target) = steps[parent_step].target
                    && let Some(list) = found[target].as_mut()
                {
                    list.push((name.to_owned(), node.flags() & FLAG_DIR != 0));
                }
                steps[parent_step].next.get(&name.to_lowercase()).copied()
            };
            let Some(step) = step else {
                continue;
            };
            if let Some(target) = steps[step].target
                && node.flags() & FLAG_DIR != 0
                && node.flags() & (FLAG_PRUNED | FLAG_LINK) == 0
            {
                found[target] = Some(Vec::new());
            }
            on_bits[i / 64] |= 1 << (i % 64);
            on.push((u32::try_from(i).unwrap_or(u32::MAX), step));
        }
        dirs.iter()
            .cloned()
            .zip(found)
            .filter_map(|(dir, children)| children.map(|c| (dir, c)))
            .collect()
    }
}

/// The folders an index doesn't go into ([`Index::pruned_folders`]), so a change recorded after
/// the build is dropped by the same rules the build went by (#2009). Holds the hash of each
/// folder's [`crate::path::key`] (8 bytes a folder; usually a few thousand folders), and finds the
/// one a path is inside with one hash per folder on its way, computed as the path is read once.
#[derive(Debug, Default)]
pub struct PrunedFolders {
    keys: HashSet<u64>,
    /// The same folders by id (4 bytes each), to tell whether a folder moved holds one.
    ids: Vec<u32>,
}

impl PrunedFolders {
    /// No folders.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Whether one of the folders is item `id` or below it, as `delta` has the folders now: a
    /// folder holding one that is renamed or moved leaves the set's paths behind, so the set is
    /// made again. Goes up from each folder of the set (a few thousand, a few levels each).
    pub fn any_within(&self, id: u32, delta: &Delta) -> bool {
        self.ids.iter().any(|&folder| {
            let mut at = folder;
            for _ in 0..=super::delta::PATH_DEPTH_MAX {
                if at == id {
                    return true;
                }
                if at == NO_PARENT {
                    return false;
                }
                at = delta.parent_of(at);
            }
            false
        })
    }

    /// The outermost folder of the set that `path` is inside (`path` itself doesn't count), as
    /// its key.
    pub fn folder_of(&self, path: &Path) -> Option<PathBuf> {
        if self.keys.is_empty() {
            return None;
        }
        let key = crate::path::key(path);
        let bytes = key.as_bytes();
        let sep = std::path::MAIN_SEPARATOR as u8;
        let mut hash = crate::hash::FNV1A_START;
        let mut from = 0;
        for (i, &b) in bytes.iter().enumerate() {
            if b != sep || i == 0 {
                continue;
            }
            hash = crate::hash::fnv1a_more(hash, &bytes[from..i]);
            from = i;
            if self.keys.contains(&hash) {
                return Some(PathBuf::from(&key[..i]));
            }
        }
        None
    }
}
