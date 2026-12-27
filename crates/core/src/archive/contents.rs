// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Everything in an archive as a tree, so that it can be looked through like a folder (#515).
//!
//! The archive is read once: a zip or 7z from its directory, the others entry by entry, which for
//! a compressed tar means decoding all of it (the tree so far is handed out meanwhile). After that
//! a folder's items are looked up, not searched for.
//!
//! - Names are the ones extracting gives ([`safe_relative_path`]). What has no safe name isn't
//!   listed, and neither are links, which are never taken out; both are counted ([`LeftOut`]).
//! - Folders that only appear in paths are there, like the ones with an entry of their own.
//! - Two entries that come to the same name in one folder are both listed, the later one with a
//!   number (`name (2).txt`). Only a name a zip has twice, byte for byte, is one item, the last
//!   one, as for every zip reader; the others are counted.
//! - Each item knows its entry's number in the archive, which is what it is taken out by.
//!
//! Memory: an item takes 64 bytes, 4 more for its place in its folder, and its own name (not its
//! path) in one shared string: about 45 MB for 500,000 files with names of 20 bytes.

use super::records::{Directory, Tail};
use super::split::Source;
use super::{
    ArchiveError, ArchiveKind, CountingReader, ExtractProgress, Unchangeable, Watch, dates,
    safe_relative_path, scan_tar, sevenz, system, zip_method,
};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// An item of an [`ArchiveTree`]. It means the same item in every tree handed out while one
/// archive is read ([`TreeOptions::partial`]), and nothing in the tree of another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(u32);

impl NodeId {
    /// The archive itself, the folder everything is in.
    pub const ROOT: Self = Self(0);
}

/// What the tree says of one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArchiveNode<'a> {
    /// Its name in its folder. Empty for the archive itself.
    pub name: &'a str,
    /// A folder.
    pub is_dir: bool,
    /// Uncompressed size in bytes (0 for folders; see [`ArchiveTree::totals`]).
    pub size: u64,
    /// Its size in the archive, where that is known: in a zip always, in a 7z for a file that isn't
    /// compressed together with others.
    pub packed: Option<u64>,
    /// When it was modified; `None` for folders that only appear in paths.
    pub modified: Option<SystemTime>,
    /// Taking it out needs the password.
    pub encrypted: bool,
    /// The CRC-32 the archive states (zip and 7z).
    pub crc32: Option<u32>,
    /// The compression method's number (zip); [`super::zip_method_name`] names it.
    pub method: Option<u16>,
}

/// What a folder holds, everything below it counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArchiveTotals {
    /// Files.
    pub files: u64,
    /// Folders, the one asked about not included.
    pub dirs: u64,
    /// Uncompressed size of the files.
    pub size: u64,
    /// Their size in the archive; `None` when it isn't known for one of them.
    pub packed: Option<u64>,
}

/// Entries an [`ArchiveTree`] doesn't list, and names it had to change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Links and device files, which are never taken out.
    pub links: u64,
    /// Entries without a safe name (`..`, absolute paths).
    pub unsafe_names: u64,
    /// Earlier entries of a zip that a later one of the very same name replaces.
    pub replaced: u64,
    /// Items that are listed, but with a number after their name, because another item of their
    /// folder has the same one.
    pub renamed: u64,
}

/// Which state of a file an archive's tree was read from: its size and time of change. Of a split
/// set, only the first file counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArchiveStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl ArchiveStamp {
    /// The state of the file at `path` now. Reads the disk.
    pub fn of(path: &Path) -> io::Result<Self> {
        std::fs::metadata(path).map(|meta| Self::of_metadata(&meta))
    }

    pub(super) fn of_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

