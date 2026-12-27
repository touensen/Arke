// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A Git repository's records: the index (what the working copy was when Git last looked, and what
//! the next commit will have), the last commit's folders, and the ignore files.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use super::objects::{Objects, backwards};
use super::{
    Folder, Look, Recorded, Stamp, Submodule, Told, Tracked, Tree, Unread, VcsScan, VcsStatus,
    folder_in, is_below, is_records, join, led, nanos_of, read_if_there, split,
};
use crate::entry::{Entry, EntryKind};
use crate::fs::Fs;

/// An object's id: a SHA-1, or a SHA-256 in the repositories made with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Oid {
    bytes: [u8; 32],
    long: bool,
}

/// How long the two kinds are.
const SHA1: usize = 20;
const SHA256: usize = 32;

impl Oid {
    pub(super) fn from_bytes(id: &[u8]) -> Option<Self> {
        let mut bytes = [0; SHA256];
        matches!(id.len(), SHA1 | SHA256).then(|| bytes[..id.len()].copy_from_slice(id))?;
        Some(Self {
            bytes,
            long: id.len() == SHA256,
        })
    }

    pub(super) fn from_hex(hex: &str) -> Option<Self> {
        Self::from_bytes(&crate::format::from_hex(hex.trim())?)
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes[..if self.long { SHA256 } else { SHA1 }]
    }

    pub(super) fn hex(&self) -> String {
        crate::format::hex(self.bytes())
    }

    /// The id of `content` as a file, of the kind `like` is.
    pub(super) fn of_blob(like: Self, content: &[u8]) -> Self {
        let mut hasher = BlobHasher::new(like, content.len() as u64);
        hasher.update(content);
        hasher.finish()
    }
}

/// Makes the id of a file's content.
pub(super) enum BlobHasher {
    Sha1(Sha1),
    Sha256(Sha256),
}

impl BlobHasher {
    pub(super) fn new(like: Oid, size: u64) -> Self {
        let mut hasher = if like.long {
            Self::Sha256(Sha256::new())
        } else {
            Self::Sha1(Sha1::new())
        };
        hasher.update(format!("blob {size}\0").as_bytes());
        hasher
    }

    pub(super) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(hasher) => hasher.update(bytes),
            Self::Sha256(hasher) => hasher.update(bytes),
        }
    }

    pub(super) fn finish(self) -> Oid {
        match self {
            Self::Sha1(hasher) => {
                let mut bytes = [0; SHA256];
                bytes[..SHA1].copy_from_slice(&hasher.finalize());
                Oid { bytes, long: false }
            }
            Self::Sha256(hasher) => Oid {
                bytes: hasher.finalize().into(),
                long: true,
            },
        }
    }
}

/// What Git LFS keeps in the repository for a file `size` long whose SHA-256 is `hash`.
pub(super) fn lfs_pointer(hash: &[u8], size: u64) -> String {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {size}\n",
        crate::format::hex(hash)
    )
}

/// The folder with the records of the working copy at `root`, whose `.git` is `entry`: the folder
/// itself, or the one the file names (a further working copy of a repository, or a submodule).
pub(super) fn records(
    fs: &dyn Fs,
    root: &Path,
    git: PathBuf,
    entry: &Entry,
) -> Result<Option<PathBuf>, Unread> {
    if entry.kind != EntryKind::File {
        return Ok(Some(git));
    }
    let text = fs.read_head(&git, 64 * 1024).map_err(|_why| Unread)?;
    let named = std::str::from_utf8(&text)
        .ok()
        .and_then(|text| text.lines().next()?.strip_prefix("gitdir:"));
    Ok(named.and_then(|named| led(root, root, named.trim())))
}

/// A value of the repository's own settings: `key` under `[section]`, both in lowercase.
fn setting(config: &str, section: &str, key: &str) -> Option<String> {
    let mut here = false;
    let mut found = None;
    for line in config.lines().map(str::trim) {
        if let Some(head) = line.strip_prefix('[') {
            here = head
                .split(']')
                .next()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case(section));
        } else if here
            && let Some((name, value)) = line.split_once('=')
            && name.trim().eq_ignore_ascii_case(key)
        {
            found = Some(value.trim().to_ascii_lowercase());
        }
    }
    found
}

