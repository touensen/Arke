// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Changing a zip: putting files and folders in, deleting, renaming and moving items inside it, and
//! making folders (#515, #1490). All changes of one operation are one rewrite of the file.
//!
//! The entries that aren't touched are copied byte for byte: the local header, the data as it is
//! (compressed, encrypted) and whatever the writer put behind it, and their records in the
//! directory but for the place they point to. So their names (in whatever code page), dates,
//! attributes, comments and extra fields stay, and nothing is packed again. The `zip` crate's own
//! raw copy isn't used for this: it writes both headers anew from what it understood of them, which
//! drops the internal attributes and a data descriptor's form, and it leaves out earlier entries
//! of a name. New entries are written by the crate, the same way as into a new zip ([`Adding`]).
//!
//! Safety:
//! - The original is never written to. The new zip is a file beside it; once it is complete, on
//!   the disk, read back and as asked for, it takes the original's place by a rename. On an error,
//!   a cancel or a full drive it is deleted.
//! - The original is opened the way replacing it will need it, so a zip some program is using is
//!   refused before the work, not after. It has to be the one that was listed
//!   ([`ArchiveStamp`]), which is looked at once more right before the rename.
//! - What can't be carried over is refused with the reason ([`Unchangeable`]).
//!
//! What a rename leaves behind of the original file: its access rights, when they aren't the
//! folder's (the new file has those), alternate data streams, hard links, the object id, and NTFS
//! compression or encryption of the file itself. Kept by hand are its attributes, the date it was
//! created and the mark that it came from the internet (Windows), or its permission bits (Linux).

use super::contents::{ArchiveStamp, Builder, Each, Found, NodeId, scan_directory};
use super::records::{
    Central, Directory, LOCAL_LEN, LOCAL_SIG, Tail, corrupt, le16, le32, rename_local,
};
use super::split::end_records;
use super::{
    Adding, ArchiveError, ArchiveKind, CompressOptions, Entry, ExtractProgress, Lock, Unchangeable,
    archive_kind, byte_split, collect, disk_full, has_room, room_for, safe_relative_path,
    total_size, zip_method, zip_password,
};
use crate::path::validate_file_name;
#[cfg(test)]
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use zip::HasZipMetadata;
use zip::read::ZipArchiveMetadata;

/// One change to a zip. Paths in the zip are the ones its tree gives
/// ([`super::ArchiveTree::path`]), `/`-separated; a later change sees what the ones before it did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipChange {
    /// Puts a file, or a folder with everything in it, from the disk into the zip. Links are left
    /// out, as in compressing.
    Add {
        /// The file or folder on the disk.
        from: PathBuf,
        /// What it becomes in the zip, its name included.
        to: String,
        /// What to do about items already there.
        clash: Clash,
    },
    /// Renames an item, or moves it to another folder of the zip, with everything in it.
    Move {
        /// The item.
        from: String,
        /// What it becomes, its name included.
        to: String,
        /// What to do about items already there.
        clash: Clash,
    },
    /// Makes an empty folder. [`ArchiveError::ItemExists`] if there is something by that name.
    NewFolder {
        /// The folder.
        path: String,
    },
    /// Deletes an item, with everything in it. There is no way back.
    Delete {
        /// The item.
        path: String,
    },
}

/// What happens when something by the same name is in the way. (Compared as Windows compares names
/// there, without case.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Clash {
    /// Nothing is changed at all: [`ArchiveError::ItemExists`].
    #[default]
    Fail,
    /// The item in the zip stays, and the other isn't put there ([`ChangeSummary::kept`]). Two
    /// folders become one.
    Skip,
    /// A file is replaced. Two folders become one, in which files are replaced. A folder is never
    /// replaced by a file ([`ArchiveError::ItemExists`]).
    Replace,
}

/// Callbacks and cancellation for [`change_zip`].
pub struct ChangeOptions<'a> {
    /// Set from another thread to stop; the zip then stays as it is.
    pub cancel: &'a AtomicBool,
    /// Progress in bytes: what is copied over of the old zip and what is added.
    pub progress: &'a (dyn Fn(ExtractProgress) + Sync),
    /// Decoder for non-UTF-8 names, the one the zip was listed with.
    pub decode_legacy: &'a (dyn Fn(&[u8]) -> String + Sync),
    /// Converts a modified time to local (year, month, day, hour, minute, second), as for
    /// compressing.
    pub local_time: &'a (dyn Fn(SystemTime) -> Option<[u16; 6]> + Sync),
    /// The zip's password, for adding files to a protected one; nothing else needs it.
    pub password: Option<&'a str>,
}

/// What [`change_zip`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSummary {
    /// Files added.
    pub files: u64,
    /// Folders added.
    pub dirs: u64,
    /// Entries renamed or moved, those inside a folder counted one by one.
    pub moved: u64,
    /// Entries deleted, counted the same way. Replaced ones aren't among them.
    pub deleted: u64,
    /// On the disk, and not in the zip now: links, and what couldn't be read. Whoever moves files
    /// into a zip must not delete these.
    pub skipped: Vec<PathBuf>,
    /// Items of the zip that stayed, and kept another one of their name out ([`Clash::Skip`]).
    pub kept: Vec<String>,
    /// Stopped by `cancel`: nothing was changed.
    pub cancelled: bool,
    /// The changes that take this back, in order. `None` when that can't be done, because something
    /// was deleted or replaced.
    pub undo: Option<Vec<ZipChange>>,
    /// The zip as it is now, for the next change (an undo, say) without listing it again.
    pub stamp: Option<ArchiveStamp>,
}

