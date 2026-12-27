// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File operations on Linux: copying, moving, renaming, deleting (to the trash or for good), new
//! folders and files, and undoing them. There is no system copy engine to hand them to, so they
//! run here, item by item. Name conflicts are settled with the user before ([`SettledOp`]) and
//! nothing here asks; progress and cancel go through [`OpProgress`].
//!
//! - A move on one file system is a rename; to another, a copy, then the source deleted once its
//!   copy is complete.
//! - A file is written under a temporary name in the folder it goes to and gets its name once
//!   complete, so a cancel or a failure never leaves half a file under its name; a folder whose
//!   copy is cancelled is removed again. Contents go by reflink (`FICLONE`, where the file system
//!   shares blocks), else `copy_file_range` (in the kernel, or on the server of a network share),
//!   else reads and writes of large blocks, which suit spinning disks.
//! - Permissions and times are kept where the destination has them; links are copied as links,
//!   never followed.
//! - Nothing is written over but a file the user chose to replace ([`SettledOp::may_write`]); a
//!   name taken meanwhile is refused and reported.
//! - What is inside a folder is read and deleted through the folder, open, never by its path
//!   again ([`Src`], [`Run::remove_in`]), and no link is followed: a folder swapped for a link
//!   while the operation runs can't send a read or a delete somewhere else. That matters most
//!   where the operation runs as administrator (`admin.rs`), in folders others can write to.
//! - A delete for good never goes into another file system mounted inside an item (nor deletes
//!   a mount point's contents as an item): a bind-mounted `/home` in an old chroot, or a disk
//!   mounted in a folder, isn't the folder's to delete, unlike `rm -r`. It is reported, and the
//!   rest goes. A copy run as root stays on its items' file systems too ([`Rules`]).

use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arke_core::failure::FailReason;

use crate::error::PlatformError;
use crate::types::{
    FileOp, Found, ItemFailure, Landing, OpOutcome, OpProgress, Placed, PutBack, Seen, SettledOp,
    Undo,
};

/// Bytes handed to `copy_file_range` at a time: between two calls a cancel is seen and progress
/// moves.
const RANGE_STEP: usize = 8 * 1024 * 1024;
/// Bytes read and written at a time where the kernel can't copy: large, so a spinning disk reads
/// and writes in long runs.
const BUFFER_SIZE: usize = 4 * 1024 * 1024;
/// Counting what a copy will write gives up past this many items, or this long, as on Windows:
/// progress then counts what is done.
const COUNT_MAX_ITEMS: usize = 300_000;
const COUNT_MAX_TIME: Duration = Duration::from_secs(5);

/// Where items deleted to the trash go, and come back from.
pub trait Bin {
    /// Puts `path` in the trash; returns where it is there. An error of kind
    /// [`io::ErrorKind::Unsupported`]: its file system has no usable trash.
    fn put(&self, path: &Path) -> io::Result<PathBuf>;
    /// Puts the item at `in_trash` back where it was deleted from; returns where that is.
    fn take_back(&self, in_trash: &Path) -> io::Result<PathBuf>;
}

/// The trash the desktop's file managers share (`trash.rs`).
pub struct Trash;

impl Bin for Trash {
    fn put(&self, path: &Path) -> io::Result<PathBuf> {
        super::trash::trash(path).map(|trashed| trashed.in_trash)
    }

    fn take_back(&self, in_trash: &Path) -> io::Result<PathBuf> {
        super::trash::restore(in_trash)
    }
}

/// How an operation treats what it makes: the user's own ([`Rules::USER`]), or run as root for
/// another user ([`Rules::ROOT`], `admin.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// The permission bits a copied file may keep. `fchmod` ignores the umask, so this is the
    /// only limit on what a copy keeps.
    pub file_mode: u32,
    /// The same for a copied folder (the sticky bit is the only special one kept).
    pub folder_mode: u32,
    /// Whether a copy goes on into a folder that is another file system mounted inside the one
    /// copied (`cp -r` does). A delete never does ([`Run::remove_in`]).
    pub cross_mounts: bool,
}

impl Rules {
    /// The user's own operations: a copy keeps its source's permissions (never set-id), as
    /// `cp -p` and the desktop's file managers do, and copies what is mounted inside it.
    pub const USER: Self = Self {
        file_mode: 0o777,
        folder_mode: 0o1777,
        cross_mounts: true,
    };
    /// Run as root: a copy belongs to root, so nobody else may write to it, whatever its source
    /// allowed (a world-writable file from a USB stick or `/tmp`, copied into `/etc`, would
    /// otherwise let anyone change a file root trusts). The umask the helper runs with (022).
    /// It stays on the file systems of its items: a folder with a disk or a share mounted in it
    /// (an old chroot with `/home` bound into it) is copied without what is mounted there.
    pub const ROOT: Self = Self {
        file_mode: 0o755,
        folder_mode: 0o1755,
        cross_mounts: false,
    };
}

/// The app's words for failures the system has no text for.
pub struct Words {
    /// A folder copied or moved into itself, or into a folder inside it.
    pub into_itself: String,
}

/// Runs an operation that has no name conflicts to settle: delete, rename, new folder or file.
/// A copy or move goes under its items' own names, and one whose name is taken is refused
/// ([`SettledOp::unchecked`]). Returns how it ended and how to undo what was done.
pub fn run(
    op: &FileOp,
    progress: &Arc<OpProgress>,
    bin: &dyn Bin,
    words: &Words,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    run_with(op, progress, bin, words, Rules::USER)
}

/// [`run`] with `rules` for what it makes.
pub fn run_with(
    op: &FileOp,
    progress: &Arc<OpProgress>,
    bin: &dyn Bin,
    words: &Words,
    rules: Rules,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) {
        return run_settled_with(&SettledOp::unchecked(op.clone()), progress, words, rules);
    }
    let mut run = Run::new(progress, words, rules);
    let mut back = Vec::new();
    let mut made = Vec::new();
    let mut cancelled = false;
    match op {
        FileOp::Delete { paths, recycle } => {
            progress.set_work_total(paths.len() as u64, false);
            for path in paths {
                if run.cancelled() {
                    cancelled = true;
                    break;
                }
                if *recycle {
                    back.extend(run.recycle(path, bin));
                } else if run.purge(path).is_err() {
                    cancelled = true;
                    break;
                }
                run.item_done();
            }
        }
        FileOp::Rename { path, new_name } => back.extend(run.rename(path, new_name)),
        FileOp::RenameMany { items } => {
            for (path, new_name) in items {
                back.extend(run.rename(path, new_name));
            }
        }
        FileOp::NewFolder { parent, name } => made.extend(run.make(parent, name, true)),
        FileOp::NewFile { parent, name } => made.extend(run.make(parent, name, false)),
        // Handled above.
        FileOp::Copy { .. } | FileOp::Move { .. } => {}
    }
    let undo = if !back.is_empty() {
        Some(Undo::PutBack(back))
    } else if !made.is_empty() {
        Some(Undo::Remove(made))
    } else {
        None
    };
    (run.finish(cancelled), undo)
}

/// Runs a copy or move whose name conflicts were settled with the user: every item lands where
/// `op` says, and a target taken by anything but a file the user chose to replace, still as they
/// saw it, is refused and reported. Returns how it ended and how to undo what was done: the
/// copies to remove, or the moved items to put back.
pub fn run_settled(
    op: &SettledOp,
    progress: &Arc<OpProgress>,
    words: &Words,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    run_settled_with(op, progress, words, Rules::USER)
}

/// [`run_settled`] with `rules` for what it makes.
pub fn run_settled_with(
    op: &SettledOp,
    progress: &Arc<OpProgress>,
    words: &Words,
    rules: Rules,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    let is_move = op.is_move();
    let mut run = Run::new(progress, words, rules);
    run.in_bytes = start(&op.items, is_move, progress);
    let mut made = Vec::new();
    let mut back = Vec::new();
    let mut cancelled = false;
    for item in &op.items {
        if run.cancelled() {
            cancelled = true;
            break;
        }
        match run.place(op, item, is_move) {
            Ok(Some(target)) if is_move => back.extend(put_back(&item.source, &target)),
            Ok(Some(target)) => made.push(target),
            Ok(None) => {}
            Err(Cancelled) => {
                cancelled = true;
                break;
            }
        }
    }
    if is_move {
        remove_emptied(&op.emptied);
    }
    let undo = if is_move {
        (!back.is_empty()).then_some(Undo::PutBack(back))
    } else {
        (!made.is_empty()).then_some(Undo::Remove(made))
    };
    (run.finish(cancelled), undo)
}

/// Undoes an operation: moves items back where they were (out of the trash for a delete), or
/// takes away the items it made. A name taken now where an item goes back is refused and
/// reported, never written over. Every item to put back must still be where the operation left
/// it, or nothing is done ([`PlatformError::Missing`]), as with the copy engine on Windows.
pub fn undo(
    undo: &Undo,
    progress: &Arc<OpProgress>,
    bin: &dyn Bin,
    words: &Words,
) -> Result<OpOutcome, PlatformError> {
    let mut run = Run::new(progress, words, Rules::USER);
    progress.set_work_total(undo.len() as u64, false);
    match undo {
        Undo::PutBack(items) => {
            if let Some(gone) = items
                .iter()
                .find(|item| fs::symlink_metadata(&item.now).is_err())
            {
                return Err(PlatformError::Missing {
                    name: gone.name.clone(),
                });
            }
            for item in items {
                if run.cancelled() || run.put_back(item, bin).is_err() {
                    return run.finish(true);
                }
                run.item_done();
            }
        }
        Undo::Remove(paths) => {
            for path in paths {
                if run.cancelled() {
                    return run.finish(true);
                }
                run.remove_made(path, bin);
                run.item_done();
            }
        }
    }
    run.finish(false)
}