/// What was read of a repository, for all folders looked at in it.
pub(super) struct Repository<'a> {
    /// The top of the working copy.
    root: PathBuf,
    records: PathBuf,
    /// Where its objects, branches and settings are: a further working copy shares them.
    shared: PathBuf,
    /// How many bytes an id has.
    width: usize,
    /// See [`Tracked::runs`].
    runs_known: bool,
    /// The index as it is in the file, and when that was written; `None` with nothing added yet.
    index: Option<(Vec<u8>, Option<i128>)>,
    /// The last commit and the objects to read it with, unless it can't be told.
    last: Option<(Last, Objects<'a>)>,
}

impl<'a> Repository<'a> {
    /// Reads the `records` of the working copy at `root`. `None` when they lead to another server
    /// ([`led`]), when reading them would download them, or when they are of no working copy: a
    /// repository kept for its further working copies alone.
    pub(super) fn open(
        fs: &'a dyn Fs,
        root: &Path,
        records: PathBuf,
    ) -> Result<Option<Self>, Unread> {
        let shared = match read_if_there(fs, &records.join("commondir"))? {
            Some(to) => std::str::from_utf8(&to)
                .ok()
                .and_then(|to| led(root, &records, to.trim())),
            None => Some(records.clone()),
        };
        let Some(shared) = shared else {
            return Ok(None);
        };
        let config = read_if_there(fs, &shared.join("config"))?
            .map_or_default(|text| String::from_utf8_lossy(&text).into_owned());
        if shared == records && setting(&config, "core", "bare").is_some_and(|bare| bare == "true")
        {
            return Ok(None);
        }
        let long =
            setting(&config, "extensions", "objectformat").is_some_and(|kind| kind == "sha256");
        let width = if long { SHA256 } else { SHA1 };
        let runs_known =
            cfg!(unix) && setting(&config, "core", "filemode").is_none_or(|value| value != "false");
        let at = records.join("index");
        let index = match fs.stat(&at) {
            Ok(entry) if entry.is_cloud_placeholder() => return Ok(None),
            Ok(entry) => {
                let bytes = fs.read(&at, u64::MAX).map_err(|_why| Unread)?;
                Some((bytes, entry.modified.map(nanos_of)))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(_) => return Err(Unread),
        };
        let last = match last_commit(fs, root, &records, &shared, &config) {
            Some(last) => {
                let Some(objects) = Objects::open(fs, root, shared.join("objects"), width) else {
                    return Ok(None);
                };
                Some((last, objects))
            }
            None => None,
        };
        Ok(Some(Self {
            root: root.to_path_buf(),
            records,
            shared,
            width,
            runs_known,
            index,
            last,
        }))
    }

    /// Whether these are the `records` of the working copy at `root`.
    pub(super) fn is(&self, root: &Path, records: &Path) -> bool {
        self.root == root && self.records == records
    }

    pub(super) fn scan(
        &mut self,
        look: &mut Look<'_>,
        dir: &Path,
        below: &str,
        entries: &[Entry],
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<Option<VcsScan>, Unread> {
        let Some(mut index) = self.index(look, below) else {
            return Ok(None);
        };
        if (look.stale)() {
            return Err(Unread);
        }
        // What can't be read tells nothing: what isn't committed yet goes unmarked then, and so
        // does what looks unchanged.
        let compared = self.last.as_mut().and_then(|(last, objects)| {
            let mut commit = Commit {
                look,
                objects,
                known: &index.known,
            };
            commit.compare(&mut index.tree, below, *last)
        });
        look.sure = compared.is_some();
        let ignored = Ignored::new(look, dir, &self.shared);
        let (fs, stale) = (look.fs, look.stale);
        let mut scan = VcsScan {
            records: Some(self.records.clone()),
            ..VcsScan::default()
        };
        look.marks(
            &index.tree,
            (dir, below),
            entries,
            &mut scan,
            &mut |path, entry| {
                !ignored.is(path, entry.kind == EntryKind::Dir)
                    && (entry.kind != EntryKind::Dir || ignored.holds_more(fs, path, stale))
            },
            told,
        )
        .ok_or(Unread)?;
        Ok(Some(scan))
    }

    /// What the index has of the folder `below`. `None` when it makes no sense.
    fn index(&self, look: &Look<'_>, below: &str) -> Option<Index> {
        let Some((bytes, written)) = &self.index else {
            return Some(Index::default());
        };
        let reading = Reading {
            look,
            below,
            width: self.width,
            written: *written,
            runs_known: self.runs_known,
        };
        reading.index(bytes)
    }

    /// What the working copy is as a whole ([`super::whole`]).
    pub(super) fn whole(
        &mut self,
        look: &mut Look<'_>,
        at: Option<Oid>,
    ) -> Result<Option<VcsStatus>, Unread> {
        let head = match &self.last {
            Some((Last::Commit(head), _)) => Some(*head),
            _ => None,
        };
        if let (Some(head), Some(at)) = (head, at)
            && head != at
        {
            return Ok(Some(VcsStatus::Modified));
        }
        let Some(index) = self.index(look, "") else {
            return Ok(None);
        };
        if (look.stale)() {
            return Err(Unread);
        }
        let same = self.last.as_mut().and_then(|(last, objects)| {
            let mut commit = Commit {
                look,
                objects,
                known: &index.known,
            };
            commit.has(&index.tree, *last)
        });
        // Without a commit there is none another repository could have it at.
        look.sure = same.is_some() && (at.is_none() || head.is_some());
        let known = (same == Some(false)).then_some(VcsStatus::Modified);
        Ok(look.folder(&index.tree, "", &self.root, known))
    }
}

/// What the index has of the part of the working copy looked at.
#[derive(Default)]
struct Index {
    tree: Tree,
    /// The ids of folders as the next commit would have them, for those without a change since
    /// Git last worked them out.
    known: HashMap<String, Oid>,
}

struct Reading<'l, 'a> {
    look: &'l Look<'a>,
    /// Only what is in or below this folder is kept.
    below: &'l str,
    width: usize,
    /// When the index was written.
    written: Option<i128>,
    runs_known: bool,
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*bytes.get(at..)?.first_chunk()?))
}