/// Callbacks and cancellation for [`read_tree`].
pub struct TreeOptions<'a> {
    /// Set from another thread to stop; what was read until then is returned.
    pub cancel: &'a AtomicBool,
    /// Told how far the archive was read, for the kinds that are read through.
    pub progress: &'a dyn Fn(ExtractProgress),
    /// Given what was read so far now and then, for the kinds that are read through.
    pub partial: &'a dyn Fn(ArchiveTree),
    /// The least time between two of them. It grows with the archive, so that making them takes at
    /// most a tenth of the time.
    pub partial_every: Duration,
    /// Decoder for non-UTF-8 names.
    pub decode_legacy: &'a dyn Fn(&[u8]) -> String,
    /// Converts to local (year, month, day, hour, minute, second), as for extracting.
    pub local_time: &'a (dyn Fn(SystemTime) -> Option<[u16; 6]> + Sync),
    /// For a 7z whose names are encrypted too. Other archives list without it.
    pub password: Option<&'a str>,
}

// ───────────────────────── What the readers hand over ─────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FoundKind {
    File,
    Folder,
    /// Links, devices: never taken out.
    Link,
    /// Not an item at all (a tar's global header).
    Other,
}

/// One entry as a format's reader comes to it.
pub(super) struct Found<'a> {
    /// Its number in the archive. Taking entries out counts them the same way.
    pub(super) index: usize,
    /// As stored: UTF-8 or in a legacy code page.
    pub(super) name: &'a [u8],
    pub(super) kind: FoundKind,
    pub(super) size: u64,
    pub(super) packed: Option<u64>,
    pub(super) modified: Option<SystemTime>,
    pub(super) encrypted: bool,
    pub(super) crc32: Option<u32>,
    pub(super) method: Option<u16>,
}

/// Given every entry in turn, and says whether to go on.
pub(super) type Each<'a> = &'a mut dyn FnMut(Found<'_>) -> ControlFlow<()>;

// ───────────────────────── The tree ─────────────────────────

const ROOT: u32 = 0;
/// No entry of its own: a folder that only appears in paths.
const NO_ENTRY: u32 = u32::MAX;
const UNKNOWN_SIZE: u64 = u64::MAX;
const NO_METHOD: u16 = u16::MAX;
/// Folders inside folders at most. Extracting anything near that fails anyway, and a small archive
/// could otherwise ask for folders without end.
const MAX_DEPTH: usize = 512;

/// Flags of a [`Node`].
const FOLDER: u8 = 1;
const ENCRYPTED: u8 = 2;
const HAS_CRC: u8 = 4;

/// An item as it is kept; there may be hundreds of thousands.
#[derive(Clone, Copy, Debug)]
struct Node {
    size: u64,
    packed: u64,
    modified: Option<SystemTime>,
    /// Where its name is in the tree's names, and how long it is.
    name: (u32, u32),
    /// Where its items are in the tree's list of them, and how many (folders).
    items: (u32, u32),
    parent: u32,
    entry: u32,
    crc32: u32,
    method: u16,
    flags: u8,
}

impl Node {
    const fn new(parent: u32, name: (u32, u32), flags: u8) -> Self {
        Self {
            size: 0,
            packed: UNKNOWN_SIZE,
            modified: None,
            name,
            items: (0, 0),
            parent,
            entry: NO_ENTRY,
            crc32: 0,
            method: NO_METHOD,
            flags,
        }
    }

    fn name<'a>(&self, names: &'a str) -> &'a str {
        let (at, len) = (self.name.0 as usize, self.name.1 as usize);
        names.get(at..at + len).unwrap_or_default()
    }
}

/// Everything in an archive ([`read_tree`]).
#[derive(Clone, Debug)]
pub struct ArchiveTree {
    kind: ArchiveKind,
    stamp: ArchiveStamp,
    nodes: Vec<Node>,
    /// Every name, one after the other.
    names: String,
    /// The items of each folder side by side, by name.
    items: Vec<u32>,
    complete: bool,
    left_out: LeftOut,
    /// Why the archive can't be changed.
    barred: Option<Unchangeable>,
}

impl ArchiveTree {
    /// The archive's format.
    pub const fn kind(&self) -> ArchiveKind {
        self.kind
    }