/// The user cancelled.
#[derive(Debug)]
struct Cancelled;

/// Why an item stopped.
#[derive(Debug)]
enum Fault {
    /// The user cancelled.
    Cancelled,
    /// The system refused.
    Io(io::Error),
}

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// One operation under way: where its progress goes, and what failed so far.
struct Run<'a> {
    progress: &'a OpProgress,
    words: &'a Words,
    rules: Rules,
    /// Progress counts bytes (a copy, or a move to another file system), not items.
    in_bytes: bool,
    /// The block reads and writes go through, made the first time one is needed.
    buffer: Vec<u8>,
    /// While a move to another file system copies: each item copied whole (and each folder
    /// copied), to delete once the copy is over.
    copied: Option<HashSet<Ident>>,
    failed: Vec<ItemFailure>,
    /// The item a permanent delete was in the middle of when it was cancelled.
    partial: Option<String>,
}

impl<'a> Run<'a> {
    fn new(progress: &'a OpProgress, words: &'a Words, rules: Rules) -> Self {
        Self {
            progress,
            words,
            rules,
            in_bytes: false,
            buffer: Vec::new(),
            copied: None,
            failed: Vec::new(),
            partial: None,
        }
    }

    fn cancelled(&self) -> bool {
        self.progress.cancel.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<(), Fault> {
        if self.cancelled() {
            Err(Fault::Cancelled)
        } else {
            Ok(())
        }
    }

    /// One item of the operation done, where progress counts items.
    fn item_done(&self) {
        if !self.in_bytes {
            self.progress.done.fetch_add(1, Ordering::Relaxed);
            self.progress.add_work_done(1);
        }
    }

    /// One file or folder done, where progress counts bytes (every one copied counts).
    fn file_done(&self) {
        if self.in_bytes {
            self.progress.done.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// `n` more bytes written.
    fn wrote(&self, n: u64) {
        if self.in_bytes {
            self.progress.add_work_done(n);
        }
    }

    /// Records that `source`, going to `target`, failed with `error`: at `target` when its name
    /// was taken there, else at `source`. Not when `source` is gone meanwhile: nothing is left to
    /// do, as with the copy engine.
    fn record(&mut self, source: &Path, target: &Path, error: &io::Error) {
        let reason = reason(error);
        if reason == FailReason::Gone && fs::symlink_metadata(source).is_err() {
            return;
        }
        let at = if reason == FailReason::NameTaken {
            target
        } else {
            source
        };
        self.failed.push(failure(at.to_path_buf(), error));
    }

    /// Refuses to write `target`: something has its name.
    fn refuse(&mut self, target: PathBuf) {
        self.failed.push(ItemFailure::new(
            target,
            FailReason::NameTaken,
            String::new(),
        ));
    }

    /// How the operation ended.
    fn finish(self, cancelled: bool) -> Result<OpOutcome, PlatformError> {
        let Self {
            failed, partial, ..
        } = self;
        match (cancelled, failed.is_empty() && partial.is_none()) {
            (true, true) => Ok(OpOutcome::Cancelled),
            (true, false) => Err(PlatformError::Stopped { partial, failed }),
            (false, _) if failed.is_empty() => Ok(OpOutcome::Done),
            (false, _) => Err(PlatformError::Items { failed }),
        }
    }

    /// Copies or moves one item of a settled operation to where it lands; what fails is
    /// recorded. Returns where it landed, for the undo (`None` when it didn't).
    fn place(
        &mut self,
        op: &SettledOp,
        item: &Placed,
        is_move: bool,
    ) -> Result<Option<PathBuf>, Cancelled> {
        let source = &item.source;
        let meta = match fs::symlink_metadata(source) {
            Ok(meta) => meta,
            Err(error) => {
                self.record(source, source, &error);
                return Ok(None);
            }
        };
        let Some(own) = source.file_name() else {
            // The root: nothing to copy it under.
            self.record(source, source, &io::Error::from_raw_os_error(libc::EINVAL));
            return Ok(None);
        };
        let name = match &item.landing {
            Landing::Renamed(name) => OsString::from(name),
            Landing::Duplicate => free_name(&item.folder, own, meta.is_dir()),
            Landing::Free | Landing::Replaces => own.to_os_string(),
        };
        let target = item.folder.join(name);
        if is_move && target == *source {
            self.item_done();
            return Ok(None);
        }
        if meta.is_dir() && inside(&item.folder, source) {
            self.failed.push(ItemFailure::new(
                source.clone(),
                FailReason::Other,
                self.words.into_itself.clone(),
            ));
            return Ok(None);
        }
        let replacing = item.landing == Landing::Replaces;
        let replaced: &[Seen] = if replacing { &op.replaced } else { &[] };
        let found = found_at(&target);
        if !SettledOp::may_write(replaced, Some(source), &target, found.as_ref()) {
            self.refuse(target);
            return Ok(None);
        }
        let replace = replacing && found.is_some();
        let done = if is_move {
            self.move_item(source, &meta, &target, replace)
        } else {
            self.copy_top(Src::top(source), &meta, &target, replace)
        };
        match done {
            Ok(whole) => {
                self.item_done();
                // A move that left some of it behind can't be put back whole: no undo for it.
                Ok((whole || !is_move).then_some(target))
            }
            Err(Fault::Cancelled) => Err(Cancelled),
            Err(Fault::Io(error)) => {
                self.record(source, &target, &error);
                Ok(None)
            }
        }
    }

    /// Moves `source` (`meta`, not followed) to `target`, which nothing may have unless
    /// `replace`: renamed on one file system, else copied and the source deleted. Returns whether
    /// all of it moved.
    fn move_item(
        &mut self,
        source: &Path,
        meta: &Metadata,
        target: &Path,
        replace: bool,
    ) -> Result<bool, Fault> {
        match rename_into(source, target, replace) {
            Ok(()) => {
                self.file_done();
                Ok(true)
            }
            Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
                self.move_across(source, meta, target, replace)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Moves to another file system: copies everything, then deletes in the source what was
    /// copied whole (what failed stays, with the folders it is in). Cancelled: the copy is
    /// removed again and the source stays as it was. Returns whether all of it moved.
    fn move_across(
        &mut self,
        source: &Path,
        meta: &Metadata,
        target: &Path,
        replace: bool,
    ) -> Result<bool, Fault> {
        self.copied = Some(HashSet::new());
        let result = self.copy_top(Src::top(source), meta, target, replace);
        let copied = self.copied.take().unwrap_or_default();
        let whole = result?;
        self.remove_copied(source, meta, &copied);
        Ok(whole && fs::symlink_metadata(source).is_err())
    }

    /// Deletes in the source of a move to another file system what was copied whole (`copied`):
    /// anything put there meanwhile, or changed since it was copied, stays, with the folders it
    /// is in. Errors deleting a file are recorded; a folder that keeps something stays quietly.
    fn remove_copied(&mut self, source: &Path, meta: &Metadata, copied: &HashSet<Ident>) {
        if !meta.is_dir() {
            let same = fs::symlink_metadata(source).is_ok_and(|now| ident(&now) == ident(meta));
            if same
                && copied.contains(&ident(meta))
                && let Err(error) = fs::remove_file(source)
            {
                self.record(source, source, &error);
            }
            return;
        }
        let Ok(dir) = open_dir(Src::top(source), meta) else {
            return;
        };
        // Not cancelled: with `only`, it runs to the end.
        let _ = self.remove_in(&dir, source, Some(copied));
        drop(dir);
        if copied.contains(&ident(meta)) {
            let _ = fs::remove_dir(source);
        }
    }

    /// Copies `src` to `target` as one item of the operation: when cancelled, what was made of
    /// it is removed again.
    fn copy_top(
        &mut self,
        src: Src<'_>,
        meta: &Metadata,
        target: &Path,
        replace: bool,
    ) -> Result<bool, Fault> {
        let result = self.copy_any(src, meta, target, replace);
        // A folder is only cancelled once it was made here (`copy_folder`), so it is ours.
        if matches!(result, Err(Fault::Cancelled)) && meta.is_dir() {
            let _ = fs::remove_dir_all(target);
        }
        result
    }

    /// Copies `src` (`meta`, not followed) to `target`, which nothing may have unless `replace`:
    /// a link as a link, a folder with everything in it. What fails inside a folder is recorded
    /// and the rest goes on: returns whether all of it was copied.
    fn copy_any(
        &mut self,
        src: Src<'_>,
        meta: &Metadata,
        target: &Path,
        replace: bool,
    ) -> Result<bool, Fault> {
        let kind = meta.file_type();
        if kind.is_dir() {
            return self.copy_folder(src, meta, target);
        }
        if kind.is_symlink() {
            copy_link(src, target, replace)?;
        } else if kind.is_file() {
            self.copy_file(src, meta, target, replace)?;
            self.progress.bytes.fetch_add(meta.len(), Ordering::Relaxed);
        } else {
            // A pipe, socket or device: nothing a copy can carry.
            return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP).into());
        }
        self.file_done();
        if let Some(copied) = &mut self.copied {
            copied.insert(ident(meta));
        }
        Ok(true)
    }

    /// Makes the folder `target` and copies what is in `src` into it, read through the folder
    /// open, then gives it the source's permissions and times.
    fn copy_folder(&mut self, src: Src<'_>, meta: &Metadata, target: &Path) -> Result<bool, Fault> {
        let source = src.path;
        let opened = open_dir(src, meta);
        // Another file system mounted inside the item: left out where the rules say so, before
        // anything is made for it.
        if !self.rules.cross_mounts
            && let (Some((parent, _)), Ok(dir)) = (src.at, &opened)
            && another_file_system(parent, dir)
        {
            return Err(io::Error::from_raw_os_error(libc::EXDEV).into());
        }
        // Private until its contents are in: its own permissions may not let them be written.
        fs::DirBuilder::new().mode(0o700).create(target)?;
        let mut whole = true;
        match opened.and_then(|dir| names_in(&dir).map(|names| (dir, names))) {
            Err(error) => {
                self.record(source, target, &error);
                whole = false;
            }
            Ok((dir, names)) => {
                for name in names {
                    self.check()?;
                    let from = source.join(&name);
                    let to = target.join(&name);
                    let child = Src {
                        path: &from,
                        at: Some((&dir, &name)),
                    };
                    let copied = match child.metadata() {
                        Ok(child_meta) => self.copy_any(child, &child_meta, &to, false),
                        Err(error) => Err(error.into()),
                    };
                    match copied {
                        Ok(all) => whole &= all,
                        Err(Fault::Cancelled) => return Err(Fault::Cancelled),
                        Err(Fault::Io(error)) => {
                            self.record(&from, &to, &error);
                            whole = false;
                        }
                    }
                }
            }
        }
        match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(target)
        {
            Ok(folder) => keep_attributes(&folder, meta, self.rules.folder_mode),
            Err(error) => log::debug!("{} can't be opened: {error}", target.display()),
        }
        self.file_done();
        if let Some(copied) = &mut self.copied {
            copied.insert(ident(meta));
        }
        Ok(whole)
    }

    /// Copies the file `src` to `target` through a temporary file in `target`'s folder, named
    /// `target` once complete; it is removed again when the copy fails or is cancelled. Only a
    /// file is read: what has its name now may be a link or a pipe, which is refused.
    fn copy_file(
        &mut self,
        src: Src<'_>,
        meta: &Metadata,
        target: &Path,
        replace: bool,
    ) -> Result<(), Fault> {
        // Not blocking: a pipe put in its place is refused below, not waited on.
        let from = src.open(libc::O_RDONLY | libc::O_NONBLOCK)?;
        if !from.metadata()?.is_file() {
            return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP).into());
        }
        let folder = target.parent().unwrap_or_else(|| Path::new("/"));
        let (temp, mut to) = temp_file(folder)?;
        let written = self.copy_contents(&from, &mut to, meta.len());
        if written.is_ok() {
            keep_attributes(&to, meta, self.rules.file_mode);
        }
        drop(to);
        let landed =
            written.and_then(|()| rename_into(&temp, target, replace).map_err(Fault::from));
        if landed.is_err() {
            let _ = fs::remove_file(&temp);
        }
        landed
    }

    /// Copies what is in `from` into `to`; `len` is `from`'s size as read before.
    fn copy_contents(&mut self, from: &File, to: &mut File, len: u64) -> Result<(), Fault> {
        self.check()?;
        if len > 0 && reflink(from, to) {
            self.wrote(len);
            return Ok(());
        }
        // The kernel copies (or the server of a network share does); what it can't, or doesn't
        // say it has (an empty-looking file such as `/proc`'s), is read and written below.
        let mut left = len;
        while left > 0 {
            self.check()?;
            let step = usize::try_from(left).unwrap_or(usize::MAX).min(RANGE_STEP);
            match copy_range(from, to, step) {
                Ok(0) => break,
                Ok(n) => {
                    left = left.saturating_sub(n as u64);
                    self.wrote(n as u64);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if can_read_instead(&error) => break,
                Err(error) => return Err(error.into()),
            }
        }
        self.copy_by_reading(from, to)
    }

    /// Reads `from` from where it is to its end into `to`, a large block at a time.
    fn copy_by_reading(&mut self, from: &File, to: &mut File) -> Result<(), Fault> {
        advise_sequential(from);
        if self.buffer.is_empty() {
            self.buffer = vec![0; BUFFER_SIZE];
        }
        let mut reader = from;
        loop {
            self.check()?;
            let n = match reader.read(&mut self.buffer) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            to.write_all(&self.buffer[..n])?;
            self.wrote(n as u64);
        }
    }

    /// Moves `path` to the trash; returns how to put it back. Where its file system has no
    /// usable trash it stays, reported as such, for the app to ask about deleting it for good.
    fn recycle(&mut self, path: &Path, bin: &dyn Bin) -> Option<PutBack> {
        match bin.put(path) {
            Ok(in_trash) => put_back(path, &in_trash),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                self.failed.push(ItemFailure::new(
                    path.to_path_buf(),
                    FailReason::NoRecycleBin,
                    String::new(),
                ));
                None
            }
            Err(error) => {
                self.record(path, path, &error);
                None
            }
        }
    }

    /// Deletes `path` for good, a folder with everything in it (read and deleted through the
    /// folder, open, [`Run::remove_in`]). What can't be deleted is recorded and the rest goes on.
    fn purge(&mut self, path: &Path) -> Result<(), Cancelled> {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) => {
                self.record(path, path, &error);
                return Ok(());
            }
        };
        if !meta.is_dir() {
            if let Err(error) = fs::remove_file(path) {
                self.record(path, path, &error);
            }
            return Ok(());
        }
        let dir = match open_dir(Src::top(path), &meta) {
            // A disk or share mounted there: what is on it isn't the folder's to delete.
            Ok(dir) if mount_root(&dir) => {
                self.record(path, path, &io::Error::from_raw_os_error(libc::EXDEV));
                return Ok(());
            }
            Ok(dir) => dir,
            Err(error) => {
                self.record(path, path, &error);
                return Ok(());
            }
        };
        let purged = self.remove_in(&dir, path, None);
        drop(dir);
        if purged.is_err() {
            self.partial = Some(path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ));
            return purged;
        }
        if let Err(error) = fs::remove_dir(path) {
            // What is still in it failed on its own and was recorded.
            if error.raw_os_error() != Some(libc::ENOTEMPTY) {
                self.record(path, path, &error);
            }
        }
        Ok(())
    }

    /// Deletes what is in the folder open as `dir` (at `folder`), deepest first: everything, or
    /// with `only` just the items it holds (what a move copied whole). Each item is found, looked
    /// at and deleted through the folder it is in, and a folder is opened as the one looked at:
    /// nothing is reached through a link, even one put in an item's place meanwhile. Errors are
    /// recorded, and the rest goes on; with `only`, a folder that keeps anything stays quietly.
    /// Stops when cancelled, but not with `only`.
    fn remove_in(
        &mut self,
        dir: &File,
        folder: &Path,
        only: Option<&HashSet<Ident>>,
    ) -> Result<(), Cancelled> {
        let names = match names_in(dir) {
            Ok(names) => names,
            Err(error) => {
                self.record(folder, folder, &error);
                return Ok(());
            }
        };
        for name in names {
            if only.is_none() && self.cancelled() {
                return Err(Cancelled);
            }
            let path = folder.join(&name);
            let item = Src {
                path: &path,
                at: Some((dir, &name)),
            };
            let meta = match item.metadata() {
                Ok(meta) => meta,
                Err(error) => {
                    self.record(&path, &path, &error);
                    continue;
                }
            };
            let wanted = only.is_none_or(|copied| copied.contains(&ident(&meta)));
            if !meta.is_dir() {
                if wanted && let Err(error) = unlink_at(dir, &name, 0) {
                    self.record(&path, &path, &error);
                }
                continue;
            }
            match open_dir(item, &meta) {
                // Another file system mounted in the folder (a bind-mounted `/home` in an old
                // chroot): a delete leaves it whole and says so; a move's cleanup takes from it
                // only where its copy went into it.
                Ok(sub)
                    if (only.is_none() || !self.rules.cross_mounts)
                        && another_file_system(dir, &sub) =>
                {
                    if only.is_none() {
                        self.record(&path, &path, &io::Error::from_raw_os_error(libc::EXDEV));
                    }
                    continue;
                }
                Ok(sub) => self.remove_in(&sub, &path, only)?,
                Err(error) => {
                    self.record(&path, &path, &error);
                    continue;
                }
            }
            if wanted
                && let Err(error) = unlink_at(dir, &name, libc::AT_REMOVEDIR)
                && only.is_none()
                // What is still in it failed on its own and was recorded.
                && error.raw_os_error() != Some(libc::ENOTEMPTY)
            {
                self.record(&path, &path, &error);
            }
        }
        Ok(())
    }

    /// Renames `path` to `new_name` in its folder; a name taken there is refused. Returns how to
    /// put it back.
    fn rename(&mut self, path: &Path, new_name: &str) -> Option<PutBack> {
        let Some(parent) = path.parent().filter(|_| valid_name(new_name)) else {
            self.record(path, path, &io::Error::from_raw_os_error(libc::EINVAL));
            return None;
        };
        let target = parent.join(new_name);
        if target == path {
            return None;
        }
        match rename_into(path, &target, false) {
            Ok(()) => put_back(path, &target),
            Err(error) => {
                self.record(path, &target, &error);
                None
            }
        }
    }

    /// Makes the empty folder (or file) `name` in `parent`; a name taken there is refused.
    /// Returns its path.
    fn make(&mut self, parent: &Path, name: &str, folder: bool) -> Option<PathBuf> {
        let path = parent.join(name);
        let made = if !valid_name(name) {
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        } else if folder {
            fs::create_dir(&path)
        } else {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map(drop)
        };
        match made {
            Ok(()) => Some(path),
            Err(error) => {
                // Not `record`: a folder that is gone is a failure here, not work done.
                self.failed.push(failure(path, &error));
                None
            }
        }
    }

    /// Puts one item back where it was: out of the trash, or moved back. A name taken there now
    /// is refused; the folder it goes back to is made again when a move removed it.
    fn put_back(&mut self, item: &PutBack, bin: &dyn Bin) -> Result<(), Cancelled> {
        let now = Path::new(&item.now);
        let target = item.parent.join(&item.name);
        if target == now {
            return Ok(());
        }
        if fs::symlink_metadata(&target).is_ok() {
            self.refuse(target);
            return Ok(());
        }
        // A move that merged a folder into one of the same name removed the folder its items
        // were in: it comes back for them.
        if let Err(error) = fs::create_dir_all(&item.parent) {
            self.failed.push(failure(item.parent.clone(), &error));
            return Ok(());
        }
        let info = trash_info(now);
        // Back to where it was deleted from: the trash puts it back itself.
        if info.as_deref().and_then(original_of).as_deref() == Some(target.as_path()) {
            if let Err(error) = bin.take_back(now) {
                self.record(now, &target, &error);
            }
            return Ok(());
        }
        let meta = match fs::symlink_metadata(now) {
            Ok(meta) => meta,
            Err(error) => {
                self.record(now, &target, &error);
                return Ok(());
            }
        };
        match self.move_item(now, &meta, &target, false) {
            Ok(_) => {
                // Out of the trash somewhere else (dragged or pasted out of it): its record
                // there goes too, as the trash's own restore takes it.
                if let Some(info) = info {
                    let _ = fs::remove_file(info);
                }
                Ok(())
            }
            Err(Fault::Cancelled) => Err(Cancelled),
            Err(Fault::Io(error)) => {
                self.record(now, &target, &error);
                Ok(())
            }
        }
    }

    /// Takes away an item the operation made: an empty folder or file for good (nothing is
    /// lost), anything else to the trash, so it can still be got back. Where there is no usable
    /// trash it stays, reported.
    fn remove_made(&mut self, path: &Path, bin: &dyn Bin) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            // Gone already: nothing to undo.
            return;
        };
        let removed = if meta.is_dir() && fs::read_dir(path).is_ok_and(|mut e| e.next().is_none()) {
            fs::remove_dir(path)
        } else if meta.is_file() && meta.len() == 0 {
            fs::remove_file(path)
        } else {
            bin.put(path).map(|_in_trash| ())
        };
        match removed {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                self.failed.push(ItemFailure::new(
                    path.to_path_buf(),
                    FailReason::NoRecycleBin,
                    String::new(),
                ));
            }
            Err(error) => self.record(path, path, &error),
        }
    }
}

