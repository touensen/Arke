// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File operations with a place in an archive among their paths ([`RemoteShell`]): copying and
//! moving out of one, and changing a zip (#515, #1490).
//!
//! - One operation writes each zip once, whatever it does to how many items
//!   ([`arke_core::archive_service::Archives::change`]). Where every item lands was settled
//!   before, as for any copy; what is taken by now is refused and reported.
//! - What goes into a zip from a server or another archive is brought to a staging folder first.
//! - A move deletes the originals last: from the disk (into the Recycle Bin) once the new zip is
//!   in the old one's place, and from a zip once the files are complete outside of it. Whatever
//!   goes wrong in between leaves an item in both places, never in none.
//! - Undo puts back or takes away the items as any undo does, for which these are paths like
//!   others. It only does while the zips are as the operation left them ([`Done`]): there is no
//!   Recycle Bin to find an item in that was changed since.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::archive::{
    ArchiveError, ArchiveStamp, ArchiveTree, ChangeSummary, Clash, NodeId, ZipChange,
};
use arke_core::archive_path::{ArchivePath, in_archive};
use arke_core::archive_service::{Job, TakeError, fixed_by_name};
use arke_core::failure::FailReason;
use arke_remote::NoProgress;
use arke_remote::hub::local_name;

use super::unpack::{Meter, place_of};
use super::{
    RemoteShell, Sink, StageGuard, download_tree, free_name, kept_for_links, outcome, remote,
    stage_dir,
};
use crate::shell::{
    FileOp, Found, ItemFailure, Landing, OpOutcome, OpProgress, Placed, PutBack, Seen, SettledOp,
    Shell, ShellError, Undo, WindowRef,
};

/// Operations that can be undone while the archives are as they left them, at most: more than the
/// undo history has.
const KEEP_DONE: usize = 64;

/// An operation that changed archives, for its undo.
pub(super) struct Done {
    undo: Undo,
    states: Vec<State>,
}

/// An archive file before and after an operation.
#[derive(Clone, Debug)]
struct State {
    archive: PathBuf,
    before: ArchiveStamp,
    after: ArchiveStamp,
}

/// Leaves the line that sums up an operation on archives on `progress.log`, as the other ways of
/// copying do, with the time per file ([`Meter`]): the app puts it in the log when the job ends.
fn leave_summary(
    items: usize,
    started: std::time::Instant,
    progress: &OpProgress,
    result: &Result<OpOutcome, ShellError>,
) {
    use std::sync::atomic::Ordering;
    let failed: &[ItemFailure] = match result {
        Err(ShellError::Items { failed } | ShellError::Stopped { failed, .. }) => failed,
        _ => &[],
    };
    let ran = progress.log.paths();
    let facts = arke_platform::op_summary::Facts {
        items,
        entries: progress.done.load(Ordering::Relaxed),
        bytes: progress.bytes.load(Ordering::Relaxed),
        took: started.elapsed(),
        ran: &ran,
        files: &progress.log.files,
        failed,
    };
    // Nothing here is held open by a program: no lookup of who holds a file.
    progress
        .log
        .set_line(arke_platform::op_summary::summary(&facts, |_| Vec::new()));
}

/// Why `op` can't be done, as far as its paths tell: it would change an archive that isn't a zip,
/// or one in another archive. Asks the disk nothing.
pub(crate) fn barred(op: &FileOp) -> Option<ShellError> {
    let into = |folder: &Path| {
        let reason = fixed_by_name(&place_of(folder)?)?;
        let error = TakeError::from(ArchiveError::Unchangeable { reason });
        Some(ShellError::from(error))
    };
    let item = |path: &Path| {
        // The archive as a folder is no item of itself: everything in it would go.
        if place_of(path)?.is_root() {
            return Some(ShellError::NotInArchive);
        }
        into(path)
    };
    match op {
        FileOp::Copy { dest, .. } => into(dest),
        FileOp::Move { sources, dest } => {
            into(dest).or_else(|| sources.iter().find_map(|path| item(path)))
        }
        FileOp::Delete { paths, .. } => paths.iter().find_map(|path| item(path)),
        FileOp::Rename { path, .. } => item(path),
        FileOp::RenameMany { items } => items.iter().find_map(|(path, _)| item(path)),
        FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => into(parent),
    }
}

/// What is said when an archive isn't any more as an operation left it.
fn changed_since(archive: &Path) -> TakeError {
    TakeError::from(ArchiveError::Changed {
        path: archive.to_path_buf(),
    })
}