    /// The state of the file this was read from. When [`ArchiveStamp::of`] says something else
    /// now, the archive was changed and has to be read again.
    pub const fn stamp(&self) -> ArchiveStamp {
        self.stamp
    }

    /// Whether the archive was read to its end: not for a tree handed out on the way, nor for a
    /// cancelled one.
    pub const fn is_complete(&self) -> bool {
        self.complete
    }

    /// What isn't listed, and what is under another name than the archive has.
    pub const fn left_out(&self) -> LeftOut {
        self.left_out
    }

    /// Whether [`super::change_zip`] can change the archive, or why not: for leaving out what can't
    /// be done, or saying why.
    pub fn changeable(&self) -> Result<(), Unchangeable> {
        self.barred.map_or(Ok(()), Err)
    }

    /// How many items there are, folders included and the archive itself not.
    pub fn len(&self) -> usize {
        self.nodes.len() - 1
    }

    /// Whether nothing is in it.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What is known of `id`. An id of another tree may come out as any item here, or as an empty
    /// folder.
    pub fn node(&self, id: NodeId) -> ArchiveNode<'_> {
        let node = self.raw(id);
        ArchiveNode {
            name: node.name(&self.names),
            is_dir: node.flags & FOLDER != 0,
            size: node.size,
            packed: (node.packed != UNKNOWN_SIZE).then_some(node.packed),
            modified: node.modified,
            encrypted: node.flags & ENCRYPTED != 0,
            crc32: (node.flags & HAS_CRC != 0).then_some(node.crc32),
            method: (node.method != NO_METHOD).then_some(node.method),
        }
    }

    /// The items of the folder `id`, sorted by name (byte order). Looked up, whatever the size of
    /// the archive.
    pub fn children(&self, id: NodeId) -> impl ExactSizeIterator<Item = NodeId> + '_ {
        self.items_of(self.raw(id)).iter().map(|id| NodeId(*id))
    }

    /// The folder `id` is in; `None` for the archive itself.
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        (id != NodeId::ROOT).then(|| NodeId(self.raw(id).parent))
    }

    /// The path of `id` in the archive, `/`-separated; empty for the archive itself.
    pub fn path(&self, id: NodeId) -> String {
        let mut names = Vec::new();
        let mut at = id;
        while let Some(parent) = self.parent(at) {
            names.push(self.node(at).name);
            at = parent;
        }
        names.reverse();
        names.join("/")
    }

    /// The item at `path` (`/`-separated, as [`Self::path`] gives it). On Windows a name that isn't
    /// there as written also finds the one item that differs from it only in case.
    pub fn find(&self, path: &str) -> Option<NodeId> {
        let mut at = NodeId::ROOT;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            at = self.child(at, name)?;
        }
        Some(at)
    }

    fn child(&self, folder: NodeId, name: &str) -> Option<NodeId> {
        let items = self.items_of(self.raw(folder));
        let found = items.binary_search_by(|id| self.node(NodeId(*id)).name.cmp(name));
        if let Ok(at) = found {
            return items.get(at).map(|id| NodeId(*id));
        }
        if !cfg!(windows) {
            return None;
        }
        let name = name.to_lowercase();
        let mut alike = items
            .iter()
            .map(|id| NodeId(*id))
            .filter(|id| self.node(*id).name.to_lowercase() == name);
        let first = alike.next();
        first.filter(|_| alike.next().is_none())
    }

    /// What the folder `id` holds, counted over everything below it; for a file, the file itself.
    pub fn totals(&self, id: NodeId) -> ArchiveTotals {
        let mut totals = ArchiveTotals {
            packed: Some(0),
            ..ArchiveTotals::default()
        };
        for item in self.with_contents(id) {
            let node = self.node(item);
            if node.is_dir {
                totals.dirs += u64::from(item != id);
            } else {
                totals.files += 1;
                totals.size = totals.size.saturating_add(node.size);
                totals.packed = totals
                    .packed
                    .zip(node.packed)
                    .map(|(sum, size)| sum.saturating_add(size));
            }
        }
        totals
    }

    /// `id` and everything below it, each folder before what is in it.
    pub(crate) fn with_contents(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut pending = vec![id];
        std::iter::from_fn(move || {
            let next = pending.pop()?;
            pending.extend(self.children(next));
            Some(next)
        })
    }

    /// The number in the archive of the entry behind `id`, which it is taken out by; `None` for a
    /// folder that only appears in paths.
    pub fn entry(&self, id: NodeId) -> Option<usize> {
        let entry = self.raw(id).entry;
        (entry != NO_ENTRY).then_some(entry as usize)
    }

    fn raw(&self, id: NodeId) -> &Node {
        const NOWHERE: &Node = &Node::new(ROOT, (0, 0), FOLDER);
        self.nodes.get(id.0 as usize).unwrap_or(NOWHERE)
    }

    fn items_of(&self, node: &Node) -> &[u32] {
        let (at, len) = (node.items.0 as usize, node.items.1 as usize);
        self.items.get(at..at + len).unwrap_or_default()
    }
}

