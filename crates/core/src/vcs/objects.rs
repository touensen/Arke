// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Reading Git's objects: the last commit's folders, which tell what the index has that isn't
//! committed yet. Single ones (`objects/ab/cdef...`) and packs (with version 2 indexes, the only
//! kind written since 2008).

use std::collections::HashSet;
use std::io::{Read, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use flate2::read::ZlibDecoder;

use super::git::Oid;
use super::led;
use crate::fs::{Fs, ReadSeek};

/// Longest object read. Only commits and folders are, which are far smaller; it keeps a broken
/// one from filling the memory.
const MAX_OBJECT: u64 = 256 * 1024 * 1024;

/// What an object is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Commit,
    Tree,
    Blob,
    Tag,
}

/// One item of a folder in a commit.
#[derive(Debug)]
pub(super) struct TreeItem {
    pub(super) mode: u32,
    pub(super) name: String,
    pub(super) oid: Oid,
}

impl TreeItem {
    pub(super) const fn is_folder(&self) -> bool {
        self.mode == 0o040_000
    }

    /// Another repository, at one of its commits.
    pub(super) const fn is_submodule(&self) -> bool {
        self.mode == 0o160_000
    }
}

struct Pack {
    index: Box<dyn ReadSeek>,
    /// The pack itself, opened when first read from.
    objects: Option<Box<dyn ReadSeek>>,
    path: PathBuf,
    /// How many objects it has.
    count: u64,
}

/// A repository's objects.
pub(super) struct Objects<'a> {
    fs: &'a dyn Fs,
    /// Its `objects` folder, and the ones it borrows from.
    folders: Vec<PathBuf>,
    packs: Vec<Pack>,
    /// How many bytes an id has.
    width: usize,
}

impl<'a> Objects<'a> {
    /// Those in the folder `objects`, for the working copy at `root`. `None` when they are borrowed
    /// from another server ([`led`]).
    pub(super) fn open(
        fs: &'a dyn Fs,
        root: &Path,
        objects: PathBuf,
        width: usize,
    ) -> Option<Self> {
        let mut folders = vec![objects];
        let mut at = 0;
        while let Some(folder) = folders.get(at) {
            let borrowed = folder.join("info").join("alternates");
            if let Ok(text) = fs.read(&borrowed, u64::MAX) {
                let more: Option<Vec<PathBuf>> = String::from_utf8_lossy(&text)
                    .lines()
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(|line| led(root, folder, line))
                    .collect();
                for folder in more? {
                    if !folders.contains(&folder) {
                        folders.push(folder);
                    }
                }
            }
            at += 1;
        }
        let packs = folders
            .iter()
            .map(|folder| folder.join("pack"))
            .filter_map(|folder| {
                let listing = fs.read_dir(&folder).ok()?;
                Some((folder, listing))
            })
            .flat_map(|(folder, listing)| {
                listing
                    .flatten()
                    // Reading one kept in the cloud would download it.
                    .filter(|entry| entry.extension() == "idx" && !entry.is_cloud_placeholder())
                    .map(move |entry| folder.join(&*entry.name))
                    .collect::<Vec<_>>()
            })
            .filter_map(|index| Pack::open(fs, &index))
            .collect();
        Some(Self {
            fs,
            folders,
            packs,
            width,
        })
    }

    /// The object `oid`, whole.
    pub(super) fn read(&mut self, oid: Oid) -> Option<(Kind, Vec<u8>)> {
        if let Some(found) = self.read_single(oid) {
            return Some(found);
        }
        let (pack, offset) = self.find(oid)?;
        self.read_packed(pack, offset)
    }