impl Reading<'_, '_> {
    /// `path` as [`Tree`] names it, if it is in the part looked at.
    fn within(&self, path: &[u8]) -> Option<String> {
        // Most of a big index is elsewhere: told by its bytes, before a name is made of it.
        let below = self.below.as_bytes();
        let folds = self.look.folds;
        let start = &path[..path.len().min(below.len() + 1)];
        // In another case, letters beyond ASCII may be longer or shorter: only the name tells.
        if !below.is_empty() && (!folds || start.is_ascii()) {
            let (end, folder) = start.split_last()?;
            let same = if folds {
                folder.eq_ignore_ascii_case(below)
            } else {
                folder == below
            };
            if *end != b'/' || !same {
                return None;
            }
        }
        let key = self.look.fold(&String::from_utf8_lossy(path));
        is_below(&key, self.below).then_some(key)
    }

    fn index(&self, bytes: &[u8]) -> Option<Index> {
        bytes.starts_with(b"DIRC").then_some(())?;
        let version = number(bytes, 4)?;
        let count = number(bytes, 8)?;
        if !(2..=4).contains(&version) {
            return None;
        }
        let mut index = Index::default();
        let mut at = 12;
        let mut path = Vec::new();
        for _ in 0..count {
            let entry = bytes.get(at..)?;
            let mode = number(entry, 24)?;
            let oid = Oid::from_bytes(entry.get(40..40 + self.width)?)?;
            let mut name = 40 + self.width + 2;
            let flags = u16::from_be_bytes(*entry.get(name - 2..)?.first_chunk()?);
            let mut extended = 0;
            if flags & 0x4000 != 0 && version > 2 {
                extended = u16::from_be_bytes(*entry.get(name..)?.first_chunk()?);
                name += 2;
            }
            if version == 4 {
                // Only what differs from the path before is there.
                let mut from = entry.get(name..)?.iter().copied();
                let before = from.len();
                let drop = usize::try_from(backwards(|| from.next())?).ok()?;
                name += before - from.len();
                path.truncate(path.len().checked_sub(drop)?);
            } else {
                path.clear();
            }
            let end = name + memchr::memchr(0, entry.get(name..)?)?;
            path.extend_from_slice(&entry[name..end]);
            at += if version == 4 {
                end + 1
            } else {
                // Padded to a multiple of eight, with one zero at least.
                (end + 8) & !7
            };
            self.keep(&mut index, &path, mode, oid, (flags, extended), entry)?;
        }
        let end = bytes.len().checked_sub(self.width)?;
        while at + 8 <= end {
            let name = &bytes[at..at + 4];
            let len = usize::try_from(number(bytes, at + 4)?).ok()?;
            let content = bytes.get(at + 8..at + 8 + len)?;
            match name {
                b"TREE" => self.known_folders(&mut index, content)?,
                // The rest of the index is in another file: what is here isn't all of it.
                b"link" => return None,
                _ => {}
            }
            at += 8 + len;
        }
        Some(index)
    }

