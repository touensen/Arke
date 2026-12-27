// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The trash, as the freedesktop.org Trash specification 1.0 lays it out (the Recycle Bin of
//! Arke's pages), so what Arke deletes shows in the desktop's file manager and the other way
//! round.
//!
//! The home trash is `$XDG_DATA_HOME/Trash`; a file on another file system goes to that file
//! system's own trash, `$topdir/.Trash/$uid` or `$topdir/.Trash-$uid`, so that moving it is a
//! rename: nothing is ever copied across file systems. Each trash holds `files/` (the items),
//! `info/` (one `.trashinfo` file per item: where it came from and when it was deleted) and,
//! in the cases the specification names, `directorysizes` (the sizes of folders, so they are
//! not summed again for every listing).

use std::collections::HashMap;
use std::ffi::{CString, OsStr, OsString};
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::mounts::{self, Mount};
use super::time::local_time;
use super::xdg;

/// The extension of the record kept for each item.
const INFO_EXT: &[u8] = b".trashinfo";
/// The longest name a file system takes (bytes).
const NAME_MAX: usize = 255;
/// How many names are tried for an item before giving up (`a.txt`, `a.txt.2`, ...).
const MAX_TRIES: u32 = 100_000;
/// Items handed to the caller at a time while listing.
const CHUNK: usize = 64;

/// Where an item went: the path it had, and the one it has in the trash now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trashed {
    /// The path the item was deleted from.
    pub original: PathBuf,
    /// Its path in the trash (`<trash>/files/<name>`): [`restore`] and [`purge`] take it.
    pub in_trash: PathBuf,
}

/// An item in some trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashedItem {
    /// Its path in the trash (`<trash>/files/<name>`).
    pub in_trash: PathBuf,
    /// The path it was deleted from.
    pub original: PathBuf,
    /// When it was deleted, as the record says it (local time); `None` when unreadable.
    pub deleted: Option<SystemTime>,
    /// Whether it is a folder (a link to a folder is not).
    pub is_dir: bool,
    /// Its size in bytes; for a folder the sum of the sizes of what is inside.
    pub size: u64,
}

/// An item that could not be removed for good: the path (inside the item, or the item itself)
/// and why.
#[derive(Debug)]
pub struct PurgeError {
    /// What could not be removed.
    pub path: PathBuf,
    /// Why.
    pub error: io::Error,
}

/// A trash folder.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Bin {
    /// The trash folder itself (the one with `files` and `info` in it).
    root: PathBuf,
    /// The top directory of the file system it serves, for those on other file systems than the
    /// home trash's: their records hold paths relative to it.
    topdir: Option<PathBuf>,
}

impl Bin {
    fn new(root: PathBuf) -> Self {
        let topdir = topdir_of(&root);
        Self { root, topdir }
    }

    fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    fn info(&self) -> PathBuf {
        self.root.join("info")
    }

    fn sizes_file(&self) -> PathBuf {
        self.root.join("directorysizes")
    }

    /// The record of the item stored as `name`.
    fn info_of(&self, name: &OsStr) -> PathBuf {
        let mut file = name.to_os_string();
        file.push(OsStr::from_bytes(INFO_EXT));
        self.info().join(file)
    }

    /// The trash and the stored name of the item at `in_trash` (`<trash>/files/<name>`).
    fn of_item(in_trash: &Path) -> io::Result<(Self, OsString)> {
        let bad = || io::Error::new(io::ErrorKind::InvalidInput, "not an item of a trash");
        let files = in_trash.parent().ok_or_else(bad)?;
        if files.file_name() != Some(OsStr::new("files")) {
            return Err(bad());
        }
        let root = files.parent().ok_or_else(bad)?;
        let name = in_trash.file_name().ok_or_else(bad)?;
        Ok((Self::new(root.to_path_buf()), name.to_os_string()))
    }

    /// The path a record gives: itself when absolute, else under the top directory.
    fn resolve(&self, recorded: &Path) -> Option<PathBuf> {
        if recorded.is_absolute() {
            Some(recorded.to_path_buf())
        } else {
            self.topdir.as_ref().map(|top| top.join(recorded))
        }
    }
}

/// The top directory a trash folder serves: `$topdir/.Trash-$uid` and `$topdir/.Trash/$uid` have
/// one, the home trash (and anything else) none.
fn topdir_of(root: &Path) -> Option<PathBuf> {
    let parent = root.parent()?;
    if root.file_name()?.as_bytes().starts_with(b".Trash-") {
        return Some(parent.to_path_buf());
    }
    if parent.file_name() == Some(OsStr::new(".Trash")) {
        return parent.parent().map(Path::to_path_buf);
    }
    None
}

/// What a lookup of `$topdir/.Trash` found, without following a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirFacts {
    is_dir: bool,
    is_symlink: bool,
    sticky: bool,
}

fn dir_facts(path: &Path) -> Option<DirFacts> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(DirFacts {
        is_dir: meta.is_dir(),
        is_symlink: meta.file_type().is_symlink(),
        sticky: meta.mode() & 0o1000 != 0,
    })
}

/// Whether `$topdir/.Trash` may hold users' trashes: a folder with the sticky bit that is not a
/// link (anyone else could have put a link there). `None`: there is none.
fn shared_is_usable(facts: Option<DirFacts>) -> bool {
    facts.is_some_and(|f| f.is_dir && !f.is_symlink && f.sticky)
}