/// `name` with a number, before a file's extension.
pub(super) fn numbered(name: &str, folder: bool, n: u32) -> String {
    match name.rfind('.').filter(|dot| !folder && *dot > 0) {
        Some(dot) => format!("{} ({n}){}", &name[..dot], &name[dot..]),
        None => format!("{name} ({n})"),
    }
}

/// Makes a tree out of entries as they come.
pub(super) struct Builder {
    nodes: Vec<Node>,
    names: String,
    /// The folders by the one they are in and their name.
    folders: HashMap<(u32, Box<str>), u32>,
    /// The last folder something was put in: the entries of one mostly come together.
    last: (PathBuf, u32),
    left_out: LeftOut,
}

impl Builder {
    pub(super) fn new() -> Self {
        Self {
            nodes: vec![Node::new(ROOT, (0, 0), FOLDER)],
            names: String::new(),
            folders: HashMap::new(),
            last: (PathBuf::new(), ROOT),
            left_out: LeftOut::default(),
        }
    }

    /// Adds an entry, with the folders its path names.
    pub(super) fn add(&mut self, found: &Found<'_>, decode_legacy: &dyn Fn(&[u8]) -> String) {
        match found.kind {
            FoundKind::Link => {
                self.left_out.links += 1;
                return;
            }
            FoundKind::Other => return,
            FoundKind::File | FoundKind::Folder => {}
        }
        // A tar of a whole folder begins with an entry for the folder itself.
        if matches!(found.name, b"" | b"." | b"./") {
            return;
        }
        let rel = safe_relative_path(found.name, decode_legacy)
            .filter(|rel| self.has_room(rel.as_os_str().len()) && rel.iter().count() <= MAX_DEPTH);
        let (Some(rel), Ok(entry)) = (rel, u32::try_from(found.index)) else {
            self.left_out.unsafe_names += 1;
            return;
        };
        let parent = rel.parent().map_or(ROOT, |folder| self.folder_at(folder));
        let name = rel.file_name().unwrap_or_default().to_string_lossy();
        let folder = found.kind == FoundKind::Folder;
        let id = if folder {
            self.folder_in(parent, &name)
        } else {
            self.push(parent, &name, 0)
        };
        let Some(node) = self.nodes.get_mut(id as usize) else {
            return;
        };
        // The same folder named once more says nothing new.
        if node.entry != NO_ENTRY {
            return;
        }
        node.entry = entry;
        node.modified = found.modified;
        if folder {
            return;
        }
        node.size = found.size;
        node.packed = found.packed.unwrap_or(UNKNOWN_SIZE);
        node.method = found.method.unwrap_or(NO_METHOD);
        if found.encrypted {
            node.flags |= ENCRYPTED;
        }
        if let Some(crc32) = found.crc32 {
            node.crc32 = crc32;
            node.flags |= HAS_CRC;
        }
    }