/// Changes the zip `archive`, all of `changes` at once or nothing. `listed` is the state of the
/// file its tree was read from ([`super::ArchiveTree::stamp`]); in any other state nothing is
/// done ([`ArchiveError::Changed`]). See [`super::ArchiveTree::changeable`] for which zips can be
/// changed.
///
/// A folder that a change leaves empty stays, also when it only appeared in paths before.
pub fn change_zip(
    archive: &Path,
    listed: ArchiveStamp,
    changes: &[ZipChange],
    opts: &ChangeOptions<'_>,
) -> Result<ChangeSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("change_zip", archive);
    let cancelled = || ChangeSummary {
        cancelled: true,
        ..ChangeSummary::default()
    };
    let mut old = Original::open(real_path(archive)?, listed)?;
    let mut plan = Plan::new(&old, opts)?;
    for change in changes {
        plan.apply(change)?;
        if opts.cancel.load(Ordering::Relaxed) {
            return Ok(cancelled());
        }
    }
    let Plan {
        items,
        planned,
        mut summary,
        mut undo,
        lost,
        changed,
        ..
    } = plan;
    if !changed {
        summary.stamp = Some(listed);
        summary.undo = Some(Vec::new());
        return Ok(summary);
    }
    let (fates, entries) = outcome(items, &planned);
    let adds_files = entries.iter().any(|e| matches!(e, Entry::File { .. }));
    let lock = if adds_files { old.lock(opts)? } else { None };

    let (temp, file) = Temp::beside(&old)?;
    let dir = temp.0.parent().unwrap_or(&temp.0).to_path_buf();
    let mut rewrite = Rewrite {
        old: &mut old,
        fates: &fates,
        entries: &entries,
        opts,
        file: &file,
        dir: &dir,
    };
    let Some(added) = rewrite.run(lock)? else {
        return Ok(cancelled());
    };
    if opts.cancel.load(Ordering::Relaxed) {
        return Ok(cancelled());
    }
    summary.stamp = Some(temp.replace(old, file)?);
    summary.files = added.files;
    summary.dirs = added.dirs;
    if !lost {
        // What couldn't be read after all isn't there to be taken back either.
        undo.retain(|change| match change {
            ZipChange::Delete { path } => !added.left_out(&entries, path),
            _ => true,
        });
        undo.reverse();
        summary.undo = Some(undo);
    }
    summary.skipped.extend(added.skipped);
    Ok(summary)
}

/// The file `archive` is, which is another one when it is a link: that would be replaced by a file
/// otherwise, and the zip it leads to left as it is.
fn real_path(archive: &Path) -> Result<PathBuf, ArchiveError> {
    if fs::symlink_metadata(archive).is_ok_and(|meta| meta.is_symlink()) {
        fs::canonicalize(archive).map_err(|source| open_error(archive, source))
    } else {
        Ok(archive.to_path_buf())
    }
}

fn open_error(path: &Path, source: io::Error) -> ArchiveError {
    ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    }
}

// ───────────────────────── The zip as it is ─────────────────────────

/// The zip that is changed, opened and read as far as its directory.
struct Original {
    path: PathBuf,
    /// The state it was listed in, and is in.
    stamp: ArchiveStamp,
    meta: fs::Metadata,
    reader: BufReader<File>,
    /// Its entries as the crate knows them: of equal names only the last.
    entries: Arc<ZipArchiveMetadata>,
    tail: Tail,
    directory: Directory,
    /// For every record of the directory, the entry it belongs to.
    owners: Vec<usize>,
}

impl Original {
    fn open(path: PathBuf, listed: ArchiveStamp) -> Result<Self, ArchiveError> {
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let refused = |reason| ArchiveError::Unchangeable { reason };
        if byte_split(&name).is_some() {
            return Err(refused(Unchangeable::Split));
        }
        if archive_kind(&name).is_some_and(|kind| kind != ArchiveKind::Zip) {
            return Err(refused(Unchangeable::Format));
        }
        let failed = |source| open_error(&path, source);
        let (mut file, meta) = open_writable(&path).map_err(failed)?;
        if ArchiveStamp::of_metadata(&meta) != listed {
            return Err(ArchiveError::Changed { path: path.clone() });
        }
        if super::split::is_spanned(&mut file) {
            return Err(refused(Unchangeable::Split));
        }
        let zip = zip::ZipArchive::new(BufReader::new(file))
            .map_err(|source| ArchiveError::NotZip { source })?;
        let (start, offset) = (zip.central_directory_start(), zip.offset());
        let entries = zip.metadata();
        let mut reader = zip.into_inner();
        let tail = Tail::read(&mut reader, start).map_err(failed)?;
        let directory = Directory::parse(&tail, offset).map_err(refused)?;
        let owners = owners(&entries, &tail, &directory)?;
        Ok(Self {
            path,
            stamp: listed,
            meta,
            reader,
            entries,
            tail,
            directory,
            owners,
        })
    }