/// The trash folder of user `uid` on the file system at `topdir`: in the shared `.Trash` when
/// that is usable, else the user's own `.Trash-$uid`.
fn volume_bin_root(topdir: &Path, uid: u32, shared_usable: bool) -> PathBuf {
    if shared_usable {
        topdir.join(".Trash").join(uid.to_string())
    } else {
        topdir.join(format!(".Trash-{uid}"))
    }
}

fn current_uid() -> u32 {
    // SAFETY: `getuid` has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

fn unsupported(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, why.to_owned())
}

/// Makes the trash folder with its `files` and `info` (mode 0700). With `check_owner`, one that
/// is already there must be a real folder of ours: on a file system others share, somebody else
/// could have put a link or a folder of theirs where it goes.
fn make_bin(bin: &Bin, check_owner: bool) -> io::Result<()> {
    if check_owner {
        match std::fs::symlink_metadata(&bin.root) {
            Ok(meta) => {
                if !meta.is_dir() || meta.uid() != current_uid() {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(bin.files())?;
    builder.create(bin.info())
}

/// The home trash, made if it isn't there.
fn home_bin() -> io::Result<Bin> {
    let home = xdg::data_home().ok_or_else(|| unsupported("no data home"))?;
    let bin = Bin::new(home.join("Trash"));
    make_bin(&bin, false)?;
    Ok(bin)
}

/// The trash of the file system at `topdir`, made if it isn't there: `.Trash/$uid` when the
/// shared `.Trash` is usable, else `.Trash-$uid`. `Unsupported` when neither can be had (a
/// read-only file system, or a folder we may not write in).
fn volume_bin(topdir: &Path) -> io::Result<Bin> {
    let uid = current_uid();
    let facts = dir_facts(&topdir.join(".Trash"));
    let shared = shared_is_usable(facts);
    if facts.is_some() && !shared {
        log::warn!(
            "{}/.Trash is not usable (it needs the sticky bit and must not be a link)",
            topdir.display()
        );
    }
    if shared {
        let bin = Bin::new(volume_bin_root(topdir, uid, true));
        if make_bin(&bin, true).is_ok() {
            return Ok(bin);
        }
    }
    let bin = Bin::new(volume_bin_root(topdir, uid, false));
    make_bin(&bin, true).map_err(|e| {
        let refused = matches!(
            e.kind(),
            io::ErrorKind::PermissionDenied
                | io::ErrorKind::ReadOnlyFilesystem
                | io::ErrorKind::NotFound
        );
        if refused {
            unsupported("no trash can be made on this file system")
        } else {
            e
        }
    })?;
    Ok(bin)
}

/// The mount `path`'s folder is on, when it is one that may have a trash: not a share (slow, and
/// the files aren't ours to keep on another machine's disk).
fn local_mount_of(parent: &Path) -> io::Result<Mount> {
    let real = std::fs::canonicalize(parent)?;
    let all = mounts::mounts();
    mounts::mount_of(&all, &real)
        .filter(|m| !m.is_network())
        .cloned()
        .ok_or_else(|| unsupported("no trash on this file system"))
}

/// Moves `path` into the trash. A file on the home trash's file system goes to the home trash;
/// one on another goes to that file system's own trash.
///
/// # Errors
/// [`io::ErrorKind::Unsupported`] when the file system has no usable trash (nothing is
/// deleted then); any other error is the system's own.
pub fn trash(path: &Path) -> io::Result<Trashed> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path is not absolute",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no name"))?;
    let parent = path.parent().unwrap_or(path);
    let meta = std::fs::symlink_metadata(path)?;
    let home = home_bin()?;
    let (bin, recorded) = if meta.dev() == std::fs::metadata(&home.root)?.dev() {
        (home, path.to_path_buf())
    } else {
        let mount = local_mount_of(parent)?;
        let bin = volume_bin(&mount.point)?;
        // Its trash must be on the same file system as the item, or it can't be a rename.
        if std::fs::metadata(&bin.root)?.dev() != meta.dev() {
            return Err(unsupported("the trash is on another file system"));
        }
        let real_parent = std::fs::canonicalize(parent)?;
        let inside = real_parent
            .strip_prefix(&mount.point)
            .ok()
            .ok_or_else(|| unsupported("the folder is outside its mount"))?;
        (bin, inside.join(name))
    };
    let in_trash = move_in(&bin, path, name, &recorded)?;
    Ok(Trashed {
        original: path.to_path_buf(),
        in_trash,
    })
}

/// Writes the record and renames `path` into `bin`, under `name` or, when that is taken there,
/// `name.2`, `name.3`... The record is made first, with `O_EXCL`, so two programs deleting files
/// of the same name never pick the same one.
fn move_in(bin: &Bin, path: &Path, name: &OsStr, recorded: &Path) -> io::Result<PathBuf> {
    let text = info_text(recorded, &deletion_date(now_secs()));
    for attempt in 1..=MAX_TRIES {
        let stored = stored_name(name, attempt);
        let info = bin.info_of(&stored);
        let target = bin.files().join(&stored);
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let moved = file
            .write_all(text.as_bytes())
            .and_then(|()| rename_noreplace(path, &target));
        drop(file);
        match moved {
            Ok(()) => return Ok(target),
            Err(e) => {
                let _ = std::fs::remove_file(&info);
                match e.kind() {
                    // Something (not recorded) is in `files` under that name.
                    io::ErrorKind::AlreadyExists => {}
                    _ if e.raw_os_error() == Some(libc::EXDEV) => {
                        return Err(unsupported("the trash is on another file system"));
                    }
                    _ => return Err(e),
                }
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name in the trash",
    ))
}

/// The name the `attempt`th try stores an item under: its own, then `.2`, `.3`... Cut short, if
/// it must be, so that the record (`<name>.trashinfo`) still fits a file name.
fn stored_name(name: &OsStr, attempt: u32) -> OsString {
    let suffix = if attempt <= 1 {
        String::new()
    } else {
        format!(".{attempt}")
    };
    let room = NAME_MAX - INFO_EXT.len() - suffix.len();
    let bytes = name.as_bytes();
    let mut out = bytes.get(..room).unwrap_or(bytes).to_vec();
    out.extend_from_slice(suffix.as_bytes());
    OsString::from_vec(out)
}

/// `rename`, but never over something that is already there (it would be lost): `EEXIST`
/// instead. File systems that don't know the flag get a look first.
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let old = CString::new(from.as_os_str().as_bytes())?;
    let new = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are NUL-terminated and live for the call; `AT_FDCWD` makes them relative
    // to the working folder, as for `rename`.
    let done = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            old.as_ptr(),
            libc::AT_FDCWD,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            std::fs::rename(from, to)
        }
        _ => Err(err),
    }
}