    fn keep(
        &self,
        index: &mut Index,
        path: &[u8],
        mode: u32,
        oid: Oid,
        (flags, extended): (u16, u16),
        entry: &[u8],
    ) -> Option<()> {
        let Some(path) = self.within(path) else {
            return Some(());
        };
        let path = path.trim_end_matches('/');
        let (parent, name) = split(path);
        if path == self.below || path.is_empty() {
            return Some(());
        }
        let folder = folder_in(&mut index.tree, self.below, parent);
        let conflicted = (flags & 0x3000 != 0).then_some(VcsStatus::Conflicted);
        // Told to be taken as unchanged, or left out of the working copy.
        let left_out = extended & 0x4000 != 0;
        let let_be = left_out || flags & 0x8000 != 0;
        match mode & 0o170_000 {
            // Another repository, at one of its commits: it has records of its own.
            0o160_000 => {
                folder.submodules.insert(
                    name.to_owned(),
                    Submodule {
                        recorded: oid,
                        status: conflicted,
                        let_be,
                        left_out,
                    },
                );
                return Some(());
            }
            // A folder left out of the working copy as a whole.
            0o040_000 => {
                folder.folders.entry(name.to_owned()).or_default();
                index.known.insert(path.to_owned(), oid);
                return Some(());
            }
            _ => {}
        }
        let seconds = i128::from(number(entry, 8)?);
        let nanos = i128::from(number(entry, 12)?);
        let stamp = Stamp {
            nanos: seconds * 1_000_000_000 + nanos,
            // Some programs that write the index leave the fraction out.
            unit: if nanos == 0 { 1_000_000_000 } else { 1 },
        };
        // Changed in the moment the index was written, a file has the date it had before: the date
        // proves nothing then.
        let proves = seconds != 0 && self.written.is_some_and(|written| stamp.nanos < written);
        let size = number(entry, 36)?;
        let link = mode & 0o170_000 == 0o120_000;
        folder.files.insert(
            name.to_owned(),
            Tracked {
                // No size is what Git writes for one it isn't sure of; past 4 GB it keeps the
                // lower half only.
                size: (size != 0).then(|| u64::from(size)),
                stamp: proves.then_some(stamp),
                recorded: Some(Recorded::Blob(oid)),
                runs: (self.runs_known && !link).then_some(mode & 0o100 != 0),
                // Only its name was added.
                status: conflicted.or_else(|| (extended & 0x2000 != 0).then_some(VcsStatus::Added)),
                link,
                let_be,
                left_out,
            },
        );
        Some(())
    }