    /// Whether a path of `len` bytes still fits: places in the tree are 32-bit numbers.
    fn has_room(&self, len: usize) -> bool {
        // As many items as the path has bytes, and half the range left for the numbers that tell
        // equal names apart.
        let most = (u32::MAX / 2) as usize;
        self.names.len() + len < most && self.nodes.len() + len < most
    }

    fn push(&mut self, parent: u32, name: &str, flags: u8) -> u32 {
        let id = self.nodes.len() as u32;
        let at = (self.names.len() as u32, name.len() as u32);
        self.names.push_str(name);
        self.nodes.push(Node::new(parent, at, flags));
        id
    }

    /// The folder `name` in `parent`, made when it isn't there yet.
    fn folder_in(&mut self, parent: u32, name: &str) -> u32 {
        let key = (parent, Box::from(name));
        if let Some(id) = self.folders.get(&key) {
            return *id;
        }
        let id = self.push(parent, name, FOLDER);
        self.folders.insert(key, id);
        id
    }

    fn folder_at(&mut self, path: &Path) -> u32 {
        if self.last.0.as_path() == path {
            return self.last.1;
        }
        let mut at = ROOT;
        for name in path {
            at = self.folder_in(at, &name.to_string_lossy());
        }
        self.last = (path.to_path_buf(), at);
        at
    }

    /// How many items there are so far.
    fn len(&self) -> usize {
        self.nodes.len() - 1
    }

    /// The tree of what was added so far, for handing out while more comes.
    fn so_far(&self, kind: ArchiveKind, stamp: ArchiveStamp) -> ArchiveTree {
        let (nodes, names) = (self.nodes.clone(), self.names.clone());
        arrange(nodes, names, self.left_out, (kind, stamp), false)
    }

    pub(super) fn finish(
        self,
        kind: ArchiveKind,
        stamp: ArchiveStamp,
        complete: bool,
    ) -> ArchiveTree {
        arrange(
            self.nodes,
            self.names,
            self.left_out,
            (kind, stamp),
            complete,
        )
    }
}

/// Puts the items of each folder side by side, sorted, and tells equal names apart.
fn arrange(
    mut nodes: Vec<Node>,
    mut names: String,
    mut left_out: LeftOut,
    (kind, stamp): (ArchiveKind, ArchiveStamp),
    complete: bool,
) -> ArchiveTree {
    let mut items: Vec<u32> = (1..nodes.len() as u32).collect();
    // Of equal names the one that came first is first.
    items.sort_unstable_by(|a, b| {
        let (x, y) = (&nodes[*a as usize], &nodes[*b as usize]);
        x.parent
            .cmp(&y.parent)
            .then_with(|| x.name(&names).cmp(y.name(&names)))
            .then_with(|| a.cmp(b))
    });
    let mut at = 0;
    while let Some(first) = items.get(at) {
        let parent = nodes[*first as usize].parent;
        let len = items[at..]
            .iter()
            .take_while(|id| nodes[**id as usize].parent == parent)
            .count();
        left_out.renamed += tell_apart(&mut nodes, &mut names, &mut items[at..at + len]);
        nodes[parent as usize].items = (at as u32, len as u32);
        at += len;
    }
    nodes.shrink_to_fit();
    names.shrink_to_fit();
    ArchiveTree {
        kind,
        stamp,
        nodes,
        names,
        items,
        complete,
        left_out,
        barred: Some(Unchangeable::Format),
    }
}