/// Puts the item at `in_trash` (a path [`trash`] or [`list_each`] gave) back where it was
/// deleted from, makes the folders on the way that are gone, and removes its record. Returns the
/// path it has again.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`] when something is at the original path now;
/// [`io::ErrorKind::NotFound`] when the item or its record is gone; the system's error else.
pub fn restore(in_trash: &Path) -> io::Result<PathBuf> {
    let (bin, name) = Bin::of_item(in_trash)?;
    let info_path = bin.info_of(&name);
    let info = parse_info(&std::fs::read(&info_path)?)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the record is unreadable"))?;
    let original = bin
        .resolve(&info.path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the record has no folder"))?;
    std::fs::symlink_metadata(in_trash)?;
    if std::fs::symlink_metadata(&original).is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    if let Some(parent) = original.parent() {
        std::fs::create_dir_all(parent)?;
    }
    rename_noreplace(in_trash, &original).map_err(|e| {
        if e.raw_os_error() == Some(libc::EXDEV) {
            io::Error::new(
                io::ErrorKind::CrossesDevices,
                "the original folder is on another file system now",
            )
        } else {
            e
        }
    })?;
    if let Err(e) = std::fs::remove_file(&info_path) {
        log::warn!("trash: cannot remove {}: {e}", info_path.display());
    }
    forget_size(&bin, &name);
    Ok(original)
}

/// Whether `path` is an item of a trash (`<trash>/files/<name>`, with the trash's `info` beside
/// `files`): what [`purge`] and [`restore`] take.
pub fn is_item(path: &Path) -> bool {
    Bin::of_item(path).is_ok_and(|(bin, _)| bin.info().is_dir())
}

/// Deletes the item at `in_trash` for good, and its record. `removed` is called after each file
/// or folder gone; when it returns `false`, the deleting stops (the rest stays, still listed) and
/// the answer is `Ok(false)`. `Ok(true)`: all gone. A file that can't be removed does not stop
/// the others; the first one that failed is the error (and the item stays, with what is left).
///
/// # Errors
/// What could not be removed, and why.
pub fn purge(in_trash: &Path, removed: &mut dyn FnMut() -> bool) -> Result<bool, PurgeError> {
    let (bin, name) = Bin::of_item(in_trash).map_err(|error| PurgeError {
        path: in_trash.to_path_buf(),
        error,
    })?;
    if !remove_tree(in_trash, removed)? {
        return Ok(false);
    }
    let info = bin.info_of(&name);
    match std::fs::remove_file(&info) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(PurgeError { path: info, error }),
    }
    forget_size(&bin, &name);
    Ok(true)
}

/// Removes `root` and all inside it, links as links (never what they point to), a folder
/// without permission to write in it opened up first. Without recursion: a folder can be nested
/// deeper than a stack allows.
fn remove_tree(root: &Path, removed: &mut dyn FnMut() -> bool) -> Result<bool, PurgeError> {
    let mut failure: Option<PurgeError> = None;
    let note = |failure: &mut Option<PurgeError>, path: PathBuf, error: io::Error| {
        if failure.is_none() {
            *failure = Some(PurgeError { path, error });
        }
    };
    // Each folder comes twice: to list it, then (after its contents) to remove it.
    let mut stack = vec![(root.to_path_buf(), false)];
    while let Some((path, listed)) = stack.pop() {
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                note(&mut failure, path, e);
                continue;
            }
        };
        if meta.is_dir() {
            if !listed {
                open_up(&path, &meta);
                stack.push((path.clone(), true));
                match std::fs::read_dir(&path) {
                    Ok(children) => {
                        stack.extend(children.flatten().map(|c| (c.path(), false)));
                    }
                    Err(e) => note(&mut failure, path, e),
                }
                continue;
            }
            if let Err(e) = std::fs::remove_dir(&path) {
                // After a failure inside it, the folder is rightly not empty: that is the failure.
                if failure.is_none() && e.kind() != io::ErrorKind::NotFound {
                    note(&mut failure, path, e);
                }
                continue;
            }
        } else if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != io::ErrorKind::NotFound {
                note(&mut failure, path, e);
            }
            continue;
        }
        if !removed() {
            return Ok(false);
        }
    }
    failure.map_or(Ok(true), Err)
}