    /// Reads the ids of the folders ([`Index::known`]).
    fn known_folders(&self, index: &mut Index, mut rest: &[u8]) -> Option<()> {
        // The folders the next one may be in, and how many each still has to come.
        let mut above: Vec<(String, u32)> = Vec::new();
        while !rest.is_empty() {
            let end = memchr::memchr(0, rest)?;
            let name = self.look.fold(&String::from_utf8_lossy(&rest[..end]));
            rest = &rest[end + 1..];
            let end = memchr::memchr(b'\n', rest)?;
            let (entries, folders) = std::str::from_utf8(&rest[..end]).ok()?.split_once(' ')?;
            rest = &rest[end + 1..];
            let path = above
                .last()
                .map_or_default(|(parent, _)| join(parent, &name));
            if !entries.starts_with('-') {
                let oid = Oid::from_bytes(rest.get(..self.width)?)?;
                rest = &rest[self.width..];
                if is_below(&path, self.below) {
                    index.known.insert(path.clone(), oid);
                }
            }
            if let Some((_, left)) = above.last_mut() {
                *left = left.checked_sub(1)?;
            }
            above.push((path, folders.parse().ok()?));
            while above.last().is_some_and(|(_, left)| *left == 0) {
                above.pop();
            }
        }
        Some(())
    }
}

/// The last commit of the branch a working copy is on.
#[derive(Clone, Copy)]
enum Last {
    /// The branch has none yet.
    None,
    Commit(Oid),
}