    /// The items of the folder `oid`.
    pub(super) fn tree(&mut self, oid: Oid) -> Option<Vec<TreeItem>> {
        let (Kind::Tree, bytes) = self.read(oid)? else {
            return None;
        };
        let mut items = Vec::new();
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            let space = memchr::memchr(b' ', rest)?;
            let mode = u32::from_str_radix(std::str::from_utf8(&rest[..space]).ok()?, 8).ok()?;
            rest = &rest[space + 1..];
            let end = memchr::memchr(0, rest)?;
            let name = String::from_utf8_lossy(&rest[..end]).into_owned();
            rest = &rest[end + 1..];
            let oid = Oid::from_bytes(rest.get(..self.width)?)?;
            rest = &rest[self.width..];
            items.push(TreeItem { mode, name, oid });
        }
        Some(items)
    }

    /// The top folder of the commit `oid`.
    pub(super) fn tree_of_commit(&mut self, oid: Oid) -> Option<Oid> {
        let (Kind::Commit, bytes) = self.read(oid)? else {
            return None;
        };
        let line = bytes.split(|&b| b == b'\n').next()?;
        Oid::from_hex(std::str::from_utf8(line.strip_prefix(b"tree ")?).ok()?)
    }

    fn read_single(&self, oid: Oid) -> Option<(Kind, Vec<u8>)> {
        let hex = oid.hex();
        let file = self
            .folders
            .iter()
            .find_map(|folder| self.fs.open(&folder.join(&hex[..2]).join(&hex[2..])).ok())?;
        let mut bytes = Vec::new();
        ZlibDecoder::new(file)
            .take(MAX_OBJECT)
            .read_to_end(&mut bytes)
            .ok()?;
        let end = memchr::memchr(0, &bytes)?;
        let head = std::str::from_utf8(&bytes[..end]).ok()?;
        let kind = match head.split(' ').next()? {
            "commit" => Kind::Commit,
            "tree" => Kind::Tree,
            "blob" => Kind::Blob,
            "tag" => Kind::Tag,
            _ => return None,
        };
        bytes.drain(..=end);
        Some((kind, bytes))
    }

    /// Which pack has `oid`, and where in it.
    fn find(&mut self, oid: Oid) -> Option<(usize, u64)> {
        let width = self.width;
        self.packs
            .iter_mut()
            .enumerate()
            .find_map(|(at, pack)| Some((at, pack.find(oid, width)?)))
    }

    /// The object at `offset` of the pack `pack`: a whole one, or changes to another one, which
    /// may be changes too.
    fn read_packed(&mut self, pack: usize, offset: u64) -> Option<(Kind, Vec<u8>)> {
        let mut changes = Vec::new();
        let mut seen = HashSet::new();
        let mut at = (pack, offset);
        let (kind, mut bytes) = loop {
            // A broken pack could have an object made from itself.
            if !seen.insert(at) {
                return None;
            }
            match self.packs[at.0].read(self.fs, at.1, self.width)? {
                Packed::Whole(kind, bytes) => break (kind, bytes),
                Packed::ChangesAt(base, bytes) => {
                    changes.push(bytes);
                    at.1 = base;
                }
                Packed::ChangesOf(base, bytes) => {
                    changes.push(bytes);
                    match self.find(base) {
                        Some(found) => at = found,
                        None => break self.read_single(base)?,
                    }
                }
            }
        };
        for change in changes.iter().rev() {
            bytes = changed(&bytes, change)?;
        }
        Some((kind, bytes))
    }
}

/// An object as a pack has it.
enum Packed {
    Whole(Kind, Vec<u8>),
    /// Changes to the object at an offset of the same pack.
    ChangesAt(u64, Vec<u8>),
    /// Changes to the object of an id.
    ChangesOf(Oid, Vec<u8>),
}

/// What an index starts with: its mark, and version 2.
const INDEX_HEAD: [u8; 8] = [0xff, b't', b'O', b'c', 0, 0, 0, 2];
/// Its table of how many ids start with each byte or a lower one.
const FANOUT: u64 = 256 * 4;

fn read_at<const N: usize>(file: &mut dyn ReadSeek, at: u64) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

impl Pack {
    fn open(fs: &dyn Fs, index: &Path) -> Option<Self> {
        let mut file = fs.open(index).ok()?;
        (read_at::<8>(&mut *file, 0)? == INDEX_HEAD).then_some(())?;
        let count = u32::from_be_bytes(read_at(&mut *file, 8 + FANOUT - 4)?);
        Some(Self {
            index: file,
            objects: None,
            path: index.with_extension("pack"),
            count: count.into(),
        })
    }