/// `name` in the folder `folder` of an archive.
fn joined(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// The folder `path`, a place in an archive, is in.
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// `path` as a zip tells its items apart: without case on Windows.
fn fold(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// `path`, which may be one of an item in a zip, as an undo has it.
fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// What undoes a move of `item` that landed at `now`.
fn put_back(item: &Placed, now: &Path) -> Option<PutBack> {
    Some(PutBack {
        now: text(now),
        parent: item.source.parent()?.to_path_buf(),
        name: text(Path::new(item.source.file_name()?)),
    })
}

/// Where an item that goes into a zip comes from.
enum Source {
    /// The zip itself: it only moves.
    Inside(String),
    /// The disk: itself, or its copy in a staging folder.
    Disk(PathBuf),
}

/// An item on its way into a zip.
struct Incoming<'a> {
    item: &'a Placed,
    from: Source,
    /// Its name, which it lands under unless that was settled differently.
    name: String,
    is_dir: bool,
}

/// An operation on archives under way.
struct Work<'a> {
    shell: &'a RemoteShell,
    owner: Option<WindowRef>,
    progress: &'a Arc<OpProgress>,
    /// For an undo: the states its operation left the archives in.
    expected: Option<&'a [State]>,
    /// The archives changed so far.
    states: Vec<State>,
    failed: Vec<ItemFailure>,
    /// Items that are there now and weren't before, for the undo.
    created: Vec<PathBuf>,
    /// Items that went somewhere else.
    moved: Vec<PutBack>,
    /// Something can't be taken back.
    lost: bool,
}

impl RemoteShell {
    /// Runs `op`, which has a place in an archive among its paths.
    pub(super) fn run_in_archives(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        let started = std::time::Instant::now();
        let mut work = Work::new(self, owner, progress, None);
        let result = work.run(op);
        let (result, undo, states) = work.end(result);
        leave_summary(op.items.len(), started, progress, &result);
        if let Some(undo) = undo.as_ref().filter(|_| !states.is_empty()) {
            let mut done = self.archive_done.lock();
            done.push(Done {
                undo: undo.clone(),
                states,
            });
            let extra = done.len().saturating_sub(KEEP_DONE);
            done.drain(..extra);
        }
        (result, undo)
    }

    /// The second half of a move out of archives whose items were put in place as administrator
    /// (`unpack.rs`): `gone`, which got there, leave their archives, as the user, with the folders
    /// `emptied` by that. Returns how the copy ended, `result`, with what this added to it.
    pub(super) fn leave_archives(
        &self,
        gone: &[PathBuf],
        emptied: &[PathBuf],
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
        result: Result<OpOutcome, ShellError>,
    ) -> Result<OpOutcome, ShellError> {
        let mut work = Work::new(self, owner, progress, None);
        let ended = work.delete_packed(gone, emptied, true).and(result);
        work.end(ended).0
    }

    /// Undoes an operation on archives ([`Self::run_in_archives`]) if they are as it left them.
    /// `None` when `undo` is of one the system did.
    pub(super) fn undo_in_archives(
        &self,
        undo: &Undo,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Option<Result<OpOutcome, ShellError>> {
        let archive = match undo {
            Undo::Remove(paths) => paths.iter().find_map(|path| place_of(path)),
            Undo::PutBack(items) => items
                .iter()
                .find_map(|i| place_of(Path::new(&i.now)).or_else(|| place_of(&i.parent))),
        }?;
        let known = self
            .archive_done
            .lock()
            .iter()
            .rfind(|done| done.undo == *undo)
            .map(|done| done.states.clone());
        let Some(expected) = known else {
            return Some(Err(changed_since(archive.file()).into()));
        };
        // Asked before anything is copied out of one, and again as each is written.
        let as_left =
            |state: &&State| ArchiveStamp::of(&state.archive).is_ok_and(|now| now == state.after);
        if let Some(other) = expected.iter().find(|state| !as_left(state)) {
            return Some(Err(changed_since(&other.archive).into()));
        }
        let ops = match undo {
            Undo::Remove(paths) => vec![SettledOp::plain(FileOp::Delete {
                paths: paths.clone(),
                recycle: true,
            })],
            Undo::PutBack(items) => moves_back(items),
        };
        let mut work = Work::new(self, owner, progress, Some(&expected));
        let mut result = Ok(OpOutcome::Done);
        for op in &ops {
            result = work.run(op);
            if !matches!(result, Ok(OpOutcome::Done)) {
                break;
            }
        }
        let (result, _, states) = work.end(result);
        if matches!(result, Ok(OpOutcome::Done)) {
            // What was done before it can be undone next: the archives are as that had left them.
            let mut done = self.archive_done.lock();
            done.retain(|done| done.undo != *undo);
            for now in &states {
                let Some(was) = State::of(&now.archive, &expected) else {
                    continue;
                };
                for state in done.iter_mut().flat_map(|done| &mut done.states) {
                    if same_file(&state.archive, &now.archive) && state.after == was.before {
                        state.after = now.after;
                    }
                }
            }
        }
        Some(result)
    }
}

impl State {
    /// What `states` say of the archive file `file`.
    fn of<'a>(file: &Path, states: &'a [Self]) -> Option<&'a Self> {
        states.iter().find(|state| same_file(&state.archive, file))
    }
}