/// Sets `progress` up for a copy or move of `items`: in bytes when anything is copied (counted
/// on a thread of its own, so the work starts at once), else in items. Returns whether it counts
/// bytes.
fn start(items: &[Placed], is_move: bool, progress: &Arc<OpProgress>) -> bool {
    let copied: Vec<PathBuf> = items
        .iter()
        .filter(|item| !is_move || !same_file_system(&item.source, &item.folder))
        .map(|item| item.source.clone())
        .collect();
    if copied.is_empty() {
        progress.set_work_total(items.len() as u64, false);
        return false;
    }
    progress.set_work_total(0, true);
    let progress = Arc::clone(progress);
    crate::spawn_thread("op-size", move || {
        if let Some(total) = tree_size(&copied) {
            progress.bytes_total.store(total, Ordering::Relaxed);
            progress.set_work_total(total, true);
        }
    });
    true
}

/// Whether `a` is on the file system of the folder `b`; true when either can't be read (the
/// move then finds out).
fn same_file_system(a: &Path, b: &Path) -> bool {
    match (fs::symlink_metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => true,
    }
}

/// Bytes in the files of `paths` and everything in them (links not followed). `None` past
/// [`COUNT_MAX_ITEMS`] items or [`COUNT_MAX_TIME`].
fn tree_size(paths: &[PathBuf]) -> Option<u64> {
    let started = Instant::now();
    let mut stack = paths.to_vec();
    let mut total = 0u64;
    let mut seen = 0usize;
    while let Some(path) = stack.pop() {
        seen += 1;
        if seen > COUNT_MAX_ITEMS || started.elapsed() > COUNT_MAX_TIME {
            return None;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(&path) {
                stack.extend(entries.filter_map(Result::ok).map(|e| e.path()));
            }
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    Some(total)
}

/// Removes the folders a move emptied into folders of the same names, deepest first; one that
/// still holds anything stays.
fn remove_emptied(folders: &[PathBuf]) {
    let mut folders: Vec<&PathBuf> = folders.iter().collect();
    folders.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
    for folder in folders {
        let _ = fs::remove_dir(folder);
    }
}

/// How to put back the item that was at `from` and is now at `now`. `None` when either isn't
/// valid UTF-8, which an undo record can't hold: putting it back under another name would be
/// worse than not offering it.
fn put_back(from: &Path, now: &Path) -> Option<PutBack> {
    Some(PutBack {
        now: now.to_str()?.to_owned(),
        parent: from.parent()?.to_path_buf(),
        name: from.file_name()?.to_str()?.to_owned(),
    })
}

/// What is at `target` now.
fn found_at(target: &Path) -> Option<Found> {
    match fs::symlink_metadata(target) {
        Ok(m) => Some(Found {
            is_dir: m.is_dir(),
            size: m.len(),
            modified: m.modified().ok(),
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(Found::UNKNOWN),
    }
}

/// Whether `folder` is `source` or inside it, links resolved: a folder copied or moved there
/// would go into itself.
fn inside(folder: &Path, source: &Path) -> bool {
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    real(folder).starts_with(real(source))
}

/// Whether `name` can name an item in a folder: not empty, not `.` or `..`, no `/` or NUL.
fn valid_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\0'])
}

/// A name for a copy of `name` that nothing in `folder` has, as Arke names a copy kept beside
/// another: `a (2).txt`, `folder (2)`, `.bashrc (2)`. Compared as written: Linux names are
/// case-sensitive.
fn free_name(folder: &Path, name: &OsStr, is_dir: bool) -> OsString {
    let taken = |candidate: &OsStr| fs::symlink_metadata(folder.join(candidate)).is_ok();
    if !taken(name) {
        return name.to_os_string();
    }
    let bytes = name.as_bytes();
    // The number goes before a file's extension; a name whose only dot is its first has none.
    let (stem, ext) = match bytes.iter().rposition(|&b| b == b'.') {
        Some(dot) if !is_dir && dot > 0 => bytes.split_at(dot),
        _ => (bytes, &bytes[bytes.len()..]),
    };
    // The cap is only a safety net.
    for n in 2..100_000u32 {
        let mut candidate = stem.to_vec();
        candidate.extend_from_slice(format!(" ({n})").as_bytes());
        candidate.extend_from_slice(ext);
        let candidate = OsString::from_vec(candidate);
        if !taken(&candidate) {
            return candidate;
        }
    }
    name.to_os_string()
}

/// The path of `path` for the C library.
fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// An item to read: one handed to the operation, by its path; or one inside a folder being
/// copied or deleted, through that folder, open, and its name there. Never through a link: a
/// link is the item itself.
#[derive(Clone, Copy)]
struct Src<'a> {
    /// Its path, for what is reported.
    path: &'a Path,
    /// The folder it was listed in, open, and its name there.
    at: Option<(&'a File, &'a OsStr)>,
}

impl<'a> Src<'a> {
    /// An item handed to the operation.
    const fn top(path: &'a Path) -> Self {
        Self { path, at: None }
    }

    /// Opens the item itself with `flags` (`O_RDONLY`, `O_PATH`, ...), never what a link points
    /// to.
    fn open(self, flags: i32) -> io::Result<File> {
        match self.at {
            Some((dir, name)) => open_at(dir, name, flags),
            None => fs::OpenOptions::new()
                .read(true)
                .custom_flags(flags | libc::O_NOFOLLOW)
                .open(self.path),
        }
    }

    /// What the item is (a link as a link).
    fn metadata(self) -> io::Result<Metadata> {
        match self.at {
            Some(_) => self.open(libc::O_PATH)?.metadata(),
            None => fs::symlink_metadata(self.path),
        }
    }

    /// Where the item, a link, points, as written.
    fn read_link(self) -> io::Result<PathBuf> {
        match self.at {
            Some((dir, name)) => read_link_at(dir, name),
            None => fs::read_link(self.path),
        }
    }
}

/// Which item a [`Metadata`] is of, to know it again: its file system and inode, and for anything
/// but a folder its size and when it was last written, so another item that got the same inode
/// meanwhile isn't taken for it.
type Ident = (u64, u64, u64, i64, i64);

fn ident(meta: &Metadata) -> Ident {
    if meta.is_dir() {
        (meta.dev(), meta.ino(), 0, 0, 0)
    } else {
        (
            meta.dev(),
            meta.ino(),
            meta.size(),
            meta.mtime(),
            meta.mtime_nsec(),
        )
    }
}

/// Opens `src`, a folder, to read what is in it: refused (`EAGAIN`) when its name is no longer
/// the folder `meta` is of (a link or another folder put in its place).
fn open_dir(src: Src<'_>, meta: &Metadata) -> io::Result<File> {
    let dir = src.open(libc::O_RDONLY | libc::O_DIRECTORY)?;
    let now = dir.metadata()?;
    if now.dev() == meta.dev() && now.ino() == meta.ino() {
        Ok(dir)
    } else {
        Err(io::Error::from_raw_os_error(libc::EAGAIN))
    }
}

/// Whether the folder open as `dir`, found in the folder open as `parent`, is another file
/// system: on another device, or the root of a mount (a bind mount of the same disk is on the
/// same device).
fn another_file_system(parent: &File, dir: &File) -> bool {
    let devices = parent
        .metadata()
        .and_then(|p| dir.metadata().map(|d| (p, d)));
    devices.is_ok_and(|(p, d)| p.dev() != d.dev()) || mount_root(dir)
}

/// Whether the folder open as `dir` is where a file system is mounted (`statx`'s
/// `STATX_ATTR_MOUNT_ROOT`, Linux 5.8). False where the kernel can't tell.
fn mount_root(dir: &File) -> bool {
    // SAFETY: `statx` is plain data; all zeros is a valid value, overwritten by the call.
    let mut stat: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is open for the call, the empty path is NUL-terminated (with
    // `AT_EMPTY_PATH` it names `dir` itself), and `stat` is writable.
    let status = unsafe {
        libc::statx(
            dir.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
            0,
            &raw mut stat,
        )
    };
    let flag = libc::STATX_ATTR_MOUNT_ROOT as u64;
    status == 0 && stat.stx_attributes_mask & flag != 0 && stat.stx_attributes & flag != 0
}

/// A name in a folder for the C library.
fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// Opens `name` in the folder open as `dir` with `flags`, never following a link.
fn open_at(dir: &File, name: &OsStr, flags: i32) -> io::Result<File> {
    let name = c_name(name)?;
    // SAFETY: `dir` is open for the call and `name` is NUL-terminated; nothing is created, so
    // no mode is passed.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened and nothing else owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Removes `name` from the folder open as `dir`: a file or link, or with `AT_REMOVEDIR` an empty
/// folder. A link is removed, never what it points to.
fn unlink_at(dir: &File, name: &OsStr, flags: i32) -> io::Result<()> {
    let name = c_name(name)?;
    // SAFETY: `dir` is open for the call and `name` is NUL-terminated.
    let removed = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if removed == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Where the link `name` in the folder open as `dir` points, as written.
fn read_link_at(dir: &File, name: &OsStr) -> io::Result<PathBuf> {
    let name = c_name(name)?;
    let mut buffer = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: `dir` is open, `name` NUL-terminated and `buffer` writable for its whole length
    // through the call.
    let n = unsafe {
        libc::readlinkat(
            dir.as_raw_fd(),
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    let Ok(n) = usize::try_from(n) else {
        return Err(io::Error::last_os_error());
    };
    if n >= buffer.len() {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    buffer.truncate(n);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

/// The names in the folder open as `dir`, without `.` and `..`.
fn names_in(dir: &File) -> io::Result<Vec<OsString>> {
    // SAFETY: `dir` is open for the call; the copy is a new descriptor of our own.
    let fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is open and ours; once this succeeds the stream owns it.
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `fd` is still ours to close.
        unsafe { libc::close(fd) };
        return Err(error);
    }
    // SAFETY: the stream is open. The copy shares its place in the folder with `dir`, so it
    // starts over.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    let read = loop {
        // SAFETY: only gives the address of this thread's `errno`.
        let errno = unsafe { libc::__errno_location() };
        // SAFETY: that address is valid for this thread. Cleared, so the end of the folder (a
        // null entry, `errno` untouched) can be told from a failure.
        unsafe { *errno = 0 };
        // SAFETY: the stream is open; the entry stays valid until the next call on it.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            break match error.raw_os_error() {
                Some(0) => Ok(()),
                _ => Err(error),
            };
        }
        // SAFETY: `entry` is not null and valid until the next `readdir`.
        let d_name = unsafe { &(*entry).d_name };
        // SAFETY: `d_name` is NUL-terminated inside the entry.
        let name = unsafe { CStr::from_ptr(d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            names.push(OsString::from_vec(name.to_vec()));
        }
    };
    // SAFETY: the stream is open and not used after this; it closes its descriptor.
    unsafe { libc::closedir(stream) };
    read.map(|()| names)
}

/// Renames `from` to `to`, refused (`EEXIST`) when `to` is taken unless `replace`, which
/// swaps it in in one step. Where the file system can't refuse by itself, `to` is looked at
/// just before.
fn rename_into(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    if replace {
        return fs::rename(from, to);
    }
    let (from_c, to_c) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are NUL-terminated paths that live through the call; they are absolute, so
    // `AT_FDCWD` changes nothing.
    let renamed = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if renamed == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        // A file system without `RENAME_NOREPLACE` (some network and FUSE ones).
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
            if fs::symlink_metadata(to).is_ok() {
                return Err(io::Error::from_raw_os_error(libc::EEXIST));
            }
            fs::rename(from, to)
        }
        _ => Err(error),
    }
}

/// A path in `folder` nothing has, for a file being written; hidden, and marked as Arke's.
fn temp_name(folder: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    folder.join(format!(".arke-{}-{n}.part", std::process::id()))
}

/// A new file in `folder` under a temporary name, readable and writable only by the user while
/// it is written; with its path.
fn temp_file(folder: &Path) -> io::Result<(PathBuf, File)> {
    loop {
        let path = temp_name(folder);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Copies the link `src` (what it points to, as written) to `target`.
fn copy_link(src: Src<'_>, target: &Path, replace: bool) -> io::Result<()> {
    let points = src.read_link()?;
    if !replace {
        return std::os::unix::fs::symlink(&points, target);
    }
    let folder = target.parent().unwrap_or_else(|| Path::new("/"));
    let temp = loop {
        let temp = temp_name(folder);
        match std::os::unix::fs::symlink(&points, &temp) {
            Ok(()) => break temp,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    rename_into(&temp, target, true).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// Gives `file` the permissions (within `mask`, [`Rules`]) and times `meta` has. A file system
/// without them (FAT, exFAT, many shares) refuses: the copy stands without.
fn keep_attributes(file: &File, meta: &Metadata, mask: u32) {
    let mode = meta.permissions().mode() & mask;
    if let Err(error) = file.set_permissions(fs::Permissions::from_mode(mode)) {
        log::debug!("permissions not kept: {error}");
    }
    let mut times = FileTimes::new();
    if let Ok(accessed) = meta.accessed() {
        times = times.set_accessed(accessed);
    }
    if let Ok(modified) = meta.modified() {
        times = times.set_modified(modified);
    }
    if let Err(error) = file.set_times(times) {
        log::debug!("times not kept: {error}");
    }
}

/// Shares `from`'s blocks with `to` (Btrfs, XFS, bcachefs; a server's copy on some shares): no
/// data is copied. False where the file system can't, or they are on two.
fn reflink(from: &File, to: &File) -> bool {
    // SAFETY: both descriptors are open for the call; `FICLONE` takes the source's descriptor as
    // its argument and changes nothing when it fails.
    unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) == 0 }
}

/// One `copy_file_range` of up to `len` bytes, at both files' positions, which it moves on.
fn copy_range(from: &File, to: &File, len: usize) -> io::Result<usize> {
    // SAFETY: both descriptors are open for the call; null offsets use the files' own positions.
    let n = unsafe {
        libc::copy_file_range(
            from.as_raw_fd(),
            std::ptr::null_mut(),
            to.as_raw_fd(),
            std::ptr::null_mut(),
            len,
            0,
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// Whether `copy_file_range` failing with `error` only says it can't copy these two files (other
/// file systems, one without it, a sandbox that forbids it): reading and writing can.
fn can_read_instead(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EXDEV | libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM)
    )
}

/// Tells the kernel `file` is read from start to end, so it reads further ahead.
fn advise_sequential(file: &File) {
    // SAFETY: the descriptor is open for the call; the advice only tunes read-ahead.
    let _ = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_SEQUENTIAL) };
}

/// The record of the trash item at `path` (the trash's `info/<name>.trashinfo` beside its
/// `files/<name>`), when it is one.
fn trash_info(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    let files = path.parent()?;
    if files.file_name() != Some(OsStr::new("files")) {
        return None;
    }
    let mut info_name = name.to_os_string();
    info_name.push(".trashinfo");
    let info = files.parent()?.join("info").join(info_name);
    info.is_file().then_some(info)
}

/// Where the trash item recorded in `info` was deleted from: its `Path=`, percent-decoded, and
/// for a relative one under the top folder of the trash's file system (`$topdir/.Trash-$uid`, or
/// `$topdir/.Trash/$uid`).
fn original_of(info: &Path) -> Option<PathBuf> {
    let text = fs::read(info).ok()?;
    let value = text
        .split(|&b| b == b'\n')
        .find_map(|line| line.strip_prefix(b"Path="))?;
    let original = PathBuf::from(OsString::from_vec(percent_decode(value)));
    if original.is_absolute() {
        return Some(original);
    }
    let trash = info.parent()?.parent()?;
    let top = if trash.file_name()?.as_bytes().starts_with(b".Trash-") {
        trash.parent()?
    } else {
        trash.parent()?.parent()?
    };
    Some(top.join(original))
}

/// `%XX` escapes turned back into their bytes.
fn percent_decode(text: &[u8]) -> Vec<u8> {
    let hex = |b: u8| char::from(b).to_digit(16);
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                text.get(i + 1).and_then(|&b| hex(b)),
                text.get(i + 2).and_then(|&b| hex(b)),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(text[i]);
            i += 1;
        }
    }
    out
}

/// A failure of `path` with `error`, with the system's text without its "(os error N)". A
/// program file that can't be written because it runs names the programs running it, so the
/// report can say which to close.
pub(super) fn failure(path: PathBuf, error: &io::Error) -> ItemFailure {
    let text = error.to_string();
    let detail = text
        .rfind(" (os error")
        .map_or(text.as_str(), |at| text[..at].trim_end())
        .to_owned();
    let mut failure = ItemFailure::new(path, reason(error), detail);
    if error.raw_os_error() == Some(libc::ETXTBSY) {
        failure.holders = crate::linux::open_files::holders(&failure.path);
    }
    failure
}

/// Why `error` failed, in the user's words. Linux's error numbers, not Windows' codes
/// (`arke_core::failure::from_io` reads a raw error as a Win32 code).
fn reason(error: &io::Error) -> FailReason {
    let Some(errno) = error.raw_os_error() else {
        return match error.kind() {
            io::ErrorKind::NotFound => FailReason::Gone,
            io::ErrorKind::PermissionDenied => FailReason::AccessDenied,
            io::ErrorKind::AlreadyExists => FailReason::NameTaken,
            io::ErrorKind::ReadOnlyFilesystem => FailReason::ReadOnly,
            io::ErrorKind::StorageFull => FailReason::DiskFull,
            _ => FailReason::Other,
        };
    };
    match errno {
        libc::ENOENT => FailReason::Gone,
        libc::EACCES | libc::EPERM => FailReason::AccessDenied,
        libc::EROFS => FailReason::ReadOnly,
        libc::ENOSPC | libc::EDQUOT => FailReason::DiskFull,
        libc::EFBIG => FailReason::TooBigForDrive,
        libc::ENAMETOOLONG => FailReason::PathTooLong,
        libc::EEXIST | libc::ENOTEMPTY => FailReason::NameTaken,
        libc::EBUSY | libc::ETXTBSY => FailReason::InUse,
        libc::ENOTCONN
        | libc::EHOSTDOWN
        | libc::EHOSTUNREACH
        | libc::ENETDOWN
        | libc::ENETUNREACH
        | libc::ETIMEDOUT
        | libc::ESTALE
        | libc::ECONNRESET
        | libc::ECONNABORTED => FailReason::Offline,
        libc::ENODEV | libc::ENXIO => FailReason::DriveGone,
        _ => FailReason::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn words() -> Words {
        Words {
            into_itself: "inside".into(),
        }
    }

    fn progress() -> Arc<OpProgress> {
        Arc::new(OpProgress::default())
    }

    /// A trash laid out as the spec has it (`files/`, `info/`), in a temp folder.
    struct FakeBin {
        root: PathBuf,
        refuse: bool,
    }

    impl FakeBin {
        fn info(&self, name: &OsStr) -> PathBuf {
            let mut info_name = name.to_os_string();
            info_name.push(".trashinfo");
            self.root.join("info").join(info_name)
        }
    }

    impl Bin for FakeBin {
        fn put(&self, path: &Path) -> io::Result<PathBuf> {
            if self.refuse {
                return Err(io::ErrorKind::Unsupported.into());
            }
            let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            fs::create_dir_all(self.root.join("files"))?;
            fs::create_dir_all(self.root.join("info"))?;
            fs::write(
                self.info(name),
                format!("[Trash Info]\nPath={}\n", path.display()),
            )?;
            let in_trash = self.root.join("files").join(name);
            fs::rename(path, &in_trash)?;
            Ok(in_trash)
        }

        fn take_back(&self, in_trash: &Path) -> io::Result<PathBuf> {
            let name = in_trash.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            let info = self.info(name);
            let original = original_of(&info).ok_or(io::ErrorKind::InvalidData)?;
            fs::rename(in_trash, &original)?;
            fs::remove_file(info)?;
            Ok(original)
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn set_modified(path: &Path, when: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(when))
            .unwrap();
    }

    fn copy(sources: &[&Path], dest: &Path) -> FileOp {
        FileOp::Copy {
            sources: sources.iter().map(|p| p.to_path_buf()).collect(),
            dest: dest.to_path_buf(),
        }
    }

    fn move_op(sources: &[&Path], dest: &Path) -> FileOp {
        FileOp::Move {
            sources: sources.iter().map(|p| p.to_path_buf()).collect(),
            dest: dest.to_path_buf(),
        }
    }

    /// A tree to copy: a file with its own mode and time, a large file (past one block of the
    /// kernel's copy), a link, and an empty folder.
    fn tree(root: &Path) -> (PathBuf, SystemTime) {
        let dir = root.join("dir");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir(dir.join("empty")).unwrap();
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::set_permissions(dir.join("a.txt"), fs::Permissions::from_mode(0o640)).unwrap();
        // 2017-07-14 02:40:01 UTC: a time no copy would get by itself.
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_001);
        set_modified(&dir.join("a.txt"), then);
        let big: Vec<u8> = (0..RANGE_STEP + 12_345).map(|i| (i % 251) as u8).collect();
        fs::write(dir.join("sub").join("big.bin"), &big).unwrap();
        std::os::unix::fs::symlink("a.txt", dir.join("link")).unwrap();
        (dir, then)
    }

    fn check_tree(copy: &Path, then: SystemTime) {
        assert_eq!(names(copy), ["a.txt", "empty", "link", "sub"]);
        assert_eq!(fs::read(copy.join("a.txt")).unwrap(), b"hello");
        let meta = fs::metadata(copy.join("a.txt")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        assert_eq!(meta.modified().unwrap(), then);
        assert_eq!(
            fs::read(copy.join("sub").join("big.bin")).unwrap().len(),
            RANGE_STEP + 12_345
        );
        let link = fs::symlink_metadata(copy.join("link")).unwrap();
        assert!(link.is_symlink(), "a link stays a link");
        assert_eq!(
            fs::read_link(copy.join("link")).unwrap(),
            Path::new("a.txt")
        );
    }

    #[test]
    fn a_copy_keeps_contents_modes_times_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, then) = tree(tmp.path());
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let progress = progress();
        let (result, undo) = run(&copy(&[&dir], &dest), &progress, &no_bin(), &words());
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        check_tree(&dest.join("dir"), then);
        assert_eq!(names(&dest), ["dir"], "no temporary file left");
        assert_eq!(undo, Some(Undo::Remove(vec![dest.join("dir")])));
        assert!(progress.work().in_bytes);
        assert!(progress.work().done >= (RANGE_STEP + 5) as u64);
        assert_eq!(
            progress.done.load(Ordering::Relaxed),
            6,
            "every file and folder"
        );
    }

    /// A copy the user makes keeps its source's permissions; one made as root lets nobody else
    /// write to it, whatever its source allowed: a world-writable file copied into a folder
    /// root trusts must not become a root-owned file anyone may change.
    #[test]
    fn a_copy_as_root_lets_nobody_else_write() {
        let tmp = tempfile::tempdir().unwrap();
        let open = tmp.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::write(open.join("any.txt"), b"x").unwrap();
        fs::create_dir(open.join("sticky")).unwrap();
        fs::set_permissions(open.join("any.txt"), fs::Permissions::from_mode(0o777)).unwrap();
        fs::set_permissions(open.join("sticky"), fs::Permissions::from_mode(0o1777)).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;

        let as_user = tmp.path().join("as_user");
        let as_root = tmp.path().join("as_root");
        fs::create_dir(&as_user).unwrap();
        fs::create_dir(&as_root).unwrap();
        let (result, _) = run(&copy(&[&open], &as_user), &progress(), &no_bin(), &words());
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        let (result, _) = run_with(
            &copy(&[&open], &as_root),
            &progress(),
            &no_bin(),
            &words(),
            Rules::ROOT,
        );
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");

        assert_eq!(mode(&as_user.join("open")), 0o777);
        assert_eq!(mode(&as_user.join("open/any.txt")), 0o777);
        assert_eq!(mode(&as_user.join("open/sticky")), 0o1777);
        assert_eq!(mode(&as_root.join("open")), 0o755);
        assert_eq!(mode(&as_root.join("open/any.txt")), 0o755);
        assert_eq!(mode(&as_root.join("open/sticky")), 0o1755);
    }

    /// What is mounted inside an item: a delete never goes into it (a bind-mounted `/home` in
    /// an old chroot stays whole), nor does a copy run as root; the user's copy does, as
    /// `cp -r`. Run in a mount namespace of its own ([`mounts_child`]), where the system lets a
    /// user have one (`unshare -rm`); skipped elsewhere.
    #[test]
    fn mounts_inside_items_are_left_alone() {
        let usable = std::process::Command::new("unshare")
            .args(["-rm", "true"])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !usable {
            log::warn!("no user namespaces here: skipped");
            return;
        }
        let status = std::process::Command::new("unshare")
            .arg("-rm")
            .arg(std::env::current_exe().unwrap())
            .args([
                "linux::file_ops::tests::mounts_child",
                "--exact",
                "--ignored",
                "--test-threads",
                "1",
            ])
            .env("ARKE_MOUNTS_CHILD", "1")
            .status()
            .unwrap();
        assert!(
            status.success(),
            "the checks in the namespace failed: {status}"
        );
    }

    /// [`mounts_inside_items_are_left_alone`]'s checks, as root of a namespace of its own: a
    /// `tmpfs` (another device) and a bind mount (the same device) inside a folder.
    #[test]
    #[ignore = "run by mounts_inside_items_are_left_alone in a mount namespace"]
    fn mounts_child() {
        if std::env::var_os("ARKE_MOUNTS_CHILD").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mount = |args: &[&str]| {
            let done = std::process::Command::new("mount").args(args).status();
            assert!(done.unwrap().success(), "mount {args:?}");
        };
        let tree = tmp.path().join("tree");
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(tree.join("tmpfs")).unwrap();
        fs::create_dir_all(tree.join("bound")).unwrap();
        fs::create_dir(&elsewhere).unwrap();
        fs::write(tree.join("own.txt"), b"own").unwrap();
        fs::write(elsewhere.join("home.txt"), b"home").unwrap();
        mount(&["-t", "tmpfs", "none", tree.join("tmpfs").to_str().unwrap()]);
        fs::write(tree.join("tmpfs/disk.txt"), b"disk").unwrap();
        let bound = tree.join("bound");
        mount(&[
            "--bind",
            elsewhere.to_str().unwrap(),
            bound.to_str().unwrap(),
        ]);

        let as_root = tmp.path().join("as_root");
        let as_user = tmp.path().join("as_user");
        fs::create_dir(&as_root).unwrap();
        fs::create_dir(&as_user).unwrap();
        let copy_as = |dest: &Path, rules| {
            run_with(
                &copy(&[&tree], dest),
                &progress(),
                &no_bin(),
                &words(),
                rules,
            )
            .0
        };
        match copy_as(&as_root, Rules::ROOT) {
            Err(PlatformError::Items { failed }) => {
                let mut paths: Vec<_> = failed.iter().map(|f| f.path.clone()).collect();
                paths.sort();
                assert_eq!(paths, [tree.join("bound"), tree.join("tmpfs")]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            names(&as_root.join("tree")),
            ["own.txt"],
            "nothing mounted copied"
        );
        assert!(matches!(
            copy_as(&as_user, Rules::USER),
            Ok(OpOutcome::Done)
        ));
        assert!(as_user.join("tree/tmpfs/disk.txt").is_file());
        assert!(as_user.join("tree/bound/home.txt").is_file());

        let delete = FileOp::Delete {
            paths: vec![tree.clone()],
            recycle: false,
        };
        match run(&delete, &progress(), &no_bin(), &words()).0 {
            Err(PlatformError::Items { failed }) => {
                assert!(failed.iter().any(|f| f.path == tree.join("tmpfs")));
                assert!(failed.iter().any(|f| f.path == tree.join("bound")));
            }
            other => panic!("{other:?}"),
        }
        assert!(!tree.join("own.txt").exists(), "the folder's own items go");
        assert!(
            tree.join("tmpfs/disk.txt").is_file(),
            "the disk stays whole"
        );
        assert!(
            elsewhere.join("home.txt").is_file(),
            "the bound folder stays whole"
        );

        // The mount itself, deleted as an item: nothing on it goes.
        let delete = FileOp::Delete {
            paths: vec![tree.join("tmpfs")],
            recycle: false,
        };
        assert!(run(&delete, &progress(), &no_bin(), &words()).0.is_err());
        assert!(tree.join("tmpfs/disk.txt").is_file());
    }

    /// The trash of a test that never deletes to it: there is none.
    fn no_bin() -> FakeBin {
        FakeBin {
            root: PathBuf::new(),
            refuse: true,
        }
    }

    #[test]
    fn a_move_to_another_file_system_copies_then_deletes() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, then) = tree(tmp.path());
        let target = tmp.path().join("moved");
        let progress = progress();
        let words = words();
        let mut run = Run::new(&progress, &words, Rules::USER);
        run.in_bytes = true;
        let meta = fs::symlink_metadata(&dir).unwrap();
        // What a rename refused with EXDEV leads to.
        let moved = run.move_across(&dir, &meta, &target, false);
        assert!(matches!(moved, Ok(true)), "{moved:?}");
        assert!(!dir.exists(), "the source is deleted once copied");
        check_tree(&target, then);
        assert!(run.failed.is_empty());
    }

    #[test]
    fn a_copy_beside_itself_is_numbered() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path();
        fs::write(folder.join("a.txt"), b"x").unwrap();
        fs::write(folder.join("A (2).txt"), b"x").unwrap();
        fs::create_dir(folder.join("d.x")).unwrap();
        fs::write(folder.join(".bashrc"), b"x").unwrap();
        let free = |name: &str, is_dir| free_name(folder, OsStr::new(name), is_dir);
        assert_eq!(
            free("a.txt", false),
            "a (2).txt",
            "names are case-sensitive"
        );
        assert_eq!(free("d.x", true), "d.x (2)", "a folder has no extension");
        assert_eq!(free(".bashrc", false), ".bashrc (2)");
        assert_eq!(free("new.txt", false), "new.txt");

        let a = folder.join("a.txt");
        for _ in 0..2 {
            let (result, _) = run(&copy(&[&a], folder), &progress(), &no_bin(), &words());
            assert!(result.is_ok(), "{result:?}");
        }
        assert!(folder.join("a (2).txt").is_file());
        assert!(folder.join("a (3).txt").is_file());
    }

    #[test]
    fn a_taken_name_is_refused_and_a_chosen_file_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(src.join("a.txt"), b"new").unwrap();
        fs::write(dest.join("a.txt"), b"old").unwrap();
        let (result, undo) = run(
            &copy(&[&src.join("a.txt")], &dest),
            &progress(),
            &no_bin(),
            &words(),
        );
        let Err(PlatformError::Items { failed }) = result else {
            panic!("{result:?}");
        };
        assert_eq!(failed[0].reason, FailReason::NameTaken);
        assert_eq!(failed[0].path, dest.join("a.txt"));
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"old");
        assert_eq!(undo, None);

        let meta = fs::metadata(dest.join("a.txt")).unwrap();
        let settled = SettledOp {
            items: vec![Placed {
                source: src.join("a.txt"),
                folder: dest.clone(),
                landing: Landing::Replaces,
            }],
            replaced: vec![Seen {
                path: dest.join("a.txt"),
                size: meta.len(),
                modified: meta.modified().ok(),
            }],
            ..SettledOp::plain(copy(&[&src.join("a.txt")], &dest))
        };
        let (result, _) = run_settled(&settled, &progress(), &words());
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"new");
        assert_eq!(names(&dest), ["a.txt"]);
    }

    #[test]
    fn a_cancelled_copy_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, _) = tree(tmp.path());
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let progress = progress();
        progress.cancel.store(true, Ordering::Relaxed);
        let words = words();
        let mut run = Run::new(&progress, &words, Rules::USER);
        let file = dir.join("a.txt");
        let meta = fs::symlink_metadata(&file).unwrap();
        let copied = run.copy_top(Src::top(&file), &meta, &dest.join("a.txt"), false);
        assert!(matches!(copied, Err(Fault::Cancelled)));
        let meta = fs::symlink_metadata(&dir).unwrap();
        let copied = run.copy_top(Src::top(&dir), &meta, &dest.join("dir"), false);
        assert!(matches!(copied, Err(Fault::Cancelled)));
        assert!(names(&dest).is_empty(), "no half file, no half folder");

        let (result, undo) = super::run(&copy(&[&dir], &dest), &progress, &no_bin(), &words);
        assert!(matches!(result, Ok(OpOutcome::Cancelled)));
        assert_eq!(undo, None);
    }

    #[test]
    fn a_folder_is_not_moved_into_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir_all(dir.join("sub")).unwrap();
        let (result, undo) = run(
            &move_op(&[&dir], &dir.join("sub")),
            &progress(),
            &no_bin(),
            &words(),
        );
        let Err(PlatformError::Items { failed }) = result else {
            panic!("{result:?}");
        };
        assert_eq!(failed[0].detail, "inside");
        assert!(dir.join("sub").is_dir() && !dir.join("sub").join("dir").exists());
        assert_eq!(undo, None);
    }

    #[test]
    fn undo_puts_moves_back_and_removes_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = FakeBin {
            root: tmp.path().join("trash"),
            refuse: false,
        };
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        let (result, undo) = run(
            &move_op(&[&src.join("a.txt")], &dest),
            &progress(),
            &bin,
            &words(),
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(dest.join("a.txt").is_file());
        let undone = super::undo(&undo.unwrap(), &progress(), &bin, &words());
        assert!(matches!(undone, Ok(OpOutcome::Done)), "{undone:?}");
        assert!(src.join("a.txt").is_file() && !dest.join("a.txt").exists());

        // A copy and an empty folder: the copy goes to the trash, the folder for good.
        fs::create_dir(src.join("empty")).unwrap();
        let (_, undo) = run(
            &copy(&[&src.join("a.txt"), &src.join("empty")], &dest),
            &progress(),
            &bin,
            &words(),
        );
        let undone = super::undo(&undo.unwrap(), &progress(), &bin, &words());
        assert!(matches!(undone, Ok(OpOutcome::Done)), "{undone:?}");
        assert!(names(&dest).is_empty());
        assert_eq!(names(&bin.root.join("files")), ["a.txt"]);

        // Nothing is done when an item to put back is gone.
        let gone = Undo::PutBack(vec![PutBack {
            now: dest.join("nothing").to_string_lossy().into_owned(),
            parent: src,
            name: "nothing".into(),
        }]);
        let undone = super::undo(&gone, &progress(), &bin, &words());
        assert!(matches!(undone, Err(PlatformError::Missing { .. })));
    }

    #[test]
    fn trashing_is_undone_and_a_file_system_without_a_trash_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = FakeBin {
            root: tmp.path().join("trash"),
            refuse: false,
        };
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a b.txt"), b"a").unwrap();
        let delete = FileOp::Delete {
            paths: vec![src.join("a b.txt")],
            recycle: true,
        };
        let (result, undo) = run(&delete, &progress(), &bin, &words());
        assert!(result.is_ok(), "{result:?}");
        assert!(!src.join("a b.txt").exists());
        let undo = undo.unwrap();
        let undone = super::undo(&undo, &progress(), &bin, &words());
        assert!(matches!(undone, Ok(OpOutcome::Done)), "{undone:?}");
        assert!(src.join("a b.txt").is_file());
        assert!(
            names(&bin.root.join("info")).is_empty(),
            "its record went too"
        );

        // Put back elsewhere (dragged out of the trash): moved there, its record gone.
        let (_, undo) = run(&delete, &progress(), &bin, &words());
        let Some(Undo::PutBack(mut items)) = undo else {
            panic!("no undo");
        };
        let elsewhere = tmp.path().join("elsewhere");
        items[0].parent.clone_from(&elsewhere);
        let undone = super::undo(&Undo::PutBack(items), &progress(), &bin, &words());
        assert!(undone.is_ok(), "{undone:?}");
        assert!(elsewhere.join("a b.txt").is_file());
        assert!(names(&bin.root.join("info")).is_empty());

        let (result, undo) = run(
            &FileOp::Delete {
                paths: vec![elsewhere.join("a b.txt")],
                recycle: true,
            },
            &progress(),
            &no_bin(),
            &words(),
        );
        let Err(PlatformError::Items { failed }) = result else {
            panic!("{result:?}");
        };
        assert_eq!(failed[0].reason, FailReason::NoRecycleBin);
        assert!(
            elsewhere.join("a b.txt").is_file(),
            "kept for the app to ask"
        );
        assert_eq!(undo, None);
    }

    #[test]
    fn a_permanent_delete_takes_whole_trees_and_skips_what_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, _) = tree(tmp.path());
        let delete = FileOp::Delete {
            paths: vec![dir.clone(), tmp.path().join("gone")],
            recycle: false,
        };
        let progress = progress();
        let (result, undo) = run(&delete, &progress, &no_bin(), &words());
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert!(!dir.exists());
        assert_eq!(undo, None);
        assert_eq!(progress.done.load(Ordering::Relaxed), 2);
    }

    /// A folder, as looked at before, is only opened while its name is still that folder: a link
    /// or another folder put in its place meanwhile is refused, so nothing is read or deleted
    /// through it.
    #[test]
    fn a_folder_swapped_for_a_link_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("keep.txt"), b"keep").unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let seen = fs::symlink_metadata(&dir).unwrap();
        assert!(open_dir(Src::top(&dir), &seen).is_ok());

        // Made while the first still exists, so it can't get the same inode number back.
        let another = tmp.path().join("another");
        fs::create_dir(&another).unwrap();
        let moved = tmp.path().join("moved");
        fs::rename(&dir, &moved).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
        assert!(open_dir(Src::top(&dir), &seen).is_err(), "a link");
        fs::remove_file(&dir).unwrap();
        fs::rename(&another, &dir).unwrap();
        let other = open_dir(Src::top(&dir), &seen).map(drop).unwrap_err();
        assert_eq!(other.raw_os_error(), Some(libc::EAGAIN), "another folder");

        // A delete of a folder holding a link to another deletes the link only.
        std::os::unix::fs::symlink(&elsewhere, dir.join("link")).unwrap();
        let delete = FileOp::Delete {
            paths: vec![dir.clone()],
            recycle: false,
        };
        let (result, _) = run(&delete, &progress(), &no_bin(), &words());
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert!(!dir.exists());
        assert_eq!(fs::read(elsewhere.join("keep.txt")).unwrap(), b"keep");
    }

    /// A file is only read while its name is still a file: a link put in its place is not
    /// followed, and a pipe is refused without waiting for anyone to write to it.
    #[test]
    fn a_file_swapped_for_a_link_or_a_pipe_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let secret = tmp.path().join("secret");
        fs::write(&secret, b"secret").unwrap();
        let file = tmp.path().join("a.txt");
        fs::write(&file, b"a").unwrap();
        let seen = fs::symlink_metadata(&file).unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let progress = progress();
        let words = words();
        let mut run = Run::new(&progress, &words, Rules::USER);

        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&secret, &file).unwrap();
        let copied = run.copy_top(Src::top(&file), &seen, &dest.join("a.txt"), false);
        assert!(matches!(copied, Err(Fault::Io(_))), "{copied:?}");

        fs::remove_file(&file).unwrap();
        let c_file = c_path(&file).unwrap();
        // SAFETY: a NUL-terminated path that lives through the call.
        assert_eq!(unsafe { libc::mkfifo(c_file.as_ptr(), 0o600) }, 0);
        let copied = run.copy_top(Src::top(&file), &seen, &dest.join("a.txt"), false);
        assert!(matches!(copied, Err(Fault::Io(_))), "{copied:?}");
        assert!(
            names(&dest).is_empty(),
            "nothing copied, no temporary file left"
        );
    }

    /// After a move to another file system, only what was copied is deleted from the source:
    /// something that wasn't (put there meanwhile) stays, with its folder.
    #[test]
    fn a_move_deletes_only_what_it_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, _) = tree(tmp.path());
        let meta = fs::symlink_metadata(&dir).unwrap();
        let progress = progress();
        let words = words();
        let mut run = Run::new(&progress, &words, Rules::USER);
        let mut copied = HashSet::new();
        for path in [
            dir.clone(),
            dir.join("a.txt"),
            dir.join("link"),
            dir.join("empty"),
            dir.join("sub"),
        ] {
            copied.insert(ident(&fs::symlink_metadata(path).unwrap()));
        }
        // `sub/big.bin` came in after the copy.
        run.remove_copied(&dir, &meta, &copied);
        assert_eq!(names(&dir), ["sub"]);
        assert_eq!(names(&dir.join("sub")), ["big.bin"]);
        assert!(run.failed.is_empty(), "{:?}", run.failed);
    }

    #[test]
    fn renames_and_new_items_refuse_taken_names() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path();
        fs::write(folder.join("a"), b"a").unwrap();
        fs::write(folder.join("b"), b"b").unwrap();
        let rename = |name: &str| FileOp::Rename {
            path: folder.join("a"),
            new_name: name.into(),
        };
        let (result, _) = run(&rename("b"), &progress(), &no_bin(), &words());
        assert!(matches!(result, Err(PlatformError::Items { .. })));
        assert_eq!(fs::read(folder.join("b")).unwrap(), b"b");
        let (result, _) = run(&rename("x/y"), &progress(), &no_bin(), &words());
        assert!(result.is_err(), "no folder in a name");

        let (result, undo) = run(&rename("c"), &progress(), &no_bin(), &words());
        assert!(result.is_ok(), "{result:?}");
        assert!(super::undo(&undo.unwrap(), &progress(), &no_bin(), &words()).is_ok());
        assert!(folder.join("a").is_file() && !folder.join("c").exists());

        let new_folder = FileOp::NewFolder {
            parent: folder.to_path_buf(),
            name: "New folder".into(),
        };
        let (result, undo) = run(&new_folder, &progress(), &no_bin(), &words());
        assert!(result.is_ok(), "{result:?}");
        let (again, _) = run(&new_folder, &progress(), &no_bin(), &words());
        assert!(again.is_err(), "taken meanwhile");
        // Still empty: removed for good, without the trash.
        assert!(super::undo(&undo.unwrap(), &progress(), &no_bin(), &words()).is_ok());
        assert!(!folder.join("New folder").exists());
    }

    #[test]
    fn a_trash_record_names_where_its_item_came_from() {
        let tmp = tempfile::tempdir().unwrap();
        let trash = tmp.path().join(".Trash-1000");
        fs::create_dir_all(trash.join("info")).unwrap();
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::write(trash.join("files").join("x"), b"").unwrap();
        fs::write(
            trash.join("info").join("x.trashinfo"),
            "[Trash Info]\nPath=docs/a%20b%C3%A9\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();
        let info = trash_info(&trash.join("files").join("x")).unwrap();
        assert_eq!(
            original_of(&info),
            Some(tmp.path().join("docs").join("a bé"))
        );
        assert_eq!(trash_info(&tmp.path().join("x")), None);
    }

    #[test]
    fn errors_read_as_reasons() {
        let errno = io::Error::from_raw_os_error;
        assert_eq!(reason(&errno(libc::ENOENT)), FailReason::Gone);
        assert_eq!(reason(&errno(libc::EACCES)), FailReason::AccessDenied);
        assert_eq!(
            reason(&errno(libc::EIO)),
            FailReason::Other,
            "not Win32's 5"
        );
        assert_eq!(reason(&errno(libc::EEXIST)), FailReason::NameTaken);
        assert_eq!(reason(&errno(libc::ENOSPC)), FailReason::DiskFull);
        assert_eq!(reason(&errno(libc::EROFS)), FailReason::ReadOnly);
        assert_eq!(
            reason(&io::ErrorKind::PermissionDenied.into()),
            FailReason::AccessDenied
        );
        let text = failure(PathBuf::from("/x"), &errno(libc::EACCES));
        assert_eq!(text.detail, "Permission denied");
    }
}