/// Gives the owner all rights to a folder that lacks them, so what is inside can go.
fn open_up(path: &Path, meta: &std::fs::Metadata) {
    let mode = meta.permissions().mode();
    if mode & 0o700 != 0o700
        && let Err(e) =
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700))
    {
        log::debug!("trash: cannot open up {}: {e}", path.display());
    }
}

/// The trash folders there are: the home trash, then those of the mounted file systems, local
/// ones first (a share that doesn't answer holds up only what comes after it).
fn bins() -> Vec<Bin> {
    let mut out = Vec::new();
    if let Some(home) = xdg::data_home() {
        let root = home.join("Trash");
        if root.is_dir() {
            out.push(Bin::new(root));
        }
    }
    let uid = current_uid();
    let all = mounts::mounts();
    let (remote, local): (Vec<&Mount>, Vec<&Mount>) = all
        .iter()
        .filter(|m| m.fs_type != "autofs")
        .partition(|m| m.is_network());
    let mut seen: Vec<&Path> = Vec::new();
    for mount in local.into_iter().chain(remote) {
        if seen.contains(&mount.point.as_path()) {
            continue;
        }
        seen.push(&mount.point);
        for bin in volume_bins(&mount.point, uid) {
            if !out.iter().any(|b| b.root == bin.root) {
                out.push(bin);
            }
        }
    }
    out
}

/// The trashes of user `uid` there are on the file system at `topdir`.
fn volume_bins(topdir: &Path, uid: u32) -> Vec<Bin> {
    let mut out = Vec::new();
    if shared_is_usable(dir_facts(&topdir.join(".Trash"))) {
        let root = volume_bin_root(topdir, uid, true);
        if dir_facts(&root).is_some_and(|f| f.is_dir && !f.is_symlink) {
            out.push(Bin::new(root));
        }
    }
    let root = volume_bin_root(topdir, uid, false);
    if dir_facts(&root).is_some_and(|f| f.is_dir && !f.is_symlink) {
        out.push(Bin::new(root));
    }
    out
}

/// Lists the items of all trashes (the home trash and those of every mounted file system),
/// handing `found` a few at a time as they are read; `found` returns `false` to stop there.
/// Read only (apart from keeping folders' sizes in `directorysizes`). Call from a background
/// thread: it reads many folders, and a share can be slow.
pub fn list_each(found: &mut dyn FnMut(Vec<TrashedItem>) -> bool) {
    for bin in bins() {
        if !list_bin(&bin, found) {
            return;
        }
    }
}

/// One trash's items into `found`; `false` once `found` asked to stop. Items without a readable
/// record, and records without an item, are left out (as other file managers leave them out).
fn list_bin(bin: &Bin, found: &mut dyn FnMut(Vec<TrashedItem>) -> bool) -> bool {
    let Ok(records) = std::fs::read_dir(bin.info()) else {
        return true;
    };
    let mut sizes = read_sizes(bin);
    let mut learned = false;
    let mut batch = Vec::with_capacity(CHUNK);
    let mut going = true;
    for record in records.flatten() {
        let Some(item) = read_item(bin, &record, &mut sizes, &mut learned) else {
            continue;
        };
        batch.push(item);
        if batch.len() >= CHUNK && !found(std::mem::take(&mut batch)) {
            going = false;
            break;
        }
    }
    if going && !batch.is_empty() {
        going = found(batch);
    }
    if learned {
        write_sizes(bin, &sizes);
    }
    going
}

/// The item a record in `info/` is for.
fn read_item(
    bin: &Bin,
    record: &std::fs::DirEntry,
    sizes: &mut HashMap<OsString, (u64, i64)>,
    learned: &mut bool,
) -> Option<TrashedItem> {
    let file = record.file_name();
    let stem = OsStr::from_bytes(file.as_bytes().strip_suffix(INFO_EXT)?);
    let in_trash = bin.files().join(stem);
    let meta = std::fs::symlink_metadata(&in_trash).ok()?;
    let info = parse_info(&std::fs::read(record.path()).ok()?)?;
    let original = bin.resolve(&info.path)?;
    let is_dir = meta.is_dir();
    let size = if is_dir {
        let stamp = record.metadata().ok()?.mtime();
        match sizes.get(stem) {
            Some(&(size, at)) if at == stamp => size,
            _ => {
                let size = tree_size(&in_trash);
                sizes.insert(stem.to_os_string(), (size, stamp));
                *learned = true;
                size
            }
        }
    } else {
        meta.len()
    };
    Some(TrashedItem {
        in_trash,
        original,
        deleted: info
            .deleted
            .as_deref()
            .and_then(parse_date)
            .and_then(local_to_system),
        is_dir,
        size,
    })
}