/// Gives every item of one folder (sorted by name) a name of its own, and says how many got one.
fn tell_apart(nodes: &mut [Node], names: &mut String, items: &mut [u32]) -> u64 {
    let name = |nodes: &[Node], names: &str, id: u32| nodes[id as usize].name(names).to_owned();
    let twins: Vec<u32> = items
        .windows(2)
        .filter(|pair| nodes[pair[0] as usize].name(names) == nodes[pair[1] as usize].name(names))
        .map(|pair| pair[1])
        .collect();
    if twins.is_empty() {
        return 0;
    }
    let mut taken: HashSet<String> = items.iter().map(|id| name(nodes, names, *id)).collect();
    let mut next: HashMap<String, u32> = HashMap::new();
    for id in &twins {
        let base = name(nodes, names, *id);
        let folder = nodes[*id as usize].flags & FOLDER != 0;
        let n = next.entry(base.clone()).or_insert(1);
        let own = loop {
            *n += 1;
            let own = numbered(&base, folder, *n);
            if taken.insert(own.clone()) {
                break own;
            }
        };
        // Without room for it the name stays; the item is still there.
        let Ok(at) = u32::try_from(names.len() + own.len()) else {
            break;
        };
        nodes[*id as usize].name = (at - own.len() as u32, own.len() as u32);
        names.push_str(&own);
    }
    items.sort_unstable_by(|a, b| {
        let (x, y) = (&nodes[*a as usize], &nodes[*b as usize]);
        x.name(names).cmp(y.name(names)).then_with(|| a.cmp(b))
    });
    twins.len() as u64
}

// ───────────────────────── Reading an archive ─────────────────────────

/// Takes the entries of one archive in, and hands out what there is so far when it is time.
struct Growing<'a> {
    builder: Builder,
    kind: ArchiveKind,
    stamp: ArchiveStamp,
    opts: &'a TreeOptions<'a>,
    /// How many items there are, for the progress reported while a big one is passed over.
    count: &'a Cell<u64>,
    /// When the next partial tree is due; never for the kinds that are read at once.
    due: Option<Instant>,
}

impl Growing<'_> {
    fn add(&mut self, found: &Found<'_>) -> ControlFlow<()> {
        if self.opts.cancel.load(Ordering::Relaxed) {
            return ControlFlow::Break(());
        }
        self.builder.add(found, self.opts.decode_legacy);
        self.count.set(self.builder.len() as u64);
        let start = Instant::now();
        if self.due.is_some_and(|due| due <= start) {
            (self.opts.partial)(self.builder.so_far(self.kind, self.stamp));
            let pause = self.opts.partial_every.max(start.elapsed() * 10);
            self.due = Some(Instant::now() + pause);
        }
        ControlFlow::Continue(())
    }
}

/// Lists everything in an archive as a tree. Background threads only: a compressed tar is decoded
/// from front to back for this, and a RAR's headers are all over the file.
///
/// Cancelled, it returns what was read until then ([`ArchiveTree::is_complete`] is `false`). A 7z
/// with encrypted names needs [`TreeOptions::password`] ([`ArchiveError::Encrypted`]); everything
/// else lists without one.
pub fn read_tree(
    archive: &Path,
    kind: ArchiveKind,
    opts: &TreeOptions<'_>,
) -> Result<ArchiveTree, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("read_tree", archive);
    let open_error = |source| ArchiveError::Open {
        path: archive.to_path_buf(),
        source,
    };
    let mut file = File::open(archive).map_err(open_error)?;
    let stamp = ArchiveStamp::of_metadata(&file.metadata().map_err(open_error)?);
    // `kind` is the name's; the bytes decide (a compressed tar called `x.tar`).
    let kind = super::kind_of_file(&mut file, archive, kind)?;
    let total = system::size(kind, archive).unwrap_or(stamp.len);
    let count = Cell::new(0);
    let tick = |done: u64| {
        (opts.progress)(ExtractProgress {
            done: done.min(total),
            total,
            files: count.get(),
        });
    };
    let watch = Watch {
        cancel: opts.cancel,
        tick: &tick,
    };
    let at_once = matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZip);
    let mut growing = Growing {
        builder: Builder::new(),
        kind,
        stamp,
        opts,
        count: &count,
        due: (!at_once).then(|| Instant::now() + opts.partial_every),
    };
    let mut facts = ZipFacts {
        replaced: 0,
        barred: Some(Unchangeable::Format),
    };
    let each: Each<'_> = &mut |found: Found<'_>| growing.add(&found);
    let scanned = match kind {
        ArchiveKind::Zip => {
            let source = Source::open(file, archive, kind)?;
            scan_zip(source, opts.local_time, each).map(|of_zip| facts = of_zip)
        }
        ArchiveKind::SevenZip => {
            let source = Source::open(file, archive, kind)?;
            sevenz::scan(BufReader::new(source), opts.password, each)
        }
        ArchiveKind::Tar => {
            // What isn't wanted of a plain tar is skipped over, not read.
            let mut tar = tar::Archive::new(CountingReader::new(file, watch));
            scan_tar(tar.entries_with_seek(), each)
        }
        ArchiveKind::TarGz => {
            let reader = CountingReader::new(file, watch);
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(reader));
            scan_tar(tar.entries(), each)
        }
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst | ArchiveKind::Rar => {
            drop(file);
            system::scan(kind, archive, watch, opts.decode_legacy, each)
        }
    };
    let cancelled = opts.cancel.load(Ordering::Relaxed);
    match scanned {
        // The readers fail once the job is cancelled.
        Err(_) if cancelled => {}
        scanned => scanned?,
    }
    growing.builder.left_out.replaced = facts.replaced;
    let mut tree = growing.builder.finish(kind, stamp, !cancelled);
    tree.barred = facts.barred;
    Ok(tree)
}