/// Whether two paths are the same archive file's, however they are written.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || arke_core::path::key(a) == arke_core::path::key(b)
}

/// The moves that put `items` back where they were: one for each archive that gets some, and one
/// for the others.
fn moves_back(items: &[PutBack]) -> Vec<SettledOp> {
    let mut ops: Vec<(Option<ArchivePath>, Vec<Placed>)> = Vec::new();
    for item in items {
        let to = place_of(&item.parent);
        let placed = Placed {
            source: PathBuf::from(&item.now),
            folder: item.parent.clone(),
            landing: Landing::Renamed(item.name.clone()),
        };
        let same = |other: &Option<ArchivePath>| match (other, &to) {
            (Some(a), Some(b)) => same_file(a.file(), b.file()),
            (a, b) => a.is_none() && b.is_none(),
        };
        match ops.iter_mut().find(|(other, _)| same(other)) {
            Some((_, items)) => items.push(placed),
            None => ops.push((to, vec![placed])),
        }
    }
    ops.into_iter()
        .filter_map(|(_, items)| {
            let dest = items.first()?.folder.clone();
            let sources = items.iter().map(|item| item.source.clone()).collect();
            Some(SettledOp {
                items,
                ..SettledOp::plain(FileOp::Move { sources, dest })
            })
        })
        .collect()
}

impl<'a> Work<'a> {
    const fn new(
        shell: &'a RemoteShell,
        owner: Option<WindowRef>,
        progress: &'a Arc<OpProgress>,
        expected: Option<&'a [State]>,
    ) -> Self {
        Self {
            shell,
            owner,
            progress,
            expected,
            states: Vec::new(),
            failed: Vec::new(),
            created: Vec::new(),
            moved: Vec::new(),
            lost: false,
        }
    }

    /// How it ended, and what takes back what was done.
    fn end(
        mut self,
        result: Result<OpOutcome, ShellError>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>, Vec<State>) {
        let result = match result {
            Ok(OpOutcome::Done) if !self.failed.is_empty() => Err(ShellError::Items {
                failed: self.failed,
            }),
            Err(ShellError::Items { failed }) => {
                self.failed.extend(failed);
                Err(ShellError::Items {
                    failed: self.failed,
                })
            }
            Err(error) if error.is_cancelled() => outcome(Err(error)),
            result => result,
        };
        // Stopped halfway, some of what was to come out isn't there.
        let there = |path: &PathBuf| in_archive(path) || std::fs::symlink_metadata(path).is_ok();
        self.created.retain(there);
        let undo = match (self.created.is_empty(), self.moved.is_empty()) {
            _ if self.lost => None,
            (false, true) => Some(Undo::Remove(self.created)),
            (true, false) => Some(Undo::PutBack(self.moved)),
            _ => None,
        };
        (result, undo, self.states)
    }

    fn run(&mut self, op: &SettledOp) -> Result<OpOutcome, ShellError> {
        if let Some(barred) = barred(&op.op) {
            return Err(barred);
        }
        match &op.op {
            FileOp::Copy { dest, .. } | FileOp::Move { dest, .. } => match place_of(dest) {
                Some(dest) => self.put_in(op, &dest),
                None => self.take_out(op),
            },
            FileOp::Delete { paths, recycle } => self.delete(paths, *recycle),
            FileOp::Rename { path, new_name } => self.rename(&[(path.clone(), new_name.clone())]),
            FileOp::RenameMany { items } => self.rename(items),
            FileOp::NewFolder { parent, name } => self.make(parent, name, None),
            FileOp::NewFile { parent, name } => {
                let stage = stage_dir(&self.shell.remotes)?;
                let _guard = StageGuard(Some(stage.clone()));
                let empty = stage.join("new");
                std::fs::File::create(&empty)?;
                self.make(parent, name, Some(empty))
            }
        }
    }