    /// How files that are added have to be encrypted, so that the zip's password opens them like
    /// the ones there; `None` when those aren't protected. The password is tried before anything
    /// is written.
    fn lock(&mut self, opts: &ChangeOptions<'_>) -> Result<Option<Lock>, ArchiveError> {
        /// General purpose flag 6: PKWARE's own encryption, which nothing here can do.
        const STRONG: u16 = 0x0040;
        let mixed = || ArchiveError::Unchangeable {
            reason: Unchangeable::Passwords,
        };
        let mut mode = None;
        let mut smallest: Option<(u64, usize)> = None;
        for index in 0..self.entries.len() {
            let entry = self
                .entries
                .entry(index)
                .map_err(|source| ArchiveError::CorruptZip { source })?;
            if entry.is_dir() || !entry.encrypted() {
                continue;
            }
            let aes = entry.get_metadata().aes_settings().map(|(mode, _)| mode);
            if entry.flags().as_u16() & STRONG != 0 || mode.is_some_and(|mode| mode != aes) {
                return Err(mixed());
            }
            mode = Some(aes);
            let this = (entry.size(), index);
            smallest = Some(smallest.map_or(this, |smallest| smallest.min(this)));
        }
        let (Some(mode), Some((_, index))) = (mode, smallest) else {
            return Ok(None);
        };
        let password = opts.password.ok_or(ArchiveError::Encrypted)?;
        let mut zip = zip::ZipArchive::new(&mut self.reader)
            .map_err(|source| ArchiveError::NotZip { source })?;
        let method = zip
            .by_index_data(index)
            .map_or(0, |entry| zip_method(&entry));
        for password in zip_password::forms(password) {
            match zip_password::try_whole(&mut zip, (index, method), &password) {
                Err(ArchiveError::WrongPassword) => {}
                Err(error) => return Err(error),
                Ok(()) => {
                    return Ok(Some(match mode {
                        Some(mode) => Lock::Aes(mode, password),
                        None => Lock::ZipCrypto(password),
                    }));
                }
            }
        }
        Err(ArchiveError::WrongPassword)
    }
}

/// Whether the file `archive` can be replaced, as changing it does: not one that is read-only,
/// that the user may not delete, or that another program keeps from it. Writes nothing.
pub fn check_replaceable(archive: &Path) -> Result<(), ArchiveError> {
    let path = real_path(archive)?;
    open_writable(&path).map_err(|source| open_error(&path, source))?;
    Ok(())
}

/// [`open_to_replace`], refusing a read-only file.
fn open_writable(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let file = open_to_replace(path)?;
    let meta = file.metadata()?;
    if meta.permissions().readonly() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok((file, meta))
}

/// Opens the zip for reading the way replacing it will need it: with the right to delete it, and
/// nobody writing to it. Where another program has it open without allowing that, this fails now
/// and not once everything is written.
fn open_to_replace(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const GENERIC_READ: u32 = 0x8000_0000;
        const DELETE: u32 = 0x0001_0000;
        const FILE_SHARE_READ: u32 = 0x1;
        options
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

/// Which of the crate's entries each record belongs to. The records of earlier entries of a name
/// belong to the last one: they are deleted and renamed with it, or the zip would go back to
/// them.
fn owners(
    entries: &ZipArchiveMetadata,
    tail: &Tail,
    directory: &Directory,
) -> Result<Vec<usize>, ArchiveError> {
    let unknown = || ArchiveError::Unchangeable {
        reason: Unchangeable::Unknown,
    };
    let mut owners = vec![None; directory.records.len()];
    let mut by_name = HashMap::new();
    for index in 0..entries.len() {
        let entry = entries
            .entry(index)
            .map_err(|source| ArchiveError::CorruptZip { source })?;
        let record = tail
            .offset_of(entry.central_header_start())
            .and_then(|at| directory.records.binary_search_by_key(&at, |r| r.at).ok())
            .ok_or_else(unknown)?;
        owners[record] = Some(index);
        if entries.has_duplicate_names() {
            by_name.insert(entry.name_raw().to_vec(), index);
        }
    }
    owners
        .into_iter()
        .zip(&directory.records)
        .map(|(owner, record)| {
            owner
                .or_else(|| {
                    let (entry, _) = Central::at(tail.bytes(), record.at).ok()?;
                    by_name.get(entry.name()).copied()
                })
                .ok_or_else(unknown)
        })
        .collect()
}

// ───────────────────────── What is to become of it ─────────────────────────

/// An item of the zip while the changes are worked out: one for every entry there is or will be.
#[derive(Debug)]
struct Item {
    folder: bool,
    what: What,
}

#[derive(Debug)]
enum What {
    /// The entry of this number, under a new name when it was `moved`.
    Kept { index: usize, moved: bool },
    /// A file from the disk.
    File {
        from: PathBuf,
        size: u64,
        modified: Option<SystemTime>,
        /// The name it is stored under when that isn't its path here: a name Windows doesn't take.
        name: Option<String>,
    },
    /// A new folder.
    Folder {
        modified: Option<SystemTime>,
        name: Option<String>,
    },
}

/// The place of an item. What is in a folder comes right after it, whatever the case of the names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    /// The path as names are compared.
    folded: String,
    path: String,
    /// Tells apart entries of the same path: a link and a file, or a folder named twice.
    n: usize,
}

/// An item, or a folder that only appears in paths.
struct There {
    path: String,
    folder: bool,
}

