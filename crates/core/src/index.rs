// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Global search index ("This PC"): like Everything, but **without admin rights and without
//! bundling third-party programs**.
//!
//! Everything reads the NTFS MFT directly, which needs the volume handle (`\\.\C:`) and admin
//! rights. Instead:
//! - **Build**: several background threads walk directories (`Fs::read_dir` returns name, size,
//!   mtime and attributes without opening files). Symlinks and junctions are not followed
//!   (cycles), and a few system folders are skipped. A hard disk is walked by one thread of its
//!   own, depth first ([`RootDrive`]).
//! - **Storage**: each node holds its parent with the flags in its top bits and a name offset in
//!   a string pool (8 bytes); size and mtime live in separate columns (8 bytes; the few sizes
//!   of 4 GiB and more in a small table of their own). The pool is one big string holding each
//!   distinct name once, with its char mask and length, and for a name with Han characters its
//!   pinyin spellings (#217, `crate::pinyin`), so `bg` finds 报告.docx without spelling names
//!   on every keystroke.
//! - **Query** (syntax in [`crate::index_query`]): a first pass goes over the distinct names
//!   (a name shared by many items is matched once), rejecting impossible ones with the char
//!   mask (a single AND) and handing the rest to nucleo. Then threads take small chunks of
//!   items (faster cores do more), apply filters and look each name up in the first pass;
//!   per-thread top results are merged. Full paths are built only for the winners. Can search
//!   only within the previous matches (narrowing while typing; item by item, no first pass). A
//!   query of short terms that most names have (`a`) also goes item by item: its matching is too
//!   cheap for the first pass to pay.
//! - **Updates**: changes after the build go into a [`Delta`], an index of their own over this
//!   one that the same scan searches; a merge folds it into a new index.
//! - **Folder sizes** ([`Index::child_dir_sizes`]): one pass over the nodes sums every file under
//!   each subfolder, with the delta's changes, instead of walking the disk. Same rules as
//!   [`crate::dirsize`]: links are not counted, every hard link name counts. Folders the rules
//!   skip (build folders, exclusions) are counted while the index is built from a whole-volume
//!   listing, which has their contents anyway ([`IndexedDirSize::skipped`]), so a whole drive
//!   is counted without walking them.
//!
//! Background threads only.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::entry::{Entry, EntryKind};
use crate::journal::{Cursor, ListSink};
// `build` compares folders with it too.
use crate::path::key as path_key;
use storage::{Column, Names, name_entry, push_name};
use tree::Children;

pub use defaults::{DefaultExclusions, DefaultRule, KnownFolders};
pub use delta::{Delta, Look, Recorded, merge_hits};
pub use gone::{Aligned, LateRules};
pub use merge::{MergePlan, Merged};
pub use persist::{IndexHeader, Readahead, tags as extension_tags};
pub(crate) use persist::read_ahead;
pub(crate) use search::{PathMatcher, split_query};
pub use search::{Search, SearchResult};
pub use sizes::IndexedDirSize;
pub use tree::PrunedFolders;

mod build;
mod defaults;
mod delta;
mod gone;
#[cfg(target_os = "linux")]
pub(crate) use build::Boundary;
mod merge;
mod pace;
mod persist;
mod search;
mod sizes;
mod storage;
mod tree;