/// What is known of a zip besides its entries.
struct ZipFacts {
    /// How many entries it has that later ones of the same name replace.
    replaced: u64,
    /// Why it can't be changed.
    barred: Option<Unchangeable>,
}

/// Goes through the directory of a zip.
fn scan_zip(
    source: Source,
    local_time: &(dyn Fn(SystemTime) -> Option<[u16; 6]> + Sync),
    each: Each<'_>,
) -> Result<ZipFacts, ArchiveError> {
    let split = matches!(source, Source::Split(_));
    let zip = zip::ZipArchive::new(BufReader::new(source))
        .map_err(|source| ArchiveError::NotZip { source })?;
    let (start, offset) = (zip.central_directory_start(), zip.offset());
    let entries = zip.metadata();
    let tail = Tail::read(&mut zip.into_inner(), start).map_err(|source| ArchiveError::NotZip {
        source: source.into(),
    })?;
    scan_directory(&entries, &tail, local_time, each)?;
    Ok(ZipFacts {
        replaced: tail.records().len().saturating_sub(entries.len()) as u64,
        barred: if split {
            Some(Unchangeable::Split)
        } else {
            Directory::parse(&tail, offset).err()
        },
    })
}

/// The entries of a zip from its directory alone: no local header is read, which with many
/// entries would take far longer. `tail` is that directory as stored, for the exact dates.
pub(super) fn scan_directory(
    entries: &zip::read::ZipArchiveMetadata,
    tail: &Tail,
    local_time: &(dyn Fn(SystemTime) -> Option<[u16; 6]> + Sync),
    each: Each<'_>,
) -> Result<(), ArchiveError> {
    let mut clock = dates::Clock::new(local_time);
    for index in 0..entries.len() {
        let entry = entries
            .entry(index)
            .map_err(|source| ArchiveError::CorruptZip { source })?;
        let kind = if entry.is_symlink() {
            FoundKind::Link
        } else if entry.is_dir() {
            FoundKind::Folder
        } else {
            FoundKind::File
        };
        let (size, crc32) = (entry.size(), entry.crc32());
        // One kind of AES encryption leaves the CRC out.
        let no_crc = entry.encrypted() && crc32 == 0 && size > 0;
        let found = Found {
            index,
            name: entry.name_raw(),
            kind,
            size,
            packed: Some(entry.compressed_size()),
            modified: dates::of_record(
                tail.extra(entry.central_header_start()),
                entry.last_modified(),
                &mut clock,
            ),
            encrypted: entry.encrypted(),
            crc32: (!no_crc).then_some(crc32),
            method: Some(zip_method(&entry)),
        };
        if each(found).is_break() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the module's comment says an item costs.
    #[test]
    fn an_item_takes_64_bytes() {
        assert!(size_of::<Node>() <= 64, "{}", size_of::<Node>());
    }

    fn found(index: usize, name: &[u8]) -> Found<'_> {
        Found {
            index,
            name,
            kind: if name.ends_with(b"/") {
                FoundKind::Folder
            } else {
                FoundKind::File
            },
            size: 1,
            packed: None,
            modified: None,
            encrypted: false,
            crc32: None,
            method: None,
        }
    }

    fn tree(names: &[&str]) -> ArchiveTree {
        let mut builder = Builder::new();
        for (index, name) in names.iter().enumerate() {
            builder.add(&found(index, name.as_bytes()), &|_| String::new());
        }
        let stamp = ArchiveStamp {
            len: 0,
            modified: None,
        };
        builder.finish(ArchiveKind::Zip, stamp, true)
    }

    fn names(tree: &ArchiveTree, folder: &str) -> Vec<String> {
        tree.children(tree.find(folder).unwrap())
            .map(|id| tree.node(id).name.to_owned())
            .collect()
    }

    #[test]
    fn items_with_the_same_name_are_all_there() {
        // As names they differ; on the disk they would be the same.
        let tree = tree(&[
            "d/a?.txt",
            "d/a*.txt",
            "d/a_ (2).txt",
            "d/a|.txt",
            "d//b",
            "d/b",
        ]);
        assert_eq!(
            names(&tree, "d"),
            [
                "a_ (2).txt",
                "a_ (3).txt",
                "a_ (4).txt",
                "a_.txt",
                "b",
                "b (2)"
            ]
        );
        assert_eq!(tree.left_out().renamed, 3);
        // Each is still the entry it was.
        for (path, entry) in [
            ("d/a_.txt", 0),
            ("d/a_ (3).txt", 1),
            ("d/a_ (2).txt", 2),
            ("d/a_ (4).txt", 3),
            ("d/b", 4),
            ("d/b (2)", 5),
        ] {
            let id = tree.find(path).unwrap();
            assert_eq!(tree.entry(id), Some(entry), "{path}");
            assert_eq!(tree.path(id), path);
        }
    }

    #[test]
    fn a_file_and_a_folder_of_one_name_are_both_there() {
        let tree = tree(&["x", "x/in.txt"]);
        assert_eq!(names(&tree, ""), ["x", "x (2)"]);
        assert!(!tree.node(tree.find("x").unwrap()).is_dir);
        assert_eq!(names(&tree, "x (2)"), ["in.txt"]);
    }

    #[test]
    fn names_that_differ_in_case_are_two_items() {
        let tree = tree(&["Read.txt", "READ.TXT", "Docs/a"]);
        assert_eq!(names(&tree, ""), ["Docs", "READ.TXT", "Read.txt"]);
        let entry = |path: &str| tree.find(path).and_then(|id| tree.entry(id));
        assert_eq!(entry("Read.txt"), Some(0));
        assert_eq!(entry("READ.TXT"), Some(1));
        assert_eq!(entry("read.txt"), None, "either could be meant");
        assert_eq!(entry("docs/A"), cfg!(windows).then_some(2));
    }

    #[test]
    fn a_folder_without_an_entry_is_a_folder() {
        let tree = tree(&["a/b/c.txt", "a/", "empty/", "./"]);
        assert_eq!(names(&tree, ""), ["a", "empty"]);
        assert_eq!(names(&tree, "empty"), [""; 0]);
        assert_eq!(tree.entry(tree.find("a").unwrap()), Some(1));
        assert_eq!(tree.entry(tree.find("a/b").unwrap()), None);
        let totals = tree.totals(NodeId::ROOT);
        assert_eq!((totals.files, totals.dirs, totals.size), (1, 3, 1));
        assert_eq!(totals.packed, None);
        assert_eq!(tree.len(), 4);
    }

    #[test]
    fn folders_without_end_are_left_out() {
        let deep = "d/".repeat(MAX_DEPTH + 1);
        let tree = tree(&[&deep, "a"]);
        assert_eq!((tree.len(), tree.left_out().unsafe_names), (1, 1));
    }
}