/// `path` as names are compared: without case on Windows, where two names that only differ in it
/// are one file.
fn fold(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// The first `n` names of a path.
fn first_names(path: &str, n: usize) -> &str {
    path.match_indices('/')
        .nth(n - 1)
        .map_or(path, |(at, _)| &path[..at])
}

/// Whether `path` is the item `item`, or in it.
fn is_in(path: &str, item: &str) -> bool {
    path.strip_prefix(item)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The name an entry called `name` is listed under, `/`-separated; `None` when it isn't safe.
fn listed_name(name: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> Option<String> {
    let rel = safe_relative_path(name, decode_legacy)?;
    let names: Vec<String> = rel
        .iter()
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    Some(names.join("/"))
}

/// The changes worked out on what is in the zip, before anything is written.
struct Plan<'a> {
    opts: &'a ChangeOptions<'a>,
    /// The zip itself, which can't be put into itself.
    archive: PathBuf,
    items: BTreeMap<Key, Item>,
    /// For every entry of the zip whether it is among the items. One without a safe name isn't: no
    /// change reaches it, and it stays.
    planned: Vec<bool>,
    /// The next number for a [`Key`].
    next: usize,
    summary: ChangeSummary,
    /// What takes each change back, the last one last.
    undo: Vec<ZipChange>,
    /// Something is gone that no change brings back.
    lost: bool,
    changed: bool,
}

impl<'a> Plan<'a> {
    fn new(old: &Original, opts: &'a ChangeOptions<'a>) -> Result<Self, ArchiveError> {
        let count = old.entries.len();
        let mut plan = Self {
            opts,
            archive: old.path.clone(),
            items: BTreeMap::new(),
            planned: vec![false; count],
            next: count,
            summary: ChangeSummary::default(),
            undo: Vec::new(),
            lost: false,
            changed: false,
        };
        // The same tree the paths of the changes come from.
        let mut builder = Builder::new();
        let each: Each<'_> = &mut |found: Found<'_>| {
            builder.add(&found, opts.decode_legacy);
            ControlFlow::Continue(())
        };
        scan_directory(&old.entries, &old.tail, &|_| None, each)?;
        let tree = builder.finish(ArchiveKind::Zip, old.stamp, true);
        for id in tree.with_contents(NodeId::ROOT) {
            if let Some(index) = tree.entry(id) {
                plan.keep(tree.path(id), index, tree.node(id).is_dir);
            }
        }
        // What the tree leaves out but for its name: links, and a folder named once more.
        for index in 0..count {
            if plan.planned[index] {
                continue;
            }
            let entry = old
                .entries
                .entry(index)
                .map_err(|source| ArchiveError::CorruptZip { source })?;
            if let Some(path) = listed_name(entry.name_raw(), opts.decode_legacy) {
                plan.keep(path, index, entry.is_dir() && !entry.is_symlink());
            }
        }
        plan.changed = false;
        Ok(plan)
    }

    fn keep(&mut self, path: String, index: usize, folder: bool) {
        self.planned[index] = true;
        let what = What::Kept {
            index,
            moved: false,
        };
        self.put(path, index, Item { folder, what });
    }

    fn put(&mut self, path: String, n: usize, item: Item) {
        self.changed = true;
        let key = Key {
            folded: fold(&path),
            path,
            n,
        };
        self.items.insert(key, item);
    }

    fn put_new(&mut self, path: String, folder: bool, what: What) {
        let n = self.next;
        self.next += 1;
        self.put(path, n, Item { folder, what });
    }

    /// The items from `folded` on, in order.
    fn onwards(&self, folded: String) -> impl Iterator<Item = (&Key, &Item)> {
        let start = Key {
            folded,
            path: String::new(),
            n: 0,
        };
        self.items.range(start..)
    }

    /// The items whose path is `folded`.
    fn at(&self, folded: &str) -> impl Iterator<Item = (&Key, &Item)> {
        self.onwards(folded.to_owned())
            .take_while(move |(key, _)| key.folded == folded)
    }

    /// The items below the folder `folded`.
    fn below(&self, folded: &str) -> impl Iterator<Item = (&Key, &Item)> {
        let prefix = format!("{folded}/");
        self.onwards(prefix.clone())
            .take_while(move |(key, _)| key.folded.starts_with(&prefix))
    }

    /// What is at `path`: by that very name if there is one, or else (on Windows) by one that
    /// differs in case.
    fn find(&self, path: &str) -> Option<There> {
        let folded = fold(path);
        let depth = path.split('/').count();
        let items = self.at(&folded).map(|(key, item)| (key, item.folder));
        let folders = self.below(&folded).map(|(key, _)| (key, true));
        let mut alike = None;
        for (key, folder) in items.chain(folders) {
            let found = first_names(&key.path, depth);
            let exact = found == path;
            if exact || alike.is_none() {
                alike = Some(There {
                    path: found.to_owned(),
                    folder,
                });
            }
            if exact {
                break;
            }
        }
        alike
    }

    /// The item a change is about, which has to be there by that very name.
    fn item(&self, path: &str) -> Result<There, ArchiveError> {
        self.find(path)
            .filter(|there| there.path == path)
            .ok_or_else(|| ArchiveError::NotThere {
                name: path.to_owned(),
            })
    }

    /// `path` with the folders it is in named as they are in the zip.
    fn spelled(&self, path: &str) -> String {
        let Some((folder, name)) = path.rsplit_once('/') else {
            return path.to_owned();
        };
        let folder = match self.find(folder) {
            Some(there) => there.path,
            None => self.spelled(folder),
        };
        format!("{folder}/{name}")
    }

    /// Where an item goes that is to be at `path`. None of the folders it will be in may be a file.
    fn place_for(&self, path: &str) -> Result<String, ArchiveError> {
        for (at, _) in path.match_indices('/') {
            if let Some(there) = self.find(&path[..at]).filter(|there| !there.folder) {
                return Err(ArchiveError::ItemExists { name: there.path });
            }
        }
        Ok(self.spelled(path))
    }

    /// Takes out the item at `path` with everything in it.
    fn remove(&mut self, path: &str) -> Vec<(Key, Item)> {
        let folded = fold(path);
        let keys: Vec<Key> = self
            .at(&folded)
            .chain(self.below(&folded))
            .map(|(key, _)| key)
            .filter(|key| is_in(&key.path, path))
            .cloned()
            .collect();
        self.changed |= !keys.is_empty();
        keys.into_iter()
            .filter_map(|key| self.items.remove_entry(&key))
            .collect()
    }

    /// The folder that `path` was taken out of stays, also when nothing but `path` said that it is
    /// there.
    fn keep_folder_of(&mut self, path: &str) {
        if let Some((folder, _)) = path.rsplit_once('/')
            && self.find(folder).is_none()
        {
            self.make_folder(folder.to_owned());
        }
    }

    fn make_folder(&mut self, path: String) {
        let what = What::Folder {
            modified: Some(SystemTime::now()),
            name: None,
        };
        self.put_new(path, true, what);
    }

    /// Makes the folders `path` will be in that aren't there, as items of their own: taking back
    /// what is put there takes them away as well.
    fn make_folders_for(&mut self, path: &str) {
        let missing: Vec<String> = path
            .match_indices('/')
            .map(|(at, _)| path[..at].to_owned())
            .filter(|folder| self.find(folder).is_none())
            .collect();
        if let Some(first) = missing.first() {
            let path = first.clone();
            self.undo.push(ZipChange::Delete { path });
        }
        for folder in missing {
            self.make_folder(folder);
        }
    }

    fn apply(&mut self, change: &ZipChange) -> Result<(), ArchiveError> {
        match change {
            ZipChange::Add { from, to, clash } => self.add(from, to, *clash),
            ZipChange::Move { from, to, clash } => {
                let from = self.item(from)?.path;
                let to = self.new_place(to)?;
                if to == from {
                    return Ok(());
                }
                if fold(&to).starts_with(&format!("{}/", fold(&from))) {
                    return Err(ArchiveError::IntoItself { name: from });
                }
                self.make_folders_for(&to);
                self.move_to(&from, &to, *clash)?;
                self.keep_folder_of(&from);
                Ok(())
            }
            ZipChange::NewFolder { path } => {
                let path = self.new_place(path)?;
                if let Some(there) = self.find(&path) {
                    return Err(ArchiveError::ItemExists { name: there.path });
                }
                self.make_folders_for(&path);
                self.make_folder(path.clone());
                self.undo.push(ZipChange::Delete { path });
                Ok(())
            }
            ZipChange::Delete { path } => {
                let path = self.item(path)?.path;
                self.summary.deleted += self.remove(&path).len() as u64;
                self.lost = true;
                self.keep_folder_of(&path);
                Ok(())
            }
        }
    }

    /// [`Self::place_for`] a path somebody typed or chose, whose names have to be good ones.
    fn new_place(&self, path: &str) -> Result<String, ArchiveError> {
        for name in path.split('/') {
            validate_file_name(name).map_err(|source| ArchiveError::BadName { source })?;
        }
        self.place_for(path)
    }

    fn add(&mut self, from: &Path, to: &str, clash: Clash) -> Result<(), ArchiveError> {
        let no_legacy = |_: &[u8]| String::new();
        let bad_name = || ArchiveError::BadName {
            source: crate::path::NameError::BadChars,
        };
        let top = listed_name(to.as_bytes(), &no_legacy).ok_or_else(bad_name)?;
        let top = self.place_for(&top)?;
        if let Some(there) = self.find(&top).filter(|_| clash == Clash::Fail) {
            return Err(ArchiveError::ItemExists { name: there.path });
        }
        let mut entries = Vec::new();
        let mut skipped = Vec::new();
        collect(from, to, &mut entries, &mut skipped, self.opts.cancel);
        self.summary.skipped.append(&mut skipped);
        // A folder whose place is taken by a file that stays: nothing in it can be put there.
        let mut passed: Option<String> = None;
        // The last new item, which what is in it comes with.
        let mut made: Option<String> = None;
        for entry in entries {
            let (name, folder) = match &entry {
                Entry::Dir { name, .. } => (name.trim_end_matches('/').to_owned(), true),
                Entry::File { name, .. } => (name.clone(), false),
            };
            let itself = match &entry {
                Entry::File { path, .. } => same_file(path, &self.archive),
                Entry::Dir { .. } => false,
            };
            let listed = listed_name(name.as_bytes(), &no_legacy).filter(|_| !itself);
            let Some(listed) = listed else {
                if let Entry::File { path, .. } = entry {
                    self.summary.skipped.push(path);
                }
                continue;
            };
            let path = self.spelled(&listed);
            if passed.as_ref().is_some_and(|passed| is_in(&path, passed)) {
                continue;
            }
            match self.find(&path) {
                None => {}
                // What is in it goes into the one there.
                Some(there) if there.folder && folder => continue,
                Some(there) if clash == Clash::Skip => {
                    self.summary.kept.push(there.path);
                    passed = folder.then_some(path);
                    continue;
                }
                Some(there) if there.folder || clash == Clash::Fail => {
                    return Err(ArchiveError::ItemExists { name: there.path });
                }
                Some(there) => {
                    self.remove(&there.path);
                    self.lost = true;
                }
            }
            if made.as_ref().is_none_or(|made| !is_in(&path, made)) {
                self.make_folders_for(&path);
                self.undo.push(ZipChange::Delete { path: path.clone() });
                made = Some(path.clone());
            }
            let name = (name != listed).then_some(name);
            let what = match entry {
                Entry::Dir { modified, .. } => What::Folder { modified, name },
                Entry::File {
                    path: from,
                    size,
                    modified,
                    ..
                } => What::File {
                    from,
                    size,
                    modified,
                    name,
                },
            };
            self.put_new(path, folder, what);
        }
        Ok(())
    }

    /// Moves the item `from` to `to`, which is another place.
    fn move_to(&mut self, from: &str, to: &str, clash: Clash) -> Result<(), ArchiveError> {
        // Only the case of its name changes when what is there is the item itself.
        let Some(there) = self.find(to).filter(|there| there.path != from) else {
            self.shift(from, to);
            return Ok(());
        };
        let folder = self.find(from).is_some_and(|item| item.folder);
        if clash == Clash::Fail {
            return Err(ArchiveError::ItemExists { name: there.path });
        }
        if folder && there.folder {
            return self.merge(from, &there.path, clash);
        }
        if clash == Clash::Skip {
            self.summary.kept.push(there.path);
            return Ok(());
        }
        if there.folder {
            return Err(ArchiveError::ItemExists { name: there.path });
        }
        self.remove(&there.path);
        self.lost = true;
        self.shift(from, to);
        Ok(())
    }

    /// Moves what is in the folder `from` into the folder `to`, and takes `from` away if nothing
    /// stays in it.
    fn merge(&mut self, from: &str, to: &str, clash: Clash) -> Result<(), ArchiveError> {
        let names: BTreeSet<String> = self
            .below(&fold(from))
            .filter(|(key, _)| is_in(&key.path, from))
            .map(|(key, _)| first_names(&key.path[from.len() + 1..], 1).to_owned())
            .collect();
        for name in names {
            self.move_to(&format!("{from}/{name}"), &format!("{to}/{name}"), clash)?;
        }
        let empty = !self
            .below(&fold(from))
            .any(|(key, _)| is_in(&key.path, from));
        if empty && !self.remove(from).is_empty() {
            self.undo.push(ZipChange::NewFolder {
                path: from.to_owned(),
            });
        }
        Ok(())
    }

    /// Gives the item `from` and everything in it the path `to`, where nothing is.
    fn shift(&mut self, from: &str, to: &str) {
        for (key, mut item) in self.remove(from) {
            match &mut item.what {
                What::Kept { moved, .. } => *moved = true,
                What::File { name, .. } | What::Folder { name, .. } => *name = None,
            }
            self.put(format!("{to}{}", &key.path[from.len()..]), key.n, item);
            self.summary.moved += 1;
        }
        self.undo.push(ZipChange::Move {
            from: to.to_owned(),
            to: from.to_owned(),
            clash: Clash::Fail,
        });
    }
}

/// Whether two paths are the same file by their names.
fn same_file(a: &Path, b: &Path) -> bool {
    fold(&a.to_string_lossy()) == fold(&b.to_string_lossy())
}

/// What becomes of an entry of the zip.
#[derive(Debug, PartialEq, Eq)]
enum Fate {
    Keep,
    Drop,
    /// The new name, as it is stored.
    Rename(String),
}

/// Turns the items into what is done with every entry there is, and the new ones.
fn outcome(items: BTreeMap<Key, Item>, planned: &[bool]) -> (Vec<Fate>, Vec<Entry>) {
    let mut fates: Vec<Fate> = planned
        .iter()
        .map(|planned| if *planned { Fate::Drop } else { Fate::Keep })
        .collect();
    let mut entries = Vec::new();
    for (key, item) in items {
        let stored = |name: String| {
            if item.folder {
                format!("{name}/")
            } else {
                name
            }
        };
        match item.what {
            What::Kept { index, moved } => {
                fates[index] = if moved {
                    Fate::Rename(stored(key.path))
                } else {
                    Fate::Keep
                };
            }
            What::File {
                from,
                size,
                modified,
                name,
            } => entries.push(Entry::File {
                path: from,
                name: stored(name.unwrap_or(key.path)),
                size,
                modified,
            }),
            What::Folder { modified, name } => entries.push(Entry::Dir {
                name: stored(name.unwrap_or(key.path)),
                modified,
            }),
        }
    }
    (fates, entries)
}

// ───────────────────────── Writing the new one ─────────────────────────

/// A new zip while it is written, beside where it goes; deleted when dropped.
pub(super) struct Temp(pub(super) PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        // Gone already once it has taken the original's place.
        let _ = fs::remove_file(&self.0);
    }
}

impl Temp {
    fn beside(old: &Original) -> Result<(Self, File), ArchiveError> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            /// Hidden, system, archive, not indexed. (A read-only zip isn't changed.)
            const KEPT: u32 = 0x2 | 0x4 | 0x20 | 0x2000;
            options.attributes(old.meta.file_attributes() & KEPT);
        }
        Self::create(&options, |n| {
            let name = format!(".arke-{}-{n}.zip.partial", std::process::id());
            old.path.with_file_name(name)
        })
        .map_err(|(path, source)| ArchiveError::Create { path, source })
    }

    /// Makes the first of the files `name` gives for 0, 1, 2... that isn't there yet, with
    /// `options` that only make new ones. One that is there stays: whoever made it, Arke before a
    /// crash or another program, it isn't this job's. The path that failed comes with the error.
    pub(super) fn create(
        options: &OpenOptions,
        name: impl Fn(u32) -> PathBuf,
    ) -> Result<(Self, File), (PathBuf, io::Error)> {
        let mut n = 0;
        loop {
            let path = name(n);
            match options.open(&path) {
                Ok(file) => return Ok((Self(path), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
                Err(source) => return Err((path, source)),
            }
        }
    }

    /// Puts the finished zip `file` in the place of the original, and returns its state there.
    fn replace(self, old: Original, file: File) -> Result<ArchiveStamp, ArchiveError> {
        let Original {
            path,
            stamp,
            meta,
            reader,
            ..
        } = old;
        // Our own handle would be in the way.
        drop(reader);
        carry_over(&path, &meta, &self.0, &file);
        drop(file);
        if ArchiveStamp::of(&path).map_err(|source| open_error(&path, source))? != stamp {
            return Err(ArchiveError::Changed { path });
        }
        fs::rename(&self.0, &path).map_err(|source| ArchiveError::Replace { source })?;
        ArchiveStamp::of(&path).map_err(|source| open_error(&path, source))
    }
}

/// Gives the new file what the old one has besides its content, as far as that goes without
/// special rights. Nothing depends on it, so what fails is left.
#[cfg(windows)]
fn carry_over(old: &Path, meta: &fs::Metadata, new: &Path, file: &File) {
    use std::os::windows::fs::FileTimesExt;
    if let Ok(created) = meta.created() {
        let _ = file.set_times(fs::FileTimes::new().set_created(created));
    }
    // The mark of a file from the internet. Programs taken out of the zip later get it from there.
    let mark = |path: &Path| {
        let mut name = path.as_os_str().to_owned();
        name.push(":Zone.Identifier");
        PathBuf::from(name)
    };
    if let Ok(from) = fs::read(mark(old)) {
        let _ = fs::write(mark(new), from);
    }
}

#[cfg(not(windows))]
fn carry_over(_: &Path, meta: &fs::Metadata, _: &Path, file: &File) {
    let _ = file.set_permissions(meta.permissions());
}

#[cfg(test)]
thread_local! {
    /// How many more bytes can be written before the drive is "full", for the tests.
    pub(super) static ROOM_LEFT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// The file being written, which stops before the drive fills up, as extracting does.
struct Out<'a> {
    file: &'a File,
    dir: &'a Path,
}

impl Write for Out<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        room_for(self.dir, buf.len() as u64)?;
        #[cfg(test)]
        {
            if let Some(left) = ROOM_LEFT.get() {
                let left = left.checked_sub(buf.len() as u64);
                ROOM_LEFT.set(Some(left.ok_or_else(disk_full)?));
            }
        }
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for Out<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

/// What was put into the zip.
struct Added {
    files: u64,
    dirs: u64,
    /// The files that couldn't be opened when it was their turn.
    skipped: Vec<PathBuf>,
}

impl Added {
    /// Whether the entry that was to be called `path` is one of those.
    fn left_out(&self, entries: &[Entry], path: &str) -> bool {
        !self.skipped.is_empty()
            && entries.iter().any(|entry| {
                matches!(entry, Entry::File { path: from, name, .. }
                    if name == path && self.skipped.contains(from))
            })
    }
}

/// Writes the new zip from the old one.
struct Rewrite<'a> {
    old: &'a mut Original,
    fates: &'a [Fate],
    entries: &'a [Entry],
    opts: &'a ChangeOptions<'a>,
    file: &'a File,
    dir: &'a Path,
}