    /// Where in the pack `oid` is.
    fn find(&mut self, oid: Oid, width: usize) -> Option<u64> {
        let index = &mut *self.index;
        let first = u64::from(oid.bytes()[0]);
        let mut low = if first == 0 {
            0
        } else {
            u64::from(u32::from_be_bytes(read_at(index, 8 + (first - 1) * 4)?))
        };
        let mut high = u64::from(u32::from_be_bytes(read_at(index, 8 + first * 4)?));
        let ids = 8 + FANOUT;
        let wide = width as u64;
        let mut id = vec![0; width];
        while low < high {
            let middle = u64::midpoint(low, high);
            index.seek(SeekFrom::Start(ids + middle * wide)).ok()?;
            index.read_exact(&mut id).ok()?;
            match id.as_slice().cmp(oid.bytes()) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => {
                    // The ids are followed by a checksum of each, and the offsets.
                    let offsets = ids + self.count * (wide + 4);
                    let offset = u32::from_be_bytes(read_at(index, offsets + middle * 4)?);
                    // Past 2 GB it is a place in a list of longer ones.
                    if offset & 0x8000_0000 == 0 {
                        return Some(offset.into());
                    }
                    let long = offsets + self.count * 4 + u64::from(offset & 0x7fff_ffff) * 8;
                    return Some(u64::from_be_bytes(read_at(index, long)?));
                }
            }
        }
        None
    }

    fn read(&mut self, fs: &dyn Fs, offset: u64, width: usize) -> Option<Packed> {
        if self.objects.is_none() {
            if fs.stat(&self.path).ok()?.is_cloud_placeholder() {
                return None;
            }
            self.objects = Some(fs.open(&self.path).ok()?);
        }
        let file = self.objects.as_mut()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut byte = next(file)?;
        let kind = (byte >> 4) & 7;
        let mut size = u64::from(byte & 15);
        let mut shift = 4;
        while byte & 0x80 != 0 {
            byte = next(file)?;
            size |= u64::from(byte & 0x7f).checked_shl(shift)?;
            shift += 7;
        }
        if size > MAX_OBJECT {
            return None;
        }
        let packed: Box<dyn FnOnce(Vec<u8>) -> Packed> = match kind {
            1 => Box::new(|bytes| Packed::Whole(Kind::Commit, bytes)),
            2 => Box::new(|bytes| Packed::Whole(Kind::Tree, bytes)),
            3 => Box::new(|bytes| Packed::Whole(Kind::Blob, bytes)),
            4 => Box::new(|bytes| Packed::Whole(Kind::Tag, bytes)),
            6 => {
                let base = offset.checked_sub(backwards(|| next(file))?)?;
                Box::new(move |bytes| Packed::ChangesAt(base, bytes))
            }
            7 => {
                let mut id = vec![0; width];
                file.read_exact(&mut id).ok()?;
                let base = Oid::from_bytes(&id)?;
                Box::new(move |bytes| Packed::ChangesOf(base, bytes))
            }
            _ => return None,
        };
        let mut bytes = Vec::new();
        ZlibDecoder::new(&mut *file)
            .take(size)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() as u64 == size).then(|| packed(bytes))
    }
}

fn next(file: &mut dyn ReadSeek) -> Option<u8> {
    let mut byte = [0];
    file.read_exact(&mut byte).ok()?;
    Some(byte[0])
}

/// A number of the kind that tells how far back a pack's object is made from, and how much of the
/// last path an index entry drops: seven bits a byte, the highest first, each further byte
/// counting from one.
pub(super) fn backwards(mut next: impl FnMut() -> Option<u8>) -> Option<u64> {
    let mut byte = next()?;
    let mut value = u64::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        byte = next()?;
        value = value
            .checked_add(1)?
            .checked_mul(128)?
            .checked_add(u64::from(byte & 0x7f))?;
    }
    Some(value)
}

/// `base` with the changes `change` made to it.
fn changed(base: &[u8], change: &[u8]) -> Option<Vec<u8>> {
    let mut rest = change.iter().copied();
    let from = size(&mut rest)?;
    let to = size(&mut rest)?;
    if from != base.len() as u64 || to > MAX_OBJECT {
        return None;
    }
    let mut made = Vec::new();
    while let Some(op) = rest.next() {
        if op & 0x80 != 0 {
            // A piece of the base: which bytes of its place and length follow.
            let mut number = |bits: std::ops::Range<u8>| {
                let first = bits.start;
                bits.filter(|bit| op & (1 << bit) != 0)
                    .try_fold(0_usize, |number, bit| {
                        Some(number | usize::from(rest.next()?) << (8 * (bit - first)))
                    })
            };
            let at = number(0..4)?;
            let len = match number(4..7)? {
                0 => 0x10000,
                len => len,
            };
            made.extend_from_slice(base.get(at..at.checked_add(len)?)?);
        } else if op != 0 {
            let start = made.len();
            made.extend(rest.by_ref().take(op.into()));
            (made.len() - start == usize::from(op)).then_some(())?;
        } else {
            return None;
        }
        if made.len() as u64 > to {
            return None;
        }
    }
    (made.len() as u64 == to).then_some(made)
}

/// A length in a list of changes: seven bits a byte, the lowest first.
fn size(bytes: &mut impl Iterator<Item = u8>) -> Option<u64> {
    let mut value = 0;
    let mut shift = 0;
    loop {
        let byte = bytes.next()?;
        value |= u64::from(byte & 0x7f).checked_shl(shift)?;
        shift += 7;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
}