/// The size of the item at `in_trash`: a file's own, a folder's the total of what is inside it
/// (from `directorysizes` when that has it, else summed and kept there).
///
/// # Errors
/// The system's error when the item can't be looked at.
pub fn item_size(in_trash: &Path) -> io::Result<u64> {
    let meta = std::fs::symlink_metadata(in_trash)?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let (bin, name) = Bin::of_item(in_trash)?;
    let mut sizes = read_sizes(&bin);
    let stamp = std::fs::metadata(bin.info_of(&name))
        .map(|m| m.mtime())
        .ok();
    if let (Some(stamp), Some(&(size, at))) = (stamp, sizes.get(&name))
        && at == stamp
    {
        return Ok(size);
    }
    let size = tree_size(in_trash);
    if let Some(stamp) = stamp {
        sizes.insert(name, (size, stamp));
        write_sizes(&bin, &sizes);
    }
    Ok(size)
}

/// The total size of the files under `root`, links counted as links (their own size).
fn tree_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(children) = std::fs::read_dir(&path) {
                stack.extend(children.flatten().map(|c| c.path()));
            }
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Whether deleting `path` can go to a trash: it is on the home trash's file system, or on one
/// whose trash exists or can be made. A guess from what the file system says, for the question
/// to be cheap (nothing is made, and a share is never asked): a read-only one says no.
pub fn can_trash(path: &Path) -> bool {
    let Some(data_home) = xdg::data_home() else {
        return false;
    };
    let parent = path.parent().unwrap_or(path);
    let Ok(meta) = std::fs::symlink_metadata(path).or_else(|_| std::fs::metadata(parent)) else {
        return false;
    };
    // The home trash may not be made yet: its first folder that is there is on its file system.
    let home_dev = data_home
        .join("Trash")
        .ancestors()
        .find_map(|dir| std::fs::metadata(dir).ok())
        .map(|m| m.dev());
    if home_dev == Some(meta.dev()) {
        return true;
    }
    let Ok(mount) = local_mount_of(parent) else {
        return false;
    };
    let uid = current_uid();
    let shared = shared_is_usable(dir_facts(&mount.point.join(".Trash")));
    if shared || !volume_bins(&mount.point, uid).is_empty() {
        return true;
    }
    let Ok(top) = CString::new(mount.point.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `top` is NUL-terminated and lives for the call; `access` only reads.
    unsafe { libc::access(top.as_ptr(), libc::W_OK) == 0 }
}

// The record of an item.

/// What a `.trashinfo` file says.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Info {
    /// Where the item was: absolute, or relative to its trash's top directory.
    path: PathBuf,
    /// When it was deleted: `YYYY-MM-DDThh:mm:ss`, local time.
    deleted: Option<String>,
}

/// The text of a record.
fn info_text(path: &Path, date: &str) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={date}\n",
        encode(path.as_os_str().as_bytes())
    )
}

/// What the record `bytes` says; `None` without a `Path`. Keys outside the `[Trash Info]` group
/// are not looked at, and the first of a key wins.
fn parse_info(bytes: &[u8]) -> Option<Info> {
    let mut in_group = false;
    let mut path = None;
    let mut deleted = None;
    for line in bytes.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(b"[") {
            in_group = line.trim_ascii() == b"[Trash Info]";
            continue;
        }
        if !in_group {
            continue;
        }
        let Some(at) = line.iter().position(|&b| b == b'=') else {
            continue;
        };
        let (key, value) = (line[..at].trim_ascii(), line[at + 1..].trim_ascii());
        match key {
            b"Path" if path.is_none() => {
                path = Some(PathBuf::from(OsString::from_vec(decode(value))));
            }
            b"DeletionDate" if deleted.is_none() => {
                deleted = Some(String::from_utf8_lossy(value).into_owned());
            }
            _ => {}
        }
    }
    Some(Info {
        path: path.filter(|p| !p.as_os_str().is_empty())?,
        deleted,
    })
}

/// `bytes` as a URI path: letters, digits and `-._~/` as they are, the rest as `%XX`.
fn encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 15)]));
        }
    }
    out
}