/// How much is read and written at once.
const CHUNK: usize = 256 * 1024;

fn write_error(source: io::Error) -> ArchiveError {
    ArchiveError::WriteZip { source }
}

impl Rewrite<'_> {
    /// `None`: cancelled before the end.
    fn run(&mut self, lock: Option<Lock>) -> Result<Option<Added>, ArchiveError> {
        // The records whose entries stay, by where those are in the file.
        let records = &self.old.directory.records;
        let mut kept: Vec<usize> = (0..records.len())
            .filter(|i| self.fates[self.old.owners[*i]] != Fate::Drop)
            .collect();
        kept.sort_unstable_by_key(|i| records[*i].range.start);
        let size: u64 = kept
            .iter()
            .map(|i| records[*i].range.end - records[*i].range.start)
            .sum();
        if !has_room(self.dir, size) {
            return Err(write_error(disk_full()));
        }
        let compress = CompressOptions {
            cancel: self.opts.cancel,
            progress: self.opts.progress,
            local_time: self.opts.local_time,
        };
        let mut adding = Adding::new(size.saturating_add(total_size(self.entries)), &compress);
        adding.lock = lock;

        let out = Out {
            file: self.file,
            dir: self.dir,
        };
        let mut out = BufWriter::with_capacity(CHUNK, out);
        let mut places = vec![0; self.old.directory.records.len()];
        let mut end = 0;
        for i in kept {
            places[i] = end;
            let Some(len) = self.copy(i, &mut out, &mut adding)? else {
                return Ok(None);
            };
            end += len;
        }
        // The new entries are a zip of their own behind the others, whose directory is then taken
        // off again. Its offsets count from the start of the file.
        let mut new_tail = None;
        if !self.entries.is_empty() {
            let zip_error = |source| ArchiveError::Zip { source };
            let mut zip = zip::ZipWriter::new(out);
            if !adding.add(&mut zip, self.entries)? {
                return Ok(None);
            }
            out = zip.finish().map_err(zip_error)?;
            out.flush().map_err(write_error)?;
            let tail = read_tail(self.file)?.1;
            end = tail.start();
            self.file.set_len(end).map_err(write_error)?;
            out.seek(SeekFrom::Start(end)).map_err(write_error)?;
            new_tail = Some(tail);
        }
        let (directory, count) = self.directory(&places, new_tail.as_ref())?;
        let mut ending = end_records(count, directory.len() as u64, end);
        let comment = &self.old.tail.bytes()[self.old.directory.comment.clone()];
        let len_at = ending.len() - 2;
        ending[len_at..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        out.write_all(&directory)
            .and_then(|()| out.write_all(&ending))
            .and_then(|()| out.write_all(comment))
            .and_then(|()| out.flush())
            .and_then(|()| self.file.sync_all())
            .map_err(write_error)?;
        let added = Added {
            files: adding.progress.files,
            dirs: adding.dirs,
            skipped: adding.skipped,
        };
        self.check(end, &directory, &added)?;
        Ok(Some(added))
    }

    /// Copies the entry of record `i` over, and returns how long it is now. `None`: cancelled.
    fn copy(
        &mut self,
        i: usize,
        out: &mut impl Write,
        adding: &mut Adding<'_>,
    ) -> Result<Option<u64>, ArchiveError> {
        if adding.cancelled() {
            return Ok(None);
        }
        let Original {
            path,
            reader,
            tail,
            directory,
            owners,
            ..
        } = &mut *self.old;
        let read_error = |source| ArchiveError::Read {
            path: path.clone(),
            source,
        };
        let range = directory.records[i].range.clone();
        let (entry, _) = Central::at(tail.bytes(), directory.records[i].at)?;
        let at = reader.stream_position().map_err(read_error)?;
        // Most follow one another; what is in the buffer is kept then.
        reader
            .seek_relative(range.start.cast_signed() - at.cast_signed())
            .map_err(read_error)?;
        let mut head = [0; LOCAL_LEN];
        reader.read_exact(&mut head).map_err(read_error)?;
        let (name_len, extra_len) = (usize::from(le16(&head, 26)), usize::from(le16(&head, 28)));
        let names = (name_len + extra_len) as u64;
        let mut left = range.end - range.start;
        let needed = (LOCAL_LEN as u64 + names).saturating_add(entry.packed());
        if le32(&head, 0) != LOCAL_SIG || needed > left {
            return Err(corrupt("an entry isn't where the directory says"));
        }
        left -= LOCAL_LEN as u64;
        let mut start = head.to_vec();
        if let Fate::Rename(name) = &self.fates[owners[i]] {
            let mut old = vec![0; name_len + extra_len];
            reader.read_exact(&mut old).map_err(read_error)?;
            left -= names;
            start = rename_local(head, &old[name_len..], name)?;
        }
        out.write_all(&start).map_err(write_error)?;
        let len = start.len() as u64 + left;
        adding.progress.done += range.end - range.start - left;
        while left > 0 {
            if adding.cancelled() {
                return Ok(None);
            }
            let most = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
            let buf = &mut adding.buf[..most];
            reader.read_exact(buf).map_err(read_error)?;
            out.write_all(buf).map_err(write_error)?;
            left -= most as u64;
            adding.progress.done += most as u64;
            (self.opts.progress)(adding.progress);
        }
        Ok(Some(len))
    }

    /// The new directory, and how many records it has: those of the entries that stay, in their
    /// order, now at `places`, then the ones in `new`.
    fn directory(
        &self,
        places: &[u64],
        new: Option<&Tail>,
    ) -> Result<(Vec<u8>, u64), ArchiveError> {
        let old = &*self.old;
        let mut out = Vec::with_capacity(old.tail.bytes().len());
        let mut count = 0;
        for (i, record) in old.directory.records.iter().enumerate() {
            let (mut entry, _) = Central::at(old.tail.bytes(), record.at)?;
            match &self.fates[old.owners[i]] {
                Fate::Drop => continue,
                Fate::Keep => {}
                Fate::Rename(name) => entry.rename(name, self.opts.decode_legacy),
            }
            entry.write(places[i], &mut out)?;
            count += 1;
        }
        if let Some(new) = new {
            for at in new.records() {
                let (entry, _) = Central::at(new.bytes(), at)?;
                entry.write(entry.offset, &mut out)?;
                count += 1;
            }
        }
        Ok((out, count))
    }

    /// Reads the new zip back and holds it against what it should be: the directory as it was
    /// written, the entries that stay and the new ones and no others, each where the directory
    /// says.
    fn check(&self, start: u64, directory: &[u8], added: &Added) -> Result<(), ArchiveError> {
        let (zip, tail) = read_tail(self.file)?;
        let stay = self.fates.iter().filter(|fate| **fate != Fate::Drop);
        let expected = stay.count() as u64 + added.files + added.dirs;
        if tail.start() != start
            || !tail.bytes().starts_with(directory)
            || zip.len() as u64 != expected
        {
            return Err(ArchiveError::CheckFailed);
        }
        let names: BTreeSet<Vec<u8>> = (0..zip.len())
            .filter_map(|index| zip.entry(index).ok())
            .map(|entry| entry.name_raw().to_vec())
            .collect();
        let renamed = self.fates.iter().filter_map(|fate| match fate {
            Fate::Rename(name) => Some(name),
            Fate::Keep | Fate::Drop => None,
        });
        let new = self.entries.iter().filter_map(|entry| match entry {
            Entry::File { path, .. } if added.skipped.contains(path) => None,
            Entry::File { name, .. } | Entry::Dir { name, .. } => Some(name),
        });
        let mut asked = renamed.chain(new);
        if !asked.all(|name| names.contains(name.as_bytes())) {
            return Err(ArchiveError::CheckFailed);
        }
        let mut reader = BufReader::new(self.file);
        let mut at = reader.seek(SeekFrom::Start(0)).map_err(write_error)?;
        for record in tail.records() {
            let (entry, _) = Central::at(tail.bytes(), record)?;
            let mut mark = [0; 4];
            reader
                .seek_relative(entry.offset.cast_signed() - at.cast_signed())
                .and_then(|()| reader.read_exact(&mut mark))
                .map_err(write_error)?;
            at = entry.offset + mark.len() as u64;
            if u32::from_le_bytes(mark) != LOCAL_SIG {
                return Err(ArchiveError::CheckFailed);
            }
        }
        Ok(())
    }
}

/// The entries and the end of the zip that `file` is, as it was written.
fn read_tail(file: &File) -> Result<(Arc<ZipArchiveMetadata>, Tail), ArchiveError> {
    let zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|source| ArchiveError::Zip { source })?;
    let (start, entries) = (zip.central_directory_start(), zip.metadata());
    let tail = Tail::read(&mut zip.into_inner(), start).map_err(write_error)?;
    Ok((entries, tail))
}