/// The last commit of the branch the working copy at `root` is on, unless it can't be told.
fn last_commit(
    fs: &dyn Fs,
    root: &Path,
    records: &Path,
    shared: &Path,
    config: &str,
) -> Option<Last> {
    let text = |path: &Path| {
        let bytes = fs.read(path, u64::MAX).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let mut at = text(&records.join("HEAD"))?;
    let mut seen = HashSet::new();
    loop {
        let Some(name) = at.strip_prefix("ref:") else {
            return Oid::from_hex(at.lines().next()?).map(Last::Commit);
        };
        let name = name.trim().to_owned();
        // Branches kept in a table of their own aren't read.
        if setting(config, "extensions", "refstorage").is_some_and(|kind| kind != "files")
            || !seen.insert(name.clone())
        {
            return None;
        }
        let (own, common) = (led(root, records, &name)?, led(root, shared, &name)?);
        if let Some(found) = text(&own).or_else(|| text(&common)) {
            at = found;
            continue;
        }
        let packed = text(&shared.join("packed-refs")).unwrap_or_default();
        let id = packed.lines().find_map(|line| {
            let (id, of) = line.split_once(' ')?;
            (of == name).then_some(id)
        });
        return match id {
            Some(id) => Oid::from_hex(id).map(Last::Commit),
            None => Some(Last::None),
        };
    }
}

/// Tells what the index has that the last commit doesn't.
struct Commit<'l, 'a> {
    look: &'l Look<'l>,
    objects: &'l mut Objects<'a>,
    known: &'l HashMap<String, Oid>,
}

/// A folder of a commit: its files, its folders and the commits of its submodules, by key.
#[derive(Default)]
struct Committed {
    files: HashMap<String, Oid>,
    folders: HashMap<String, Oid>,
    submodules: HashMap<String, Oid>,
}

impl Commit<'_, '_> {
    fn folder(&mut self, oid: Oid) -> Option<Committed> {
        let mut committed = Committed::default();
        for item in self.objects.tree(oid)? {
            let key = self.look.fold(&item.name);
            let kind = if item.is_folder() {
                &mut committed.folders
            } else if item.is_submodule() {
                &mut committed.submodules
            } else {
                &mut committed.files
            };
            kind.insert(key, item.oid);
        }
        Some(committed)
    }

    /// Notes in `tree` what the files and folders of `below` are next to the commit `last`.
    /// `None` when it can't be told.
    fn compare(&mut self, tree: &mut Tree, below: &str, last: Last) -> Option<()> {
        let mut committed = Committed::default();
        if let Last::Commit(last) = last {
            let mut folder = Some(self.objects.tree_of_commit(last)?);
            // Unchanged as a whole: nothing in it to read.
            for name in below.split('/').filter(|name| !name.is_empty()) {
                let Some(oid) = folder else { break };
                folder = self.folder(oid)?.folders.remove(name);
            }
            if let Some(oid) = folder {
                if self.known.get(below) == Some(&oid) {
                    return Some(());
                }
                committed = self.folder(oid)?;
            }
        }
        let names: Vec<String> = tree
            .get(below)
            .map_or_default(|here| here.folders.keys().cloned().collect());
        let mut folders = Vec::with_capacity(names.len());
        for name in names {
            let key = join(below, &name);
            // Left out of the working copy as a whole.
            if !tree.contains_key(&key) {
                continue;
            }
            let status = match committed.folders.get(&name) {
                None => Some(VcsStatus::Added),
                Some(oid) => self
                    .differs(tree, &key, *oid)?
                    .then_some(VcsStatus::Modified),
            };
            folders.push((name, status));
        }
        let here = tree.get_mut(below)?;
        here.folders.extend(folders);
        for (name, tracked) in &mut here.files {
            if tracked.status.is_none() {
                tracked.status = against(tracked, committed.files.get(name));
            }
        }
        for (name, submodule) in &mut here.submodules {
            if submodule.status.is_none() {
                submodule.status = next_to(submodule.recorded, committed.submodules.get(name));
            }
        }
        Some(())
    }

    /// Whether the commit `last` has all as `tree`, the whole index, has it.
    fn has(&mut self, tree: &Tree, last: Last) -> Option<bool> {
        match last {
            Last::None => Some(
                tree.values()
                    .all(|folder| folder.files.is_empty() && folder.submodules.is_empty()),
            ),
            Last::Commit(last) => {
                let top = self.objects.tree_of_commit(last)?;
                self.differs(tree, "", top).map(|differs| !differs)
            }
        }
    }

    /// Whether the folder `key` of the index differs from the committed folder `oid`.
    fn differs(&mut self, tree: &Tree, key: &str, oid: Oid) -> Option<bool> {
        let nothing = Folder::default();
        let mut folders = vec![(key.to_owned(), oid)];
        while let Some((key, oid)) = folders.pop() {
            match self.known.get(&key) {
                Some(known) if *known == oid => continue,
                Some(_) => return Some(true),
                None => {}
            }
            if (self.look.stale)() {
                return None;
            }
            let committed = self.folder(oid)?;
            let here = tree.get(&key).unwrap_or(&nothing);
            let same = here.files.len() == committed.files.len()
                && here.submodules.len() == committed.submodules.len()
                && here
                    .files
                    .iter()
                    .all(|(name, file)| against(file, committed.files.get(name)).is_none())
                && here
                    .submodules
                    .iter()
                    .all(|(name, one)| committed.submodules.get(name) == Some(&one.recorded));
            if !same {
                return Some(true);
            }
            for name in here.folders.keys() {
                let key = join(&key, name);
                match committed.folders.get(name) {
                    Some(oid) => folders.push((key, *oid)),
                    None if tree.contains_key(&key) => return Some(true),
                    None => {}
                }
            }
            if committed
                .folders
                .keys()
                .any(|name| !here.folders.contains_key(name))
            {
                return Some(true);
            }
        }
        Some(false)
    }
}

/// What an item the index has as `recorded` is next to the `committed` one.
fn next_to(recorded: Oid, committed: Option<&Oid>) -> Option<VcsStatus> {
    match committed {
        None => Some(VcsStatus::Added),
        Some(oid) => (*oid != recorded).then_some(VcsStatus::Modified),
    }
}

/// What a file of the index is next to the `committed` one.
fn against(file: &Tracked, committed: Option<&Oid>) -> Option<VcsStatus> {
    match file.recorded {
        Some(Recorded::Blob(oid)) => next_to(oid, committed),
        _ => None,
    }
}

/// The ignore files that count for the folder looked at.
struct Ignored {
    /// The folder itself, or one it is in, is ignored: so is all in it that isn't tracked.
    all: bool,
    /// The user's own list for all repositories, and the repository's private one.
    everywhere: [Gitignore; 2],
    /// Those of the folders from the top down to the one looked at.
    folders: Vec<Arc<Gitignore>>,
    folds: bool,
}

/// The rules in the ignore file `file` for the folder `folder`.
fn rules(fs: &dyn Fs, folder: &Path, file: &Path, folds: bool) -> Gitignore {
    let Ok(text) = fs.read(file, u64::MAX) else {
        return Gitignore::empty();
    };
    let mut builder = GitignoreBuilder::new(folder);
    let _ = builder.case_insensitive(folds);
    let text = String::from_utf8_lossy(&text);
    for line in text.trim_start_matches('\u{feff}').lines() {
        // A rule that makes no sense is left out, as Git does.
        let _ = builder.add_line(None, line);
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// What the first of `rules` with a word on it says of `path`, the most particular first.
fn decided<'r>(rules: impl Iterator<Item = &'r Gitignore>, path: &Path, is_folder: bool) -> bool {
    for rule in rules {
        match rule.matched(path, is_folder) {
            Match::None => {}
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
        }
    }
    false
}

impl Ignored {
    fn new(look: &Look<'_>, dir: &Path, shared: &Path) -> Self {
        let (fs, root, folds) = (look.fs, look.root.as_path(), look.folds);
        let mut users = GitignoreBuilder::new(root);
        let _ = users.case_insensitive(folds);
        let mut this = Self {
            all: false,
            everywhere: [
                rules(fs, root, &shared.join("info").join("exclude"), folds),
                users.build_global().0,
            ],
            folders: Vec::new(),
            folds,
        };
        let mut from_top: Vec<&Path> = dir
            .ancestors()
            .take_while(|folder| folder.starts_with(root))
            .collect();
        from_top.reverse();
        for folder in from_top {
            if folder != root && this.is(folder, true) {
                this.all = true;
                break;
            }
            this.folders.push(Arc::new(rules(
                fs,
                folder,
                &folder.join(".gitignore"),
                folds,
            )));
        }
        this
    }

    fn is(&self, path: &Path, is_folder: bool) -> bool {
        self.all
            || decided(
                self.folders
                    .iter()
                    .rev()
                    .map(AsRef::as_ref)
                    .chain(&self.everywhere),
                path,
                is_folder,
            )
    }

    /// Whether the folder `path`, with nothing tracked in it, has a file that isn't ignored: Git
    /// knows no empty folders. Another repository isn't this one's to tell of.
    fn holds_more(&self, fs: &dyn Fs, path: &Path, stale: &dyn Fn() -> bool) -> bool {
        let mut folders = vec![(path.to_path_buf(), self.folders.clone())];
        while let Some((path, mut rules_above)) = folders.pop() {
            if stale() {
                return false;
            }
            let Ok(listing) = fs.read_dir(&path) else {
                continue;
            };
            let entries: Vec<Entry> = listing.flatten().collect();
            if entries.iter().any(|entry| is_records(&entry.name)) {
                continue;
            }
            if entries.iter().any(|entry| &*entry.name == ".gitignore") {
                rules_above.push(Arc::new(rules(
                    fs,
                    &path,
                    &path.join(".gitignore"),
                    self.folds,
                )));
            }
            for entry in entries {
                let path = path.join(&*entry.name);
                let is_folder = entry.kind == EntryKind::Dir;
                if decided(
                    rules_above
                        .iter()
                        .rev()
                        .map(AsRef::as_ref)
                        .chain(&self.everywhere),
                    &path,
                    is_folder,
                ) {
                    continue;
                }
                if !is_folder {
                    return true;
                }
                folders.push((path, rules_above.clone()));
            }
        }
        false
    }
}