    /// Changes the zip `place` is in as `plan` says, with the progress of this operation.
    fn change(
        &mut self,
        place: &ArchivePath,
        plan: &mut dyn FnMut(&ArchiveTree) -> Result<Vec<ZipChange>, TakeError>,
    ) -> Result<ChangeSummary, ShellError> {
        let file = place.file().to_path_buf();
        let known = self
            .states
            .iter()
            .position(|state| same_file(&state.archive, &file));
        let expected = match (known, self.expected) {
            (_, None) => None,
            (Some(at), Some(_)) => Some(self.states[at].after),
            (None, Some(states)) => {
                let state = State::of(&file, states).ok_or_else(|| changed_since(&file))?;
                Some(state.after)
            }
        };
        let meter = Meter::new(self.progress);
        let report = |now| meter.report(now);
        let job = Job {
            cancel: &self.progress.cancel,
            progress: &report,
            ask: true,
            workers: 1,
        };
        let checked = &mut |tree: &ArchiveTree| {
            if expected.is_some_and(|expected| expected != tree.stamp()) {
                return Err(changed_since(&file));
            }
            plan(tree)
        };
        let made = self.shell.archives()?.change(place, checked, &job)?;
        match known {
            Some(at) => self.states[at].after = made.after,
            None => self.states.push(State {
                archive: file,
                before: made.before,
                after: made.after,
            }),
        }
        Ok(made.summary)
    }

    /// A settled copy or move into the folder `dest` of a zip.
    fn put_in(&mut self, op: &SettledOp, dest: &ArchivePath) -> Result<OpOutcome, ShellError> {
        let is_move = op.is_move();
        let inside = |item: &Placed| {
            let from = place_of(&item.source)?;
            let own = is_move && !from.is_nested() && same_file(from.file(), dest.file());
            own.then(|| from.inner().to_owned())
        };
        let outside: Vec<&Path> = op
            .items
            .iter()
            .filter(|item| inside(item).is_none())
            .map(|item| item.source.as_path())
            .collect();
        // Kept until the zip has them.
        let staged = self.stage(&outside)?;
        let mut copies = staged.paths.iter();
        let mut incoming = Vec::with_capacity(op.items.len());
        for item in &op.items {
            let name = match place_of(&item.source) {
                Some(place) => place.name(),
                None => item
                    .source
                    .file_name()
                    .map_or_default(|name| name.to_string_lossy().into_owned()),
            };
            let (from, is_dir) = if let Some(from) = inside(item) {
                (Source::Inside(from), false)
            } else {
                let Some(copy) = copies.next() else {
                    continue;
                };
                (Source::Disk(copy.clone()), copy.is_dir())
            };
            incoming.push(Incoming {
                item,
                from,
                name,
                is_dir,
            });
        }
        let mut plan = Plan::default();
        let summary = self.change(dest, &mut |tree| Ok(plan.work_out(tree, op, &incoming)))?;
        drop(staged.folder);
        self.failed.append(&mut plan.failed);
        self.lost |= plan.replaces;
        self.landed(op, &incoming, &plan.put, &staged.partly, &summary)
    }