/// Undoes [`encode`]; a `%` not followed by two hex digits stays as it is.
fn decode(bytes: &[u8]) -> Vec<u8> {
    let hex = |b: u8| {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let value = (bytes[i] == b'%')
            .then(|| Some((hex(*bytes.get(i + 1)?)? << 4) | hex(*bytes.get(i + 2)?)?))
            .flatten();
        if let Some(byte) = value {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

// Dates.

/// A date and time as a record writes it (no time zone: the local one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Civil {
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    second: i32,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// `unix_secs` on the local clock as `YYYY-MM-DDThh:mm:ss`.
fn deletion_date(unix_secs: i64) -> String {
    let t = local_time(unix_secs);
    let (year, month, day, hour, minute, second) = t.map_or((1970, 1, 1, 0, 0, 0), |t| {
        (t.year, t.month, t.day, t.hour, t.minute, t.second)
    });
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

/// The date and time in `text` (`YYYY-MM-DDThh:mm:ss`, anything after the seconds left out).
fn parse_date(text: &str) -> Option<Civil> {
    let bytes = text.trim().as_bytes();
    let number = |from: usize, to: usize| -> Option<i32> {
        let digits = bytes.get(from..to)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(digits).ok()?.parse().ok()
    };
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if separators.iter().any(|&(at, c)| bytes.get(at) != Some(&c)) {
        return None;
    }
    let civil = Civil {
        year: number(0, 4)?,
        month: number(5, 7)?,
        day: number(8, 10)?,
        hour: number(11, 13)?,
        minute: number(14, 16)?,
        second: number(17, 19)?,
    };
    let fits = (1..=12).contains(&civil.month)
        && (1..=31).contains(&civil.day)
        && civil.hour <= 23
        && civil.minute <= 59
        && civil.second <= 60;
    fits.then_some(civil)
}

/// The moment the local clock showed `civil`.
fn local_to_system(civil: Civil) -> Option<SystemTime> {
    // SAFETY: `tm` is plain data (and, on glibc, a zone name pointer that all zeros leaves null);
    // all zeros is a valid value, filled in below.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = civil.year - 1900;
    tm.tm_mon = civil.month - 1;
    tm.tm_mday = civil.day;
    tm.tm_hour = civil.hour;
    tm.tm_min = civil.minute;
    tm.tm_sec = civil.second;
    // The zone decides whether summer time was in force then.
    tm.tm_isdst = -1;
    // SAFETY: `tm` is valid for reading and writing for the call.
    let secs = unsafe { libc::mktime(&raw mut tm) };
    let secs = u64::try_from(secs).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}

// `directorysizes`: what each folder in the trash adds up to, so a listing needn't walk them.
// One line per folder: `<size> <mtime of its record> <name as a URI path>`; a line whose time
// is not the record's belongs to an older item of that name.

fn read_sizes(bin: &Bin) -> HashMap<OsString, (u64, i64)> {
    let Ok(bytes) = std::fs::read(bin.sizes_file()) else {
        return HashMap::new();
    };
    bytes
        .split(|&b| b == b'\n')
        .filter_map(|line| {
            let mut parts = line.splitn(3, |&b| b == b' ');
            let number = |part: &[u8]| std::str::from_utf8(part).ok()?.parse::<i64>().ok();
            let size = u64::try_from(number(parts.next()?)?).ok()?;
            let stamp = number(parts.next()?)?;
            let name = OsString::from_vec(decode(parts.next()?));
            Some((name, (size, stamp)))
        })
        .collect()
}

/// Writes `sizes` as the trash's `directorysizes`, by writing a file beside it and renaming it
/// over, so a reader never sees half of it. Failing costs only a later sum.
fn write_sizes(bin: &Bin, sizes: &HashMap<OsString, (u64, i64)>) {
    let mut lines: Vec<(&OsString, &(u64, i64))> = sizes.iter().collect();
    lines.sort();
    let mut text = String::new();
    for (name, (size, stamp)) in lines {
        let _ = writeln!(text, "{size} {stamp} {}", encode(name.as_bytes()));
    }
    let temp = bin
        .root
        .join(format!("directorysizes.{}", std::process::id()));
    let written =
        std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, bin.sizes_file()));
    if let Err(e) = written {
        log::debug!("trash: cannot write {}: {e}", bin.sizes_file().display());
        let _ = std::fs::remove_file(&temp);
    }
}

/// Drops the folder stored as `name` from `directorysizes`, after it left the trash.
fn forget_size(bin: &Bin, name: &OsStr) {
    let mut sizes = read_sizes(bin);
    if sizes.remove(name).is_some() {
        write_sizes(bin, &sizes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home-style trash (absolute paths in its records) in a folder of its own.
    fn home_style(dir: &Path) -> Bin {
        let bin = Bin::new(dir.join("Trash"));
        make_bin(&bin, false).unwrap();
        bin
    }

    fn file_in(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_record_reads_back_what_was_written() {
        let path = Path::new("/home/me/Documents/report.txt");
        let text = info_text(path, "2024-07-01T09:30:05");
        assert!(text.starts_with("[Trash Info]\nPath=/home/me/Documents/report.txt\n"));
        let info = parse_info(text.as_bytes()).unwrap();
        assert_eq!(info.path, path);
        assert_eq!(info.deleted.as_deref(), Some("2024-07-01T09:30:05"));
    }

    #[test]
    fn odd_names_survive_the_encoding() {
        let names: [&[u8]; 6] = [
            b"/a b/c%d/100% sure #1?.txt",
            "/home/me/\u{4e2d}\u{6587} \u{1f600}.txt".as_bytes(),
            b"/tmp/new\nline",
            b"/tmp/tab\there=sign",
            b"/tmp/not-utf8-\xff\xfe",
            b"/tmp/[Trash Info]",
        ];
        for name in names {
            let path = PathBuf::from(OsStr::from_bytes(name));
            let text = info_text(&path, "2024-07-01T09:30:05");
            // One line each: nothing in a name can break the record apart.
            assert_eq!(text.lines().count(), 3, "{text:?}");
            assert_eq!(parse_info(text.as_bytes()).unwrap().path, path, "{text:?}");
        }
        assert_eq!(encode(b"/a b"), "/a%20b");
        assert_eq!(decode(b"/a%20b%2"), b"/a b%2");
        assert_eq!(decode(b"100%zz"), b"100%zz");
    }

    #[test]
    fn records_of_other_programs_are_read() {
        // A key in another group is not ours; CRLF and spaces around `=` are tolerated.
        let text = b"[Other]\r\nPath=/wrong\r\n[Trash Info]\r\nDeletionDate = 2020-01-02T03:04:05\r\nPath = /right%20here\r\nPath=/second\r\n";
        let info = parse_info(text).unwrap();
        assert_eq!(info.path, Path::new("/right here"));
        assert_eq!(info.deleted.as_deref(), Some("2020-01-02T03:04:05"));
        assert_eq!(
            parse_info(b"[Trash Info]\nDeletionDate=2020-01-02T03:04:05\n"),
            None
        );
        assert_eq!(parse_info(b"Path=/outside/any/group\n"), None);
    }

    #[test]
    fn dates_round_trip_through_the_local_clock() {
        let secs = 1_700_000_000;
        let text = deletion_date(secs);
        let civil = parse_date(&text).unwrap();
        let back = local_to_system(civil).unwrap();
        assert_eq!(back, UNIX_EPOCH + Duration::from_secs(secs.unsigned_abs()));
        assert_eq!(parse_date("2024-13-01T00:00:00"), None);
        assert_eq!(parse_date("2024-01-01 00:00:00"), None);
        assert_eq!(parse_date("nonsense"), None);
        assert_eq!(
            parse_date("2024-07-01T09:30:05Z"),
            Some(Civil {
                year: 2024,
                month: 7,
                day: 1,
                hour: 9,
                minute: 30,
                second: 5
            })
        );
    }

    #[test]
    fn the_shared_trash_is_used_only_when_it_is_safe() {
        let good = DirFacts {
            is_dir: true,
            is_symlink: false,
            sticky: true,
        };
        assert!(shared_is_usable(Some(good)));
        assert!(!shared_is_usable(None));
        assert!(!shared_is_usable(Some(DirFacts {
            sticky: false,
            ..good
        })));
        assert!(!shared_is_usable(Some(DirFacts {
            is_symlink: true,
            ..good
        })));
        assert!(!shared_is_usable(Some(DirFacts {
            is_dir: false,
            ..good
        })));
        let top = Path::new("/mnt/usb");
        assert_eq!(
            volume_bin_root(top, 1000, true),
            Path::new("/mnt/usb/.Trash/1000")
        );
        assert_eq!(
            volume_bin_root(top, 1000, false),
            Path::new("/mnt/usb/.Trash-1000")
        );
    }

    #[test]
    fn a_trash_knows_its_top_directory() {
        assert_eq!(
            topdir_of(Path::new("/mnt/usb/.Trash-1000")),
            Some(PathBuf::from("/mnt/usb"))
        );
        assert_eq!(
            topdir_of(Path::new("/mnt/usb/.Trash/1000")),
            Some(PathBuf::from("/mnt/usb"))
        );
        assert_eq!(topdir_of(Path::new("/home/me/.local/share/Trash")), None);
        let bin = Bin::new(PathBuf::from("/mnt/usb/.Trash-1000"));
        assert_eq!(
            bin.resolve(Path::new("photos/a.jpg")),
            Some(PathBuf::from("/mnt/usb/photos/a.jpg"))
        );
        assert_eq!(
            bin.resolve(Path::new("/abs/a.jpg")),
            Some(PathBuf::from("/abs/a.jpg"))
        );
        let home = Bin::new(PathBuf::from("/home/me/.local/share/Trash"));
        assert_eq!(home.resolve(Path::new("relative")), None);
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let bin = home_style(dir.path());
        let one = dir.path().join("one");
        let two = dir.path().join("two");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let names = ["a.txt", "a.txt", "a.txt"];
        let mut stored = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let from = file_in(if i == 1 { &two } else { &one }, name, &i.to_string());
            let in_trash = move_in(&bin, &from, OsStr::new(name), &from).unwrap();
            assert!(!from.exists());
            stored.push(in_trash.file_name().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(stored, ["a.txt", "a.txt.2", "a.txt.3"]);
        assert!(bin.info().join("a.txt.3.trashinfo").is_file());
        // A leftover in `files` with no record is not written over either.
        std::fs::write(bin.files().join("b"), "old").unwrap();
        let b = file_in(&one, "b", "new");
        let in_trash = move_in(&bin, &b, OsStr::new("b"), &b).unwrap();
        assert_eq!(in_trash, bin.files().join("b.2"));
        assert_eq!(
            std::fs::read_to_string(bin.files().join("b")).unwrap(),
            "old"
        );
        assert!(!bin.info().join("b.trashinfo").exists());
    }

    #[test]
    fn long_names_leave_room_for_the_record() {
        let long = OsString::from("x".repeat(255));
        let first = stored_name(&long, 1);
        assert_eq!(first.len() + INFO_EXT.len(), NAME_MAX);
        let third = stored_name(&long, 3);
        assert!(third.len() + INFO_EXT.len() <= NAME_MAX);
        assert!(third.as_bytes().ends_with(b".3"));
        assert_eq!(stored_name(OsStr::new("short"), 1), OsString::from("short"));
        assert_eq!(
            stored_name(OsStr::new("short"), 4),
            OsString::from("short.4")
        );
    }

    #[test]
    fn restore_puts_it_back_and_makes_the_folders() {
        let dir = tempfile::tempdir().unwrap();
        let bin = home_style(dir.path());
        let folder = dir.path().join("docs/deep");
        std::fs::create_dir_all(&folder).unwrap();
        let original = file_in(&folder, "note.txt", "hello");
        let in_trash = move_in(&bin, &original, OsStr::new("note.txt"), &original).unwrap();
        std::fs::remove_dir_all(dir.path().join("docs")).unwrap();
        assert!(is_item(&in_trash));
        assert_eq!(restore(&in_trash).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "hello");
        assert!(!in_trash.exists());
        assert!(!bin.info().join("note.txt.trashinfo").exists());
    }

    #[test]
    fn restore_refuses_to_replace_something() {
        let dir = tempfile::tempdir().unwrap();
        let bin = home_style(dir.path());
        let original = file_in(dir.path(), "a.txt", "first");
        let in_trash = move_in(&bin, &original, OsStr::new("a.txt"), &original).unwrap();
        file_in(dir.path(), "a.txt", "second");
        let err = restore(&in_trash).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // Nothing was lost on either side.
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "second");
        assert_eq!(std::fs::read_to_string(&in_trash).unwrap(), "first");
        assert!(bin.info().join("a.txt.trashinfo").is_file());
    }

    #[test]
    fn restore_in_a_volume_trash_reads_paths_from_the_top_directory() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("usb");
        let bin = Bin::new(volume_bin_root(&top, 1000, false));
        make_bin(&bin, true).unwrap();
        assert_eq!(bin.topdir.as_deref(), Some(top.as_path()));
        let folder = top.join("photos");
        std::fs::create_dir_all(&folder).unwrap();
        let original = file_in(&folder, "a.jpg", "pixels");
        let recorded = Path::new("photos/a.jpg");
        let in_trash = move_in(&bin, &original, OsStr::new("a.jpg"), recorded).unwrap();
        let record = std::fs::read_to_string(bin.info().join("a.jpg.trashinfo")).unwrap();
        assert!(record.contains("\nPath=photos/a.jpg\n"), "{record}");
        assert_eq!(restore(&in_trash).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "pixels");
    }

    #[test]
    fn a_trash_lists_its_items_with_the_size_of_folders() {
        let dir = tempfile::tempdir().unwrap();
        let bin = home_style(dir.path());
        let file = file_in(dir.path(), "f.txt", "12345");
        let folder = dir.path().join("d");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        file_in(&folder, "x", "abc");
        file_in(&folder.join("sub"), "y", "defgh");
        move_in(&bin, &file, OsStr::new("f.txt"), &file).unwrap();
        let in_trash = move_in(&bin, &folder, OsStr::new("d"), &folder).unwrap();
        // An orphan (no record) is not listed.
        std::fs::write(bin.files().join("orphan"), "x").unwrap();
        let mut items = Vec::new();
        assert!(list_bin(&bin, &mut |batch| {
            items.extend(batch);
            true
        }));
        items.sort_by(|a, b| a.in_trash.cmp(&b.in_trash));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].original, folder);
        assert!(items[0].is_dir);
        assert_eq!(items[0].size, 8);
        assert!(items[0].deleted.is_some());
        assert_eq!(items[1].original, file);
        assert!(!items[1].is_dir);
        assert_eq!(items[1].size, 5);
        // The sum is kept, and read back from there.
        let kept = std::fs::read_to_string(bin.sizes_file()).unwrap();
        assert!(kept.starts_with("8 "), "{kept}");
        assert!(kept.trim_end().ends_with(" d"), "{kept}");
        assert_eq!(item_size(&in_trash).unwrap(), 8);
    }

    #[test]
    fn purge_removes_the_item_its_record_and_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let bin = home_style(dir.path());
        let folder = dir.path().join("d");
        std::fs::create_dir_all(folder.join("locked")).unwrap();
        file_in(&folder, "x", "abc");
        file_in(&folder.join("locked"), "y", "def");
        // The target of a link inside is not touched.
        let outside = file_in(dir.path(), "outside.txt", "keep");
        std::os::unix::fs::symlink(&outside, folder.join("link")).unwrap();
        std::fs::set_permissions(
            folder.join("locked"),
            std::fs::Permissions::from_mode(0o500),
        )
        .unwrap();
        let in_trash = move_in(&bin, &folder, OsStr::new("d"), &folder).unwrap();
        item_size(&in_trash).unwrap();
        assert!(bin.sizes_file().is_file());
        let mut count = 0;
        let done = purge(&in_trash, &mut || {
            count += 1;
            true
        })
        .unwrap();
        assert!(done);
        // x, y, locked, link and the folder itself.
        assert_eq!(count, 5);
        assert!(!in_trash.exists());
        assert!(!bin.info().join("d.trashinfo").exists());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(bin.sizes_file()).unwrap(), "");
    }

    #[test]
    fn purge_can_be_stopped_and_leaves_the_rest_listed() {
        let dir = tempfile::tempdir().unwrap();
        let bin = home_style(dir.path());
        let folder = dir.path().join("d");
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["a", "b", "c"] {
            file_in(&folder, name, name);
        }
        let in_trash = move_in(&bin, &folder, OsStr::new("d"), &folder).unwrap();
        let mut left = 2;
        let done = purge(&in_trash, &mut || {
            left -= 1;
            left > 0
        })
        .unwrap();
        assert!(!done);
        assert!(in_trash.is_dir());
        assert!(bin.info().join("d.trashinfo").is_file());
    }

    #[test]
    fn only_trash_items_are_purged() {
        let dir = tempfile::tempdir().unwrap();
        let stray = file_in(dir.path(), "precious.txt", "x");
        assert!(!is_item(&stray));
        assert!(purge(&stray, &mut || true).is_err());
        assert!(stray.exists());
        let bin = home_style(dir.path());
        assert!(!is_item(&bin.files()));
        assert!(!is_item(&bin.info().join("x")));
    }
}