/// No parent (root).
const NO_PARENT: u32 = u32::MAX;
/// The part of the saved index that changes since it was built may come to before it is saved
/// again (a merge, see `index_service::merge_policy`), and that a merge lets the name pool carry
/// of names no item uses any more before making it anew: one rule for both.
pub(crate) const CHANGE_PART: usize = 16;
const FLAG_DIR: u8 = 1;
const FLAG_HIDDEN: u8 = 2;
/// Symlink, junction or mount point (to a file or a folder).
const FLAG_LINK: u8 = 4;
/// A real folder whose contents are not in the index (build folders, exclusions, hidden system
/// folders, cloud placeholder folders).
const FLAG_PRUNED: u8 = 8;
/// On a file (never with [`FLAG_DIR`] or [`FLAG_LINK`]): a cloud placeholder whose contents aren't
/// on this device ([`Entry::is_cloud_placeholder`]). The bit is [`FLAG_PRUNED`]'s, which only
/// folders carry, so a node stays 8 bytes.
const FLAG_CLOUD: u8 = FLAG_PRUNED;
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`: what an item of a cloud placeholder carries, so
/// [`Entry::is_cloud_placeholder`] holds for it as for a listed one.
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// `FILE_ATTRIBUTE_DIRECTORY`.
const ATTR_DIRECTORY: u32 = 0x10;
/// The attributes of a cloud file whose contents aren't on this device, as
/// [`Entry::is_cloud_placeholder`] reads them (recall on data access, recall on open, offline).
const ATTR_NOT_HERE: u32 = ATTR_RECALL_ON_DATA_ACCESS | 0x4_0000 | 0x1000;

/// The cluster size skipped folders' space on disk is counted for ([`IndexedDirSize::skipped`]):
/// NTFS's default, which nearly every drive has. A count for another size walks those folders.
pub const SKIPPED_CLUSTER: u64 = 4096;
/// Words of one skipped folder's totals: bytes, space on disk, files, folders, then bytes per
/// [`crate::dirsize::Category`].
const SKIPPED_WORDS: usize = 4 + crate::dirsize::CATEGORY_COUNT;
/// In a skipped folder's bytes: its totals aren't known (a folder inside it the listing doesn't go
/// into, such as a hidden system one, which a walk would count).
const SKIPPED_UNKNOWN: u64 = u64::MAX;
/// What [`Index::add_entries`] gives for a folder the rules skip that a walk would go into (build
/// folders, exclusions): its id with this bit.
const RULE_SKIPPED: u32 = 1 << 30;
/// While a listing is added: what the items inside the `k`-th skipped folder map to (this plus
/// `k`; ids are below it).
const IN_SKIPPED: u32 = 1 << PARENT_BITS;

/// Whether node flags mark a cloud placeholder file ([`FLAG_CLOUD`]).
const fn is_cloud_file(flags: u8) -> bool {
    flags & (FLAG_DIR | FLAG_LINK | FLAG_CLOUD) == FLAG_CLOUD
}

/// Whether a listed entry is a cloud placeholder file, as the index records it ([`FLAG_CLOUD`]).
const fn cloud_file(entry: &Entry) -> bool {
    matches!(entry.kind, EntryKind::File) && entry.is_cloud_placeholder()
}

/// `FILE_ATTRIBUTE_READONLY`.
const ATTR_READONLY: u32 = 0x1;
/// `FILE_ATTRIBUTE_HIDDEN`.
const ATTR_HIDDEN: u32 = 0x2;
/// `FILE_ATTRIBUTE_SYSTEM`.
const ATTR_SYSTEM: u32 = 0x4;
/// `FILE_ATTRIBUTE_ARCHIVE`.
const ATTR_ARCHIVE: u32 = 0x20;
/// The attributes an index keeps per item, a bit each in its attribute byte: the ones the
/// Attributes column shows ([`crate::entry::attribute_letters`]).
const KEPT_ATTRS: [u32; 4] = [ATTR_READONLY, ATTR_HIDDEN, ATTR_SYSTEM, ATTR_ARCHIVE];

/// The attribute byte an index keeps for `attributes` (see [`KEPT_ATTRS`]).
const fn attr_byte(attributes: u32) -> u8 {
    let mut byte = 0;
    let mut bit = 0;
    while bit < KEPT_ATTRS.len() {
        if attributes & KEPT_ATTRS[bit] != 0 {
            byte |= 1 << bit;
        }
        bit += 1;
    }
    byte
}

/// The attributes an attribute byte stands for ([`attr_byte`] back).
const fn attrs_of(byte: u8) -> u32 {
    let mut attributes = 0;
    let mut bit = 0;
    while bit < KEPT_ATTRS.len() {
        if byte & (1 << bit) != 0 {
            attributes |= KEPT_ATTRS[bit];
        }
        bit += 1;
    }
    attributes
}

/// Folders never entered: the system recycle bin, restore data and Windows Update staging, and on
/// NAS shares their snapshots (each a full copy of the share), recycle bins and thumbnail caches
/// (Synology, QNAP, NetApp, ZFS, snapper and others).
const SKIP_DIRS: [&str; 14] = [
    "$recycle.bin",
    "system volume information",
    "$windows.~bt",
    "$windows.~ws",
    "#snapshot",
    "#recycle",
    "@eadir",
    "@recycle",
    "@recently-snapshot",
    ".@__thumb",
    ".snapshot",
    ".snapshots",
    "~snapshot",
    ".zfs",
];

/// Whether a folder (lowercase name) is never entered: one of [`SKIP_DIRS`], or a single
/// snapshot of a share by its time stamp (`GMT+08-2026.10.13-08.00.02` on Synology,
/// `@GMT-2026.10.13-00.00.00` from Samba and Windows previous versions). Those also show up
/// outside a snapshot folder, through a link on the server or a share of the snapshot folder,
/// and each is a whole copy of the share.
pub fn is_skipped_dir(name_lower: &str) -> bool {
    SKIP_DIRS.contains(&name_lower) || is_snapshot_name(name_lower)
}

/// Whether `path` is inside a share's previous version: one of its folders is the
/// `@GMT-yyyy.mm.dd-hh.mm.ss` token Windows' Previous Versions opens (#1125).
pub fn in_previous_version(path: &std::path::Path) -> bool {
    path.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        name.starts_with("@gmt") && is_snapshot_name(&name)
    })
}

/// `[@]gmt[±hh[:mm]]-yyyy.mm.dd-hh.mm.ss` (lowercase).
fn is_snapshot_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('@').unwrap_or(name).strip_prefix("gmt") else {
        return false;
    };
    // `yyyy.mm.dd-hh.mm.ss`: digits with dots, one dash in the middle.
    let stamp = |s: &str| {
        s.len() == 19
            && s.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 | 13 | 16 => b == b'.',
                10 => b == b'-',
                _ => b.is_ascii_digit(),
            })
    };
    if rest.strip_prefix('-').is_some_and(stamp) {
        return true;
    }
    // With a zone offset: `+08`, `-0530`, `+05:30`.
    let Some(zone) = rest.strip_prefix(['+', '-']) else {
        return false;
    };
    let digits = zone
        .find(|c: char| !c.is_ascii_digit() && c != ':')
        .unwrap_or(zone.len());
    digits > 0 && zone[digits..].strip_prefix('-').is_some_and(stamp)
}
/// Build output and package cache folders (not entered with "skip build folders", but the folder
/// itself stays findable): often hundreds of thousands of churning files nobody searches for.
const BUILD_DIRS: [&str; 12] = [
    "node_modules",
    ".git",
    "__pycache__",
    ".venv",
    ".gradle",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".pnpm-store",
    ".yarn",
];

/// Whether a folder is build output or a package cache. `siblings` are the other names in the
/// same folder (lowercase), used to recognize projects: `target` next to `Cargo.toml`,
/// `bin`/`obj` next to a `.csproj` and the like.
pub fn is_build_dir<'a>(name_lower: &str, siblings: &mut impl Iterator<Item = &'a str>) -> bool {
    match build_dir_rule(name_lower) {
        Some(BuildDir::Named) => true,
        Some(BuildDir::Beside(marks)) => siblings.any(marks),
        None => false,
    }
}

/// How a folder name can be build output ([`build_dir_rule`]).
#[derive(Clone, Copy, Debug)]
pub enum BuildDir {
    /// By its name alone (`node_modules`, `.git`...).
    Named,
    /// Only beside a project file: one of the other names in its folder (lowercase) that this
    /// accepts (`target` beside `Cargo.toml`, `bin`/`obj` beside a `.csproj`...).
    Beside(fn(&str) -> bool),
}

/// Which kind of build folder a folder named `name_lower` can be; `None` for none. The one rule
/// both the build ([`is_build_dir`]) and changes recorded after it go by (#2007).
pub fn build_dir_rule(name_lower: &str) -> Option<BuildDir> {
    if is_named_build_dir(name_lower) {
        return Some(BuildDir::Named);
    }
    match name_lower {
        "target" => Some(BuildDir::Beside(is_cargo_manifest)),
        "bin" | "obj" => Some(BuildDir::Beside(is_dotnet_project)),
        _ => None,
    }
}

fn is_cargo_manifest(name_lower: &str) -> bool {
    name_lower == "cargo.toml"
}

fn is_dotnet_project(name_lower: &str) -> bool {
    name_lower.ends_with(".csproj")
        || name_lower.ends_with(".fsproj")
        || name_lower.ends_with(".vbproj")
}

/// Build or package cache folder by name alone (`node_modules`, `.git`...; not ones like
/// `target` that need their siblings).
pub fn is_named_build_dir(name_lower: &str) -> bool {
    BUILD_DIRS.contains(&name_lower)
}

// The saved file is used directly as memory, so little-endian only (x64 and ARM64 Windows both
// are).
#[cfg(target_endian = "big")]
compile_error!("index files are little-endian");
const _: () = assert!(size_of::<Node>() == 8 && align_of::<Node>() == 4);

/// Name hash (FNV-1a; only finds candidate duplicates, contents are compared afterwards).
fn name_hash(name: &str) -> u64 {
    crate::hash::fnv1a(name.as_bytes())
}

/// Bits of a node's parent id; the flags take the 4 above.
const PARENT_BITS: u32 = 28;
/// A stored parent of all ones is a root ([`NO_PARENT`]).
const PARENT_MASK: u32 = (1 << PARENT_BITS) - 1;
/// Most items an index holds (ids below [`PARENT_MASK`]; about 268 million).
const MAX_ITEMS: usize = PARENT_MASK as usize;
/// Longest name the pool stores, in bytes (a file name is at most 765). A longer one is skipped.
const NAME_MAX: usize = 0x3FFF;

/// Nodes on disk match the in-memory layout (8 bytes, little-endian), so the file can be mapped
/// directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
struct Node {
    /// Parent id in the low [`PARENT_BITS`] ([`PARENT_MASK`] for a root), flags above.
    up: u32,
    /// Where the name's entry starts in the pool ([`name_entry`]); identical names share one.
    name: u32,
}

impl Node {
    /// `parent` is below [`PARENT_MASK`] or [`NO_PARENT`]; `flags` fit in 4 bits.
    fn new(parent: u32, name: u32, flags: u8) -> Self {
        let parent = if parent == NO_PARENT {
            PARENT_MASK
        } else {
            parent & PARENT_MASK
        };
        Self {
            up: parent | (u32::from(flags) << PARENT_BITS),
            name,
        }
    }

    /// Parent id, [`NO_PARENT`] for a root.
    const fn parent(self) -> u32 {
        match self.up & PARENT_MASK {
            PARENT_MASK => NO_PARENT,
            parent => parent,
        }
    }

    const fn flags(self) -> u8 {
        (self.up >> PARENT_BITS) as u8
    }

    fn add_flags(&mut self, flags: u8) {
        self.up |= u32::from(flags) << PARENT_BITS;
    }
}

/// Marks a size of 4 GiB - 1 or more in [`Index`]'s 4-byte size column; the real one is in its
/// big sizes.
const SIZE_BIG: u32 = u32::MAX;

/// An index's sizes: 4 bytes per item, the few of 4 GiB - 1 and more looked up by id.
#[derive(Clone, Copy)]
struct Sizes<'a> {
    small: &'a [u32],
    /// Ids whose size is [`SIZE_BIG`], ascending.
    big_ids: &'a [u32],
    big: &'a [u64],
}

impl Sizes<'_> {
    /// Size of item `i` (0 past the end; a big one missing from the table, only in a corrupt
    /// file, reads as [`SIZE_BIG`]).
    fn get(self, i: usize) -> u64 {
        match self.small.get(i) {
            Some(&SIZE_BIG) => u32::try_from(i)
                .ok()
                .and_then(|id| self.big_ids.binary_search(&id).ok())
                .and_then(|k| self.big.get(k).copied())
                .unwrap_or_else(|| u64::from(SIZE_BIG)),
            Some(&small) => u64::from(small),
            None => 0,
        }
    }
}

/// One search hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexHit {
    /// Absolute path of the match.
    pub path: PathBuf,
    /// Folder (or link to a folder).
    pub is_dir: bool,
    /// File size (0 for folders).
    pub size: u64,
    /// Last write time; `None` if unknown.
    pub modified: Option<SystemTime>,
    /// Matched byte ranges in the name, for highlighting.
    pub highlights: Vec<std::ops::Range<usize>>,
    score: u32,
    /// A cloud placeholder file whose contents aren't on this device.
    cloud: bool,
    /// The attributes the Attributes column shows ([`attr_byte`]).
    attrs: u8,
}

impl IndexHit {
    /// Match score (higher is better), used to sort when merging results from several indexes.
    pub const fn score(&self) -> u32 {
        self.score
    }

    /// The attributes the index knows for an entry of this hit: the ones the Attributes column
    /// shows, and whether it's a cloud placeholder file ([`Entry::is_cloud_placeholder`]), so
    /// nothing reads it by accident.
    pub const fn attributes(&self) -> u32 {
        let attributes = attrs_of(self.attrs);
        if self.cloud {
            attributes | ATTR_RECALL_ON_DATA_ACCESS
        } else {
            attributes
        }
    }

    /// A hit for an item found outside the index (see [`crate::rank::frecent_hits`]).
    pub(crate) const fn new(
        path: PathBuf,
        is_dir: bool,
        size: u64,
        modified: Option<SystemTime>,
        highlights: Vec<std::ops::Range<usize>>,
        score: u32,
    ) -> Self {
        Self {
            path,
            is_dir,
            size,
            modified,
            highlights,
            score,
            cloud: false,
            attrs: 0,
        }
    }
}

/// What to skip while building.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildRules {
    /// Don't enter build output and package cache folders (see [`is_build_dir`]).
    pub skip_build_dirs: bool,
    /// User-excluded folders: the folder itself is findable, its contents are not indexed.
    pub excluded: Vec<PathBuf>,
    /// Stop entering folders once the index holds this many items (network shares, which can be
    /// far larger than anyone searches); `None` for no limit.
    pub max_items: Option<usize>,
    /// The folders left out by default (temporary files, caches, Windows' own stores), less the
    /// ones the user added back. Not in the [`Self::fingerprint`]: a saved index built with other
    /// defaults is brought in line without a rebuild.
    pub defaults: DefaultExclusions,
}

impl BuildRules {
    /// Whether the rules leave out what is inside the folder named `name_lower`: a build folder
    /// (with [`Self::skip_build_dirs`]; `beside` tells whether its folder holds a name the
    /// project rule accepts, see [`build_dir_rule`]), one the user excluded, or one a default
    /// rule leaves out. `path` makes the folder's path, asked only when a rule needs it.
    ///
    /// The one rule a build, a merge and the changes recorded after a build all go by, so what
    /// one leaves out the others do too (#2007, #2009). What a folder is (hidden system folders,
    /// links, cloud placeholders) is [`lists_into`]'s and [`descends_into`]'s to say.
    pub fn skips_folder(
        &self,
        name_lower: &str,
        path: impl FnOnce() -> PathBuf,
        beside: impl FnOnce(fn(&str) -> bool) -> bool,
    ) -> bool {
        if self.skip_build_dirs {
            match build_dir_rule(name_lower) {
                Some(BuildDir::Named) => return true,
                Some(BuildDir::Beside(marks)) if beside(marks) => return true,
                _ => {}
            }
        }
        if !self.may_exclude(name_lower) && !self.defaults.may_take(name_lower) {
            return false;
        }
        self.excludes_folder(&path())
    }

    /// Whether one of the user's exclusions can be a folder of this name (a cheap first check,
    /// without the folder's path): one by that name, or a whole drive.
    fn may_exclude(&self, name_lower: &str) -> bool {
        self.excluded.iter().any(|e| {
            e.file_name()
                .is_none_or(|n| eq_ignore_case(&n.to_string_lossy(), name_lower))
        })
    }

    /// The part of [`Self::skips_folder`] that goes by the folder's path alone: the user's
    /// exclusions and the default ones.
    pub fn excludes_folder(&self, dir: &Path) -> bool {
        self.excludes(dir) || self.defaults.excludes(dir)
    }
    /// Fingerprint of the exclusion list, stored in the saved index so changing the list
    /// invalidates it. 0 when nothing is excluded (also what older saves have).
    ///
    /// Hashes the folders' [`crate::path::key`]s, so a change to the key that changes them
    /// rebuilds the index once. Keys of the usual `C:\Folder` exclusions came out the same under
    /// the old index key (lowercase, trailing separators trimmed); only an exclusion saved with
    /// `/`, a `\\?\` prefix, as a remote URL or as a bare drive (`E:`, made `E:\` by the settings
    /// migration) hashes differently now.
    pub fn fingerprint(&self) -> u32 {
        if self.excluded.is_empty() {
            return 0;
        }
        let mut keys: Vec<String> = self.excluded.iter().map(|p| path_key(p)).collect();
        keys.sort();
        keys.dedup();
        // Each key with a NUL after it, so `ab`,`c` and `a`,`bc` differ.
        let hash = keys.iter().fold(crate::hash::FNV1A_START, |h, k| {
            crate::hash::fnv1a_more(crate::hash::fnv1a_more(h, k.as_bytes()), &[0])
        });
        // 31 bits (the lowest bit of the saved options field is "skip build folders"); never 0.
        ((hash ^ (hash >> 31) ^ (hash >> 62)) as u32 & 0x7FFF_FFFF).max(1)
    }

    /// Whether this folder is one the user excluded (not entered).
    fn excludes(&self, dir: &Path) -> bool {
        !self.excluded.is_empty() && {
            let key = path_key(dir);
            self.excluded.iter().any(|e| path_key(e) == key)
        }
    }

    /// Whether the path is inside a folder the user excluded or a default rule leaves out (the
    /// folder itself doesn't count).
    pub fn is_inside_excluded(&self, path: &Path) -> bool {
        self.excluded_folder_of(path).is_some()
            || (!self.defaults.is_empty()
                && path
                    .ancestors()
                    .skip(1)
                    .any(|dir| self.defaults.excludes(dir)))
    }

    /// The excluded folder the path is inside ([`Self::is_inside_excluded`]).
    pub fn excluded_folder_of(&self, path: &Path) -> Option<&Path> {
        if self.excluded.is_empty() {
            return None;
        }
        let key = path_key(path);
        self.excluded
            .iter()
            .find(|e| {
                let e = path_key(e);
                key != e && crate::path::key_within(&key, &e)
            })
            .map(PathBuf::as_path)
    }
}

/// Lists a whole root in one go (see [`crate::journal::Journal::list`]).
pub type Lister<'a> = &'a (dyn Fn(&Path, ListSink) -> io::Result<()> + Sync);

/// The drive a root is on, which decides how a walk lists its folders (#1329).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RootDrive {
    /// No seek penalty (an SSD), or not known: its folders go to the threads all such roots
    /// share, several listed at once.
    #[default]
    Parallel,
    /// A drive with a seek penalty (a hard disk), named by its physical disk (`disk2`): one thread
    /// of its own lists its folders one at a time, depth first, so the heads move along instead
    /// of back and forth between folders far apart. Roots on the same disk (two partitions) are
    /// walked one after the other, never at once.
    Seeking(String),
}

/// Why a root couldn't be listed (#1499).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootFailure {
    /// No permission (a protected system partition that has a letter): trying again soon changes
    /// nothing, so the index is built without it.
    Denied,
    /// Anything else (offline, not ready, locked, an I/O error): away for now, which doesn't mean
    /// it is empty.
    Away,
}

impl RootFailure {
    /// What listing a root failing with `err` means.
    pub(crate) fn of(err: &io::Error) -> Self {
        let kind = match err.raw_os_error() {
            // An HRESULT, as listings on Windows fail with, has no kind of its own.
            Some(code) => io::Error::from_raw_os_error(crate::net::win32_code(code)).kind(),
            None => err.kind(),
        };
        if kind == io::ErrorKind::PermissionDenied {
            Self::Denied
        } else {
            Self::Away
        }
    }
}

/// A built index. Immutable once built but for the bits of what was taken out since; changes go
/// into a [`Delta`].
#[derive(Default, Debug)]
pub struct Index {
    roots: Vec<PathBuf>,
    nodes: Column<Node>,
    /// Size in bytes, or [`SIZE_BIG`] for 4 GiB - 1 and more: those are in `big_ids` and
    /// `big_sizes` (see [`Sizes`]). Few files are that large, so this halves the column.
    sizes: Column<u32>,
    /// Ids whose size is [`SIZE_BIG`], ascending.
    big_ids: Column<u32>,
    /// Their sizes, in the same order.
    big_sizes: Column<u64>,
    /// Modified time in Unix seconds, 0 if unknown.
    mtimes: Column<u32>,
    /// The attributes the Attributes column shows, a bit each ([`attr_byte`]).
    attrs: Column<u8>,
    /// Folders the rules skip (build folders, exclusions) whose contents a whole-volume listing
    /// had, by id, ascending: a count of a drive takes their totals instead of walking them
    /// ([`IndexedDirSize::skipped`]). Only from listings; a walk never goes into them.
    skipped_ids: Column<u32>,
    /// What each holds, [`SKIPPED_WORDS`] words per folder in the same order (space on disk for
    /// [`SKIPPED_CLUSTER`]-byte clusters).
    skipped: Column<u64>,
    names: Names,
    /// Where every [`NAME_CHUNK`]-th entry of `names` starts: a query's first pass splits the
    /// pool there ([`Index::match_names`]).
    ///
    /// [`NAME_CHUNK`]: storage::NAME_CHUNK
    name_marks: Column<u32>,
    /// Entries in `names`.
    name_count: usize,
    /// Build start time (Unix seconds).
    built_at: u64,
    /// Journal position per root before walking (only with the background service); the next
    /// start replays changes from here.
    cursors: Vec<Option<Cursor>>,
    /// Whether build folders were skipped (a settings change invalidates the save).
    skipped_build_dirs: bool,
    /// Exclusions used for the build ([`BuildRules::fingerprint`]; 0 for none).
    excluded_hash: u32,
    /// Build-time only: one node per distinct name, found by [`name_hash`], so each name is
    /// stored once in the pool. Holds just the node id (4 bytes a name; a map keyed by the hash
    /// would take 16). Dropped after the build.
    dedup: Option<hashbrown::HashTable<u32>>,
    /// Each folder's children, once the index is installed ([`Index::index_children`]).
    children: Option<Children>,
    /// What changed in the installed index since it was built, without a new one: items taken
    /// out (a bit per item) and folders left out or gone into again as the rules changed
    /// ([`gone`]).
    since: gone::Since,
    /// What a saved file of format 9 carries besides the columns, by tag ([`persist`]); what
    /// this version doesn't know is kept as read and written back.
    extensions: Vec<(u32, Vec<u8>)>,
    /// Only in a delta ([`Delta`]): the main index and its length. A node's parent below that
    /// length is the main index's item; from it on, the delta's own (less the length).
    base: Option<(Arc<Self>, u32)>,
}

/// Build progress: items listed so far.
#[derive(Default, Debug)]
pub struct BuildProgress {
    /// Items listed so far; updated from the walker threads.
    pub scanned: AtomicUsize,
    /// Items and name bytes of the index this build replaces (0 for a first build). Memory for
    /// about that much is set aside up front instead of growing into it.
    pub expected: (AtomicUsize, AtomicUsize),
    /// Folders a refresh took over from the old index without listing them (see
    /// [`Index::refresh`]).
    pub reused: AtomicUsize,
    /// Roots that couldn't be listed, by their place among the build's roots, and why.
    pub failed_roots: parking_lot::Mutex<Vec<(usize, RootFailure)>>,
    /// Set by the caller when there's no index to search yet: the walk then puts a copy of what
    /// it has so far in `partial` every few seconds.
    pub want_partial: AtomicBool,
    /// What the walk has so far (see `want_partial`); emptied when it ends.
    pub partial: parking_lot::Mutex<Option<Arc<Index>>>,
    /// Bytes the build may hold at most (0: no limit), set before it starts ([`build_budget`]):
    /// past it the build stops, so a rebuild can't take the whole system's memory (#1242).
    pub memory_budget: AtomicUsize,
    /// The build stopped at [`Self::memory_budget`]: what it made is incomplete, and the index it
    /// was to replace stays.
    pub over_budget: AtomicBool,
    /// Builds running now that share the memory there is with this one (the drives of one
    /// index set, each built by a service of its own): each may hold its part of
    /// [`Self::memory_budget`], as one build of all of them held the whole. Unset: alone.
    pub builds_now: std::sync::OnceLock<Arc<AtomicUsize>>,
}

impl BuildProgress {
    /// Whether a build holding `bytes` is past its [`Self::memory_budget`] (its part of it while
    /// other builds run, [`Self::builds_now`]); the first time, marks it [`Self::over_budget`].
    /// Asked as the build goes (each listed batch or folder), so it costs a comparison, no timer.
    pub(crate) fn past_budget(&self, bytes: usize) -> bool {
        let budget = self.memory_budget.load(Ordering::Relaxed);
        if budget == 0 {
            return false;
        }
        let builds = self
            .builds_now
            .get()
            .map_or(1, |n| n.load(Ordering::Relaxed).max(1));
        let budget = (budget / builds).max(1);
        if bytes <= budget {
            return false;
        }
        if !self.over_budget.swap(true, Ordering::Relaxed) {
            log::warn!(
                "global search: the build reached its memory budget ({} MB of {} MB), stopping it",
                bytes >> 20,
                budget >> 20
            );
        }
        true
    }
}

/// Least memory budget a rebuild gets when it replaces an index ([`build_budget`]).
const REBUILD_BUDGET_MIN: usize = 2 << 30;

/// The memory a build may use, asked once as it starts: half of what the system has free (in
/// memory, and to commit with the page file), so other programs keep the rest; and for a rebuild,
/// at most 8 times what the index it replaces holds (`replaced`, bytes), though 2 GB at least: a
/// drive doesn't grow eightfold between two builds. 0 (no limit) where memory can't be read.
pub fn build_budget(replaced: usize) -> usize {
    // For trying the limit out: the budget in MB.
    if let Some(mb) = std::env::var("ARKE_INDEX_BUDGET_MB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        return mb << 20;
    }
    budget_from(free_memory(), replaced)
}

/// [`build_budget`] with `free` bytes free.
fn budget_from(free: usize, replaced: usize) -> usize {
    if free == 0 {
        return 0;
    }
    let budget = free / 2;
    if replaced == 0 {
        budget
    } else {
        budget.min(replaced.saturating_mul(8).max(REBUILD_BUDGET_MIN))
    }
}

/// Memory free now: the smaller of free physical memory and what can still be committed. 0 where
/// it can't be read.
pub(crate) fn free_memory() -> usize {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).unwrap_or(0),
            ..MEMORYSTATUSEX::default()
        };
        // SAFETY: dwLength is set and the struct outlives the call.
        if unsafe { GlobalMemoryStatusEx(&raw mut status) }.is_ok() {
            let free = status.ullAvailPhys.min(status.ullAvailPageFile);
            return usize::try_from(free).unwrap_or(usize::MAX);
        }
    }
    0
}

/// Receives the items of [`Index::items_under`] one at a time. [`ControlFlow::Break`] stops the
/// pass.
pub type ItemSink<'a> = dyn FnMut(&TreeItem<'_>) -> std::ops::ControlFlow<()> + 'a;

/// An item of [`Index::items_under`] as the pass meets it. Borrowed, so handing one over costs no
/// allocation; [`Self::entry`] makes the entry a listing gives when that is wanted.
#[derive(Clone, Copy, Debug)]
pub struct TreeItem<'a> {
    /// Its path relative to the folder asked about (`sub\file.txt`).
    pub rel: &'a str,
    /// Its name: the end of `rel`.
    pub name: &'a str,
    /// File, folder or link.
    pub kind: EntryKind,
    /// Size in bytes (0 for a folder).
    pub size: u64,
    /// Last write time, if known.
    pub modified: Option<SystemTime>,
    /// The attributes a listing gives: the ones the Attributes column shows, Hidden as the index
    /// knows it, and for a cloud placeholder file the bit that says its contents aren't here.
    pub attributes: u32,
    /// The installed index that holds the item as it is now, and its id there: as long as that
    /// index is kept, [`Index::entry_of`] gives the same entry back, so what takes the items may
    /// keep 4 bytes of each instead of the item. `None` for an item changed or made since the
    /// build, and from a pass not asked through [`Index::items_under_kept`].
    pub kept: Option<(&'a Arc<Index>, u32)>,
}

impl TreeItem<'_> {
    /// The path of the folder it is in, relative like [`Self::rel`], with the separator after it
    /// (empty for an item of the folder asked about): `rel` is this followed by the name.
    pub fn folder_prefix(&self) -> &str {
        &self.rel[..self.rel.len() - self.name.len()]
    }

    /// The entry a listing gives for it.
    pub fn entry(&self) -> Entry {
        Entry::new(
            self.name,
            self.kind,
            self.size,
            self.modified,
            self.attributes,
        )
    }
}

/// What [`Index::items_under`] has below a folder besides the items it handed over.
#[derive(Clone, Debug, Default)]
pub struct IndexedTree {
    /// Folders there whose contents the index doesn't have (build folders with "skip build
    /// folders", exclusions, hidden system folders), relative like the items: a search walks
    /// these itself. Snapshots and recycle bins aren't among them.
    pub unindexed: Vec<String>,
}

pub(crate) fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn to_system_time(secs: u32) -> Option<SystemTime> {
    (secs != 0).then(|| UNIX_EPOCH + Duration::from_secs(u64::from(secs)))
}

impl Index {
    /// Number of indexed items (files and folders).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// No items at all.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Bytes of the name pool (each distinct name once).
    pub fn name_bytes(&self) -> usize {
        self.names.len()
    }

    /// Root paths this index covers, in build order.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Items under each root (the root itself included), in the order of [`Self::roots`]; 0 for
    /// a root the build couldn't list. One pass over the nodes, so not for the UI thread.
    pub fn count_per_root(&self) -> Vec<usize> {
        // A parent always comes before its children, so each node's top folder is its parent's.
        let mut top: Vec<u32> = Vec::with_capacity(self.nodes.len());
        let mut tops: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        for (id, node) in self.nodes.iter().enumerate() {
            let id = u32::try_from(id).unwrap_or(u32::MAX);
            let parent = node.parent();
            let root = if parent == NO_PARENT {
                id
            } else {
                top.get(parent as usize).copied().unwrap_or(id)
            };
            top.push(root);
            if !self.is_gone(id) {
                *tops.entry(root).or_default() += 1;
            }
        }
        let mut counts = vec![0; self.roots.len()];
        for (id, count) in tops {
            let path = self.path_of(id);
            if let Some(i) = self.roots.iter().position(|r| crate::path::same(r, &path)) {
                counts[i] += count;
            }
        }
        counts
    }

    /// When building this index started.
    pub fn built_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.built_at)
    }

    /// This index, stamped as built a second after `before` at least (the one it replaces, when
    /// both were built within one second or the clock went back): the newer of two saved files
    /// is always the one loaded at the next start.
    #[must_use]
    pub fn built_after(mut self, before: SystemTime) -> Self {
        let before = unix_secs(before);
        if self.built_at <= before {
            self.built_at = before + 1;
        }
        self
    }

    /// Whether build folders were skipped.
    pub const fn skipped_build_dirs(&self) -> bool {
        self.skipped_build_dirs
    }

    /// Exclusion list fingerprint at build time (see [`BuildRules::fingerprint`]).
    pub const fn excluded_hash(&self) -> u32 {
        self.excluded_hash
    }

    /// Journal position of root `i` before the build.
    pub fn cursor(&self, i: usize) -> Option<Cursor> {
        self.cursors.get(i).copied().flatten()
    }

    /// Records each root's journal position before the build (same order as `roots`).
    #[must_use]
    pub fn with_cursors(mut self, cursors: Vec<Option<Cursor>>) -> Self {
        self.cursors = cursors;
        self
    }

    /// Approximate heap usage in bytes (mapped parts not counted).
    pub const fn heap_bytes(&self) -> usize {
        self.names.heap_capacity()
            + self.nodes.heap_capacity() * size_of::<Node>()
            + self.sizes.heap_capacity() * 4
            + self.big_ids.heap_capacity() * 4
            + self.big_sizes.heap_capacity() * 8
            + self.mtimes.heap_capacity() * 4
            + self.attrs.heap_capacity()
            + self.name_marks.heap_capacity() * 4
            + self.skipped_ids.heap_capacity() * 4
            + self.skipped.heap_capacity() * 8
    }

    /// Bytes of its data, held in memory or mapped from its file: about what building it again
    /// takes ([`build_budget`]).
    pub fn size_bytes(&self) -> usize {
        self.names.len()
            + self.nodes.len() * size_of::<Node>()
            + self.sizes.len() * 4
            + self.big_ids.len() * 4
            + self.big_sizes.len() * 8
            + self.mtimes.len() * 4
            + self.attrs.len()
            + self.name_marks.len() * 4
            + self.skipped_ids.len() * 4
            + self.skipped.len() * 8
    }

    /// What a build in progress holds: [`Self::heap_bytes`] plus its name dedup table.
    fn building_bytes(&self) -> usize {
        self.heap_bytes()
            + self
                .dedup
                .as_ref()
                .map_or(0, |d| d.capacity() * size_of::<u32>())
    }

    fn name(&self, node: &Node) -> &str {
        name_entry(&self.names, node.name).unwrap_or("")
    }

    /// Size in bytes of item `i`.
    fn size(&self, i: usize) -> u64 {
        self.sizes().get(i)
    }

    /// The size columns as plain slices (resolve once, then look up many).
    fn sizes(&self) -> Sizes<'_> {
        Sizes {
            small: &self.sizes,
            big_ids: &self.big_ids,
            big: &self.big_sizes,
        }
    }

    /// Appends item `id`'s size (ids come in ascending order, so `big_ids` stays sorted).
    fn push_size(&mut self, id: u32, size: u64) {
        match u32::try_from(size) {
            Ok(small) if small != SIZE_BIG => self.sizes.push(small),
            _ => {
                self.sizes.push(SIZE_BIG);
                self.big_ids.push(id);
                self.big_sizes.push(size);
            }
        }
    }

    /// [`Self::push_item`] with no attributes but Hidden (from `flags`).
    fn push(&mut self, parent: u32, name: &str, flags: u8, size: u64, mtime: u32) -> Option<u32> {
        let attrs = if flags & FLAG_HIDDEN != 0 {
            attr_byte(ATTR_HIDDEN)
        } else {
            0
        };
        self.push_item(parent, name, flags, size, mtime, attrs)
    }

    /// Adds an item: its node, size, time and attribute byte ([`attr_byte`]).
    fn push_item(
        &mut self,
        parent: u32,
        name: &str,
        flags: u8,
        size: u64,
        mtime: u32,
        attrs: u8,
    ) -> Option<u32> {
        if self.nodes.len() >= MAX_ITEMS || name.len() > NAME_MAX {
            return None;
        }
        let id = u32::try_from(self.nodes.len()).ok()?;
        let name_start = self.name_start(id, name)?;
        self.nodes.push(Node::new(parent, name_start, flags));
        self.push_size(id, size);
        self.mtimes.push(mtime);
        self.attrs.push(attrs);
        Some(id)
    }

    /// Where `name`'s pool entry starts for item `id`: the one the pool has (found through the
    /// dedup table, while there is one) or a new one.
    fn name_start(&mut self, id: u32, name: &str) -> Option<u32> {
        // Repeated names (`index.js`, `package.json`, `mod.rs`...) are stored once in the pool,
        // which saves more than half on a developer's disk.
        let start = if let Some(dedup) = self.dedup.as_mut() {
            let (nodes, names) = (&*self.nodes, &*self.names);
            let name_of = |id: u32| name_entry(names, nodes[id as usize].name).unwrap_or("");
            match dedup.entry(
                name_hash(name),
                |&id| name_of(id) == name,
                |&id| name_hash(name_of(id)),
            ) {
                hashbrown::hash_table::Entry::Occupied(known) => nodes[*known.get() as usize].name,
                hashbrown::hash_table::Entry::Vacant(slot) => {
                    let start = u32::try_from(names.len()).ok()?;
                    slot.insert(id);
                    push_name(
                        &mut self.names,
                        &mut self.name_marks,
                        &mut self.name_count,
                        name,
                    );
                    start
                }
            }
        } else {
            let start = u32::try_from(self.names.len()).ok()?;
            push_name(
                &mut self.names,
                &mut self.name_marks,
                &mut self.name_count,
                name,
            );
            start
        };
        Some(start)
    }

    /// Changes item `id` in place (a delta's: its columns are its own): its name when spelled
    /// otherwise, flags, size, time and attribute byte. `None` when the name is too long.
    fn set_item(
        &mut self,
        id: u32,
        name: &str,
        flags: u8,
        size: u64,
        mtime: u32,
        attrs: u8,
    ) -> Option<()> {
        let i = id as usize;
        let node = *self.nodes.get(i)?;
        let name_start = if self.name(&node) == name {
            node.name
        } else {
            if name.len() > NAME_MAX {
                return None;
            }
            self.name_start(id, name)?
        };
        self.nodes.owned()[i] = Node::new(node.parent(), name_start, flags);
        self.set_size(id, size);
        self.mtimes.owned()[i] = mtime;
        self.attrs.owned()[i] = attrs;
        Some(())
    }

    /// Puts item `id` (a delta's) in folder `parent`, a global id (a folder moved).
    fn set_parent(&mut self, id: u32, parent: u32) {
        let i = id as usize;
        if let Some(&node) = self.nodes.get(i) {
            self.nodes.owned()[i] = Node::new(parent, node.name, node.flags());
        }
    }

    /// Sets item `id`'s size in place, moving it in or out of the big sizes as it needs.
    fn set_size(&mut self, id: u32, size: u64) {
        let i = id as usize;
        let small = u32::try_from(size).ok().filter(|&s| s != SIZE_BIG);
        let at = self.big_ids.binary_search(&id);
        match (small, at) {
            (Some(small), Err(_)) => self.sizes.owned()[i] = small,
            (Some(small), Ok(k)) => {
                self.sizes.owned()[i] = small;
                self.big_ids.owned().remove(k);
                self.big_sizes.owned().remove(k);
            }
            (None, Ok(k)) => self.big_sizes.owned()[k] = size,
            (None, Err(k)) => {
                self.sizes.owned()[i] = SIZE_BIG;
                self.big_ids.owned().insert(k, id);
                self.big_sizes.owned().insert(k, size);
            }
        }
    }

    /// Full path of item `id`. In a delta ([`Delta`]) `id` is its own; its items' parents below
    /// the main index's length are the main index's, and the path goes on there.
    pub fn path_of(&self, id: u32) -> PathBuf {
        let mut parts = Vec::new();
        let mut cur = id;
        while let Some(node) = self.nodes.get(cur as usize) {
            parts.push(self.name(node));
            let parent = node.parent();
            if parent == NO_PARENT {
                break;
            }
            match &self.base {
                Some((main, len)) if parent < *len => {
                    let mut path = main.path_of(parent);
                    path.extend(parts.iter().rev());
                    return path;
                }
                Some((_, len)) => cur = parent - len,
                None => cur = parent,
            }
        }
        parts.iter().rev().collect()
    }

    /// Path of folder `parent`, a node's parent: in a delta, one of the main index's or its own.
    fn parent_path(&self, parent: u32) -> PathBuf {
        match &self.base {
            Some((main, len)) if parent < *len => main.path_of(parent),
            Some((_, len)) => self.path_of(parent - len),
            None => self.path_of(parent),
        }
    }
}

/// A watched change after the background stat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Folder (or link to a folder).
    pub is_dir: bool,
    /// Has the Hidden attribute.
    pub hidden: bool,
    /// A cloud placeholder file whose contents aren't on this device.
    pub cloud: bool,
    /// The attributes the Attributes column shows, as the index keeps them ([`attr_byte`]).
    pub attrs: u8,
    /// Size in bytes (0 for folders).
    pub size: u64,
    /// Unix seconds, 0 if unknown.
    pub modified: u64,
}

impl Seen {
    /// Captures the fields the index needs from a stat result.
    pub fn of(entry: &Entry) -> Self {
        let is_dir = entry.is_dir_like();
        Self {
            is_dir,
            hidden: entry.is_hidden(),
            cloud: cloud_file(entry),
            attrs: attr_byte(entry.attributes),
            size: if is_dir { 0 } else { entry.size },
            modified: entry.modified.map_or(0, unix_secs),
        }
    }
}

/// Letter-case-insensitive name comparison (NTFS names are case-insensitive).
fn eq_ignore_case(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || (!a.is_ascii() && a.to_lowercase() == b.to_lowercase())
}

/// Components of `path` below `base` (any letter case), `None` if it isn't below it.
fn rel_components(path: &Path, base: &Path) -> Option<Vec<String>> {
    let mut path = path.components();
    for part in base.components() {
        let other = path.next()?;
        if !eq_ignore_case(
            &part.as_os_str().to_string_lossy(),
            &other.as_os_str().to_string_lossy(),
        ) {
            return None;
        }
    }
    Some(
        path.map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect(),
    )
}

/// Roots for log lines (`C:\, D:\`).
pub fn roots_label(roots: &[PathBuf]) -> String {
    roots
        .iter()
        .map(|r| r.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the walk enters this folder: only plain folders. Not symlinks/junctions (cycles or
/// duplicates), not cloud placeholder folders (listing recalls from the cloud), not
/// hidden+system folders or the recycle bin.
pub fn descends_into(entry: &Entry) -> bool {
    lists_into(entry) && !entry.is_cloud_placeholder()
}

/// Whether a whole-volume listing (the index service reads the NTFS MFT) keeps what is inside
/// this folder: the same folders as [`descends_into`] plus cloud placeholder folders (OneDrive,
/// Dropbox). The listing only reads file system metadata, so nothing is fetched from the cloud,
/// and the placeholders inside are found by name like any other item (#827).
pub fn lists_into(entry: &Entry) -> bool {
    entry.kind == EntryKind::Dir
        && !is_skipped_dir(&entry.sort_key)
        && (!entry.is_hidden() || !entry.is_system())
}

/// Whether a watched path is recorded: inside the indexed roots and not in a skipped system
/// folder (e.g. a file moved to the recycle bin).
pub fn is_indexable(roots: &[PathBuf], path: &Path) -> bool {
    roots.iter().any(|r| path.starts_with(r))
        && !path.components().any(|c| {
            let c = c.as_os_str().to_string_lossy().to_lowercase();
            is_skipped_dir(&c)
        })
}

#[cfg(test)]
mod tests;