    /// The zip has the items `put` (numbers in `incoming`, and where each is now). The originals of
    /// a move go.
    fn landed(
        &mut self,
        op: &SettledOp,
        incoming: &[Incoming<'_>],
        put: &[(usize, PathBuf)],
        partly: &HashSet<PathBuf>,
        summary: &ChangeSummary,
    ) -> Result<OpOutcome, ShellError> {
        let failed = self.failed.len();
        let unread = summary.skipped.iter().filter_map(|path| unread(path));
        self.failed.extend(unread);
        if !op.is_move() {
            self.created.extend(put.iter().map(|(_, now)| now.clone()));
            return Ok(OpOutcome::Done);
        }
        // Until the originals are gone, they and the items in the zip have no one undo.
        let mut lost = std::mem::replace(&mut self.lost, true);
        let mut originals = Vec::new();
        let mut packed = Vec::new();
        for (n, now) in put {
            let Incoming { item, from, .. } = &incoming[*n];
            if let Source::Disk(copy) = from {
                // Links, and what couldn't be read: not in the zip, so the original stays.
                let left = summary.skipped.iter().any(|path| path.starts_with(copy));
                if left || partly.contains(&item.source) {
                    if !self.failed.iter().any(|f| f.path.starts_with(copy)) {
                        self.failed.push(kept_for_links(&item.source));
                    }
                    continue;
                }
                if let Some(url) = remote(&item.source) {
                    lost = true;
                    self.shell.remotes.delete(&url, &NoProgress)?;
                    continue;
                }
                if in_archive(&item.source) {
                    packed.push(item.source.clone());
                } else if crate::explorer::in_drop_folder(&item.source) {
                    // Arke's own copy of what another program or the clipboard gave it.
                    remove_tree(&item.source);
                    self.created.push(now.clone());
                    continue;
                } else {
                    originals.push(item.source.clone());
                }
            }
            self.moved.extend(put_back(item, now));
        }
        if !originals.is_empty() {
            // Into the Recycle Bin, as when they go to a server.
            let delete = FileOp::Delete {
                paths: originals,
                recycle: true,
            };
            match self.shell.inner.file_op(&delete, self.owner) {
                Ok(OpOutcome::Done) => {}
                Err(ShellError::Items { failed }) => self.failed.extend(failed),
                ended => return ended,
            }
        }
        self.delete_packed(&packed, &op.emptied, true)?;
        self.lost = lost || self.failed.len() > failed;
        let on_disk = |folder: &&PathBuf| !in_archive(folder) && remote(folder).is_none();
        for folder in op.emptied.iter().filter(on_disk) {
            // Only goes when nothing is left in it.
            let _ = std::fs::remove_dir(folder);
        }
        Ok(OpOutcome::Done)
    }

    /// A settled copy or move of items in archives, and others, to somewhere else. Those in
    /// archives go straight to where they were settled, and through a staging folder to a server;
    /// the others as ever.
    fn take_out(&mut self, op: &SettledOp) -> Result<OpOutcome, ShellError> {
        let is_move = op.is_move();
        let (packed, rest): (Vec<Placed>, Vec<Placed>) = op
            .items
            .iter()
            .cloned()
            .partition(|item| in_archive(&item.source));
        let (upload, here): (Vec<Placed>, Vec<Placed>) = packed
            .into_iter()
            .partition(|item| remote(&item.folder).is_some());
        self.lost |= !op.replaced.is_empty();
        let mut out = Vec::new();
        let (created, failed) = (&mut self.created, &mut self.failed);
        let done = self
            .shell
            .copy_here(op, &here, self.progress, created, failed)?;
        for (item, target) in done {
            out.push(item.source.clone());
            if is_move {
                self.moved.extend(put_back(&item, &target));
            }
        }
        if !upload.is_empty() {
            out.extend(self.upload(op, upload)?);
        }
        if !rest.is_empty() {
            let part = part(op, rest, is_move);
            let (result, undo) = self.shell.file_op_settled(&part, self.owner, self.progress);
            match undo {
                Some(Undo::Remove(made)) => self.created.extend(made),
                Some(Undo::PutBack(moved)) => self.moved.extend(moved),
                None => self.lost = true,
            }
            match result {
                Ok(OpOutcome::Done) => {}
                Err(ShellError::Items { failed }) => self.failed.extend(failed),
                // Some of it moved and the rest only copied: no one undo for both.
                ended => {
                    self.lost |= is_move;
                    return ended;
                }
            }
        }
        if is_move {
            // Until the archive is rid of them they are copies, which have no one undo with what
            // else moved. One that stays in the archive can't be put back there, either.
            let lost = std::mem::replace(&mut self.lost, true);
            let failed = self.failed.len();
            self.delete_packed(&out, &op.emptied, true)?;
            self.lost = lost || self.failed.len() > failed;
            let gone: HashSet<&str> = self.moved.iter().map(|item| item.now.as_str()).collect();
            self.created.retain(|path| !gone.contains(&*text(path)));
        }
        Ok(OpOutcome::Done)
    }

    /// Copies `items`, which are in archives, to a server. Returns which of them are there.
    fn upload(
        &mut self,
        op: &SettledOp,
        mut items: Vec<Placed>,
    ) -> Result<Vec<PathBuf>, ShellError> {
        let sources: Vec<PathBuf> = items.iter().map(|item| item.source.clone()).collect();
        let paths: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
        // Kept until the server has them.
        let staged = self.stage(&paths)?;
        for (item, copy) in items.iter_mut().zip(&staged.paths) {
            item.source.clone_from(copy);
        }
        // A server has nothing to undo with.
        self.lost = true;
        let part = part(op, items, false);
        match self.shell.transfer(&part, self.owner, self.progress) {
            Ok(()) => Ok(sources),
            Err(ShellError::Items { failed }) => {
                // Which ones is told by where they were to go: none is deleted then.
                self.failed.extend(failed);
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

    /// Deletes items of archives, each archive in one go. Items that are gone already are fine.
    fn delete(&mut self, paths: &[PathBuf], recycle: bool) -> Result<OpOutcome, ShellError> {
        let (packed, rest): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.iter().cloned().partition(|path| in_archive(path));
        self.lost = true;
        self.delete_packed(&packed, &[], false)?;
        if rest.is_empty() {
            return Ok(OpOutcome::Done);
        }
        let rest = FileOp::Delete {
            paths: rest,
            recycle,
        };
        self.shell
            .file_op_tracked(&rest, self.owner, self.progress)
            .0
    }

    /// Deletes `paths`, places in archives, and those of the folders `emptied` nothing is left in.
    /// `copied`: they were copied out before, which leaves out links: a folder that may have one
    /// stays, and is reported.
    fn delete_packed(
        &mut self,
        paths: &[PathBuf],
        emptied: &[PathBuf],
        copied: bool,
    ) -> Result<(), ShellError> {
        let mut places: Vec<(&PathBuf, ArchivePath)> = paths
            .iter()
            .filter_map(|path| Some((path, place_of(path)?)))
            .collect();
        while let Some((_, first)) = places.first() {
            let archive = first.clone();
            let (these, others): (Vec<_>, Vec<_>) = places
                .into_iter()
                .partition(|(_, place)| same_file(place.file(), archive.file()));
            places = others;
            let mut kept = Vec::new();
            self.change(&archive, &mut |tree| {
                kept.clear();
                let left_out = tree.left_out();
                let links = copied && left_out.links + left_out.unsafe_names > 0;
                let mut gone: HashSet<String> = HashSet::new();
                let mut changes = Vec::new();
                for (path, place) in &these {
                    let Some(item) = tree.find(place.inner()) else {
                        continue;
                    };
                    if links && tree.node(item).is_dir {
                        kept.push(kept_for_links(path));
                        continue;
                    }
                    gone.insert(tree.path(item));
                }
                // One in a folder that goes, goes with it.
                let mut tops: Vec<&String> = gone
                    .iter()
                    .filter(|path| !has_ancestor(path, &gone))
                    .collect();
                tops.sort_unstable();
                changes.extend(
                    tops.into_iter()
                        .map(|path| ZipChange::Delete { path: path.clone() }),
                );
                changes.extend(empty_folders(tree, &archive, emptied, &gone));
                Ok(changes)
            })?;
            self.failed.append(&mut kept);
        }
        Ok(())
    }

    /// Renames items, each in its folder.
    fn rename(&mut self, items: &[(PathBuf, String)]) -> Result<OpOutcome, ShellError> {
        let Some(dest) = items.first().and_then(|(path, _)| path.parent()) else {
            return Ok(OpOutcome::Done);
        };
        let mut left: Vec<Placed> = items
            .iter()
            .filter_map(|(path, name)| {
                Some(Placed {
                    source: path.clone(),
                    folder: path.parent()?.to_path_buf(),
                    landing: Landing::Renamed(name.clone()),
                })
            })
            .collect();
        // Of a folder and something in it only the first rename could be found again.
        let all: HashSet<String> = items.iter().map(|(path, _)| text(path)).collect();
        let inside = |path: &PathBuf| {
            let mut above = path.ancestors().skip(1);
            above.any(|folder| all.contains(&text(folder)))
        };
        self.lost |= items.iter().any(|(path, _)| inside(path));
        let op = FileOp::Move {
            sources: Vec::new(),
            dest: dest.to_path_buf(),
        };
        while let Some(place) = left.first().and_then(|item| place_of(&item.source)) {
            let (these, others): (Vec<Placed>, Vec<Placed>) = left.into_iter().partition(|i| {
                place_of(&i.source).is_some_and(|p| same_file(p.file(), place.file()))
            });
            left = others;
            let op = SettledOp {
                items: these,
                ..SettledOp::plain(op.clone())
            };
            self.put_in(&op, &place)?;
        }
        Ok(OpOutcome::Done)
    }

    /// Makes `name` in the folder `parent` of a zip: a folder, or a file like `file`.
    fn make(
        &mut self,
        parent: &Path,
        name: &str,
        file: Option<PathBuf>,
    ) -> Result<OpOutcome, ShellError> {
        let place = place_of(parent).ok_or(ShellError::NotInArchive)?;
        let to = joined(place.inner(), name);
        let change = match file {
            Some(from) => ZipChange::Add {
                from,
                to,
                clash: Clash::Fail,
            },
            None => ZipChange::NewFolder { path: to },
        };
        self.change(&place, &mut |_| Ok(vec![change.clone()]))?;
        self.created.push(parent.join(name));
        Ok(OpOutcome::Done)
    }

    /// `sources` as files on the disk, which a zip can be given: what isn't there is brought to a
    /// staging folder, each in one of its own, so none loses its name.
    fn stage(&self, sources: &[&Path]) -> Result<Brought, ShellError> {
        let mut brought = Brought::default();
        let mut packed = Vec::new();
        for (n, source) in sources.iter().enumerate() {
            let (place, url) = (place_of(source), remote(source));
            if place.is_none() && url.is_none() {
                brought.paths.push(source.to_path_buf());
                continue;
            }
            let known = brought.folder.as_ref().and_then(|guard| guard.0.clone());
            let stage = if let Some(stage) = known {
                stage
            } else {
                let stage = stage_dir(&self.shell.remotes)?;
                brought.folder = Some(StageGuard(Some(stage.clone())));
                stage
            };
            let own = stage.join(n.to_string());
            std::fs::create_dir(&own)?;
            if let Some(place) = place {
                let to = own.join(local_name(&place.name()));
                brought.paths.push(to.clone());
                packed.push((place, to));
            } else if let Some(url) = url {
                let sink = Sink(self.progress);
                let entry = self.shell.remotes.stat(&url)?;
                if !entry.is_dir_like() {
                    sink.add_total(entry.size);
                }
                let to = own.join(local_name(&entry.name));
                if !download_tree(&self.shell.remotes, &url, &entry, &to, &sink)? {
                    brought.partly.insert(source.to_path_buf());
                }
                brought.paths.push(to);
            }
        }
        self.shell.take(&packed, self.progress)?;
        Ok(brought)
    }
}

/// Items for a zip, all of them on the disk ([`Work::stage`]).
#[derive(Default)]
struct Brought {
    paths: Vec<PathBuf>,
    /// The sources that aren't all there: a link was left out.
    partly: HashSet<PathBuf>,
    folder: Option<StageGuard>,
}

/// `op` for some of its items, or (not `moves`) a copy of them.
fn part(op: &SettledOp, items: Vec<Placed>, moves: bool) -> SettledOp {
    let sources = items.iter().map(|item| item.source.clone()).collect();
    let dest = match &op.op {
        FileOp::Copy { dest, .. } | FileOp::Move { dest, .. } => dest.clone(),
        _ => PathBuf::new(),
    };
    SettledOp {
        op: if moves {
            FileOp::Move { sources, dest }
        } else {
            FileOp::Copy { sources, dest }
        },
        // The system hears of no place in an archive.
        emptied: op
            .emptied
            .iter()
            .filter(|folder| !in_archive(folder))
            .cloned()
            .collect(),
        ..op.with_items(items)
    }
}

/// Why `path` isn't in the zip it was to go into: it couldn't be read. `None` for a link, which no
/// copy of Arke's own takes along.
fn unread(path: &Path) -> Option<ItemFailure> {
    let error = match std::fs::symlink_metadata(path) {
        Ok(found) if found.is_symlink() => return None,
        Ok(found) if found.is_dir() => std::fs::read_dir(path).err(),
        Ok(_) => std::fs::File::open(path).err(),
        Err(error) => Some(error),
    };
    // Read by now, it was in use then.
    let reason = error
        .as_ref()
        .map_or(FailReason::InUse, arke_core::failure::from_io);
    let detail = error.map_or_default(|error| error.to_string());
    Some(ItemFailure::new(path.to_path_buf(), reason, detail))
}

fn remove_tree(path: &Path) {
    let removed = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if let Err(error) = removed {
        log::info!("a temporary file that is in a zip now stays: {error}");
    }
}

/// Whether a folder `path` is in is one of `items`.
fn has_ancestor(path: &str, items: &HashSet<String>) -> bool {
    path.match_indices('/')
        .any(|(at, _)| items.contains(&path[..at]))
}

/// Takes away those of the folders `emptied` that are in the zip `archive` and have nothing left
/// in them once the items `gone` aren't there any more. (The innermost come first.)
fn empty_folders(
    tree: &ArchiveTree,
    archive: &ArchivePath,
    emptied: &[PathBuf],
    gone: &HashSet<String>,
) -> Vec<ZipChange> {
    let mut left: HashSet<String> = gone.clone();
    let mut changes = Vec::new();
    for folder in emptied {
        let place = place_of(folder).filter(|place| same_file(place.file(), archive.file()));
        let Some(id) = place.and_then(|place| tree.find(place.inner())) else {
            continue;
        };
        let path = tree.path(id);
        if path.is_empty()
            || !tree
                .children(id)
                .all(|item| left.contains(&tree.path(item)))
        {
            continue;
        }
        left.insert(path.clone());
        changes.push(ZipChange::Delete { path });
    }
    changes
}

/// What a copy or move does to a zip, worked out on what is in it.
#[derive(Default)]
struct Plan {
    /// The items that go in: their numbers, and where each will be.
    put: Vec<(usize, PathBuf)>,
    /// Those whose place is taken.
    failed: Vec<ItemFailure>,
    /// Something in the zip is replaced.
    replaces: bool,
}

impl Plan {
    /// Begins anew each time: the zip may have been changed by another program since the last.
    fn work_out(
        &mut self,
        tree: &ArchiveTree,
        op: &SettledOp,
        incoming: &[Incoming<'_>],
    ) -> Vec<ZipChange> {
        *self = Self::default();
        let leaving: HashSet<String> = incoming
            .iter()
            .filter_map(|item| match &item.from {
                Source::Inside(from) => Some(fold(from)),
                Source::Disk(_) => None,
            })
            .collect();
        let mut given: HashSet<String> = HashSet::new();
        // The names in the folders that get a copy of something in them.
        let mut names: HashMap<String, HashSet<String>> = HashMap::new();
        let mut adds = Vec::new();
        let mut moves: Vec<(String, String, Clash)> = Vec::new();
        for (n, coming) in incoming.iter().enumerate() {
            let item = coming.item;
            let Some(folder) = place_of(&item.folder) else {
                continue;
            };
            let name = match &item.landing {
                Landing::Renamed(name) => name.clone(),
                Landing::Free | Landing::Replaces => coming.name.clone(),
                Landing::Duplicate => {
                    let taken = names
                        .entry(fold(folder.inner()))
                        .or_insert_with(|| names_in(tree, folder.inner(), &given));
                    let name = free_name(&coming.name, coming.is_dir, taken);
                    taken.insert(name.to_lowercase());
                    name
                }
            };
            let target = item.folder.join(&name);
            let to = joined(folder.inner(), &name);
            let there = tree
                .find(&to)
                .filter(|id| !leaving.contains(&fold(&tree.path(*id))));
            let agreed = item.landing == Landing::Replaces;
            let replaced: &[Seen] = if agreed { &op.replaced } else { &[] };
            let found = there.map(|id| found(tree, id));
            let free = SettledOp::may_write(replaced, None, &target, found.as_ref())
                || found.is_some_and(|now| replaced.iter().any(|seen| undated(seen, &target, now)));
            if !free || !given.insert(fold(&to)) {
                let taken = ItemFailure::new(target, FailReason::NameTaken, String::new());
                self.failed.push(taken);
                continue;
            }
            self.replaces |= there.is_some();
            let clash = if there.is_some() {
                Clash::Replace
            } else {
                Clash::Fail
            };
            match &coming.from {
                Source::Inside(from) => moves.push((from.clone(), to, clash)),
                Source::Disk(from) => adds.push(ZipChange::Add {
                    from: from.clone(),
                    to,
                    clash,
                }),
            }
            self.put.push((n, target));
        }
        let gone: HashSet<String> = moves.iter().map(|(from, ..)| from.clone()).collect();
        let mut changes = moves_inside(tree, moves);
        changes.append(&mut adds);
        let dest = incoming.first().and_then(|i| place_of(&i.item.folder));
        if let Some(dest) = dest {
            changes.extend(empty_folders(tree, &dest, &op.emptied, &gone));
        }
        changes
    }
}

/// Whether the user chose to replace the file `now` at `target`, which has no date, as some
/// programs zip files: without one nothing on a disk is replaced ([`Seen::is`]), but here a size
/// that is still the same has to do. The zip itself is the one this was worked out on.
fn undated(seen: &Seen, target: &Path, now: Found) -> bool {
    seen.is_undated(&now) && arke_core::path::key(&seen.path) == arke_core::path::key(target)
}

/// The names in the folder `folder` of a zip, lowercased, with those `given` away in it.
fn names_in(tree: &ArchiveTree, folder: &str, given: &HashSet<String>) -> HashSet<String> {
    let listed = tree.find(folder).map(|id| {
        let names = tree.children(id).map(|item| tree.node(item).name);
        names.map(str::to_lowercase).collect::<HashSet<String>>()
    });
    let mut names = listed.unwrap_or_default();
    let folder = fold(folder);
    let given = given.iter().filter(|path| folder_of(path) == folder);
    names.extend(given.map(|path| path[folder.len()..].trim_start_matches('/').to_lowercase()));
    names
}

/// What is at `id`, as a file a copy would write over.
fn found(tree: &ArchiveTree, id: NodeId) -> Found {
    let node = tree.node(id);
    Found {
        is_dir: node.is_dir,
        size: node.size,
        modified: node.modified,
    }
}

/// The changes that give items of a zip other places. Where one takes the place another leaves (two
/// that swap their names), all of them go out of the way first.
fn moves_inside(tree: &ArchiveTree, mut moves: Vec<(String, String, Clash)>) -> Vec<ZipChange> {
    // What is in a folder before the folder, whose name is in its path.
    moves.sort_by_key(|(from, ..)| std::cmp::Reverse(from.matches('/').count()));
    let leaving: HashSet<String> = moves.iter().map(|(from, ..)| fold(from)).collect();
    let crossed = moves
        .iter()
        .any(|(from, to, _)| fold(from) != fold(to) && leaving.contains(&fold(to)));
    let step = |from: String, to: String, clash: Clash| ZipChange::Move { from, to, clash };
    if !crossed {
        return moves
            .into_iter()
            .map(|(from, to, clash)| step(from, to, clash))
            .collect();
    }
    let aside = |from: &str, n: usize| {
        let mut name = format!("{from}.arke-{n}");
        while tree.find(&name).is_some() {
            name.push('_');
        }
        name
    };
    let mut changes = Vec::with_capacity(moves.len() * 2);
    let mut last = Vec::with_capacity(moves.len());
    for (n, (from, to, clash)) in moves.into_iter().enumerate() {
        let between = aside(&from, n);
        changes.push(step(from, between.clone(), Clash::Fail));
        last.push(step(between, to, clash));
    }
    changes.append(&mut last);
    changes
}
