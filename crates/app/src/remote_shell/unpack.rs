// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What comes out of archives, in the shell layer ([`RemoteShell`]), with
//! [`arke_core::archive_service`] for what servers have a connection for. The file operations are
//! in `archive_ops`.
//!
//! - Copying out takes all the items in one pass over each archive, straight to where they go,
//!   with the copy's own progress, pause and cancel. Names that are taken there were settled
//!   before, as for any copy; a file that is replaced is, once the new one is complete.
//! - What reads only files on the disk (a program, the PDF renderer, a video) gets a copy in the
//!   cache that downloads from servers have. Changes to it go nowhere.
//! - Other programs get virtual files ([`super::RemoteItems`]). A zip's are read as the program
//!   reads them; any other archive is decoded once for all of them, in the background
//!   (`unpacking`).

use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use arke_core::archive::{ArchiveError, ExtractProgress};
use arke_core::archive_path::{ArchivePath, in_archive};
use arke_core::archive_service::{ArchiveConfig, Archives, Job, Question, TakeError};
use arke_core::failure::FailReason;
use arke_core::site::{Site, off_disk, site_of};
use arke_remote::hub::local_name;
use arke_remote::{RemoteError, Remotes};
use parking_lot::Mutex;

use super::{RemoteShell, StageGuard, all_on_disk, on_disk, stage_dir};
use crate::archive_password::PasswordQuestion;
use crate::explorer::elevate::no_room;
use crate::shell::{
    FileOp, ItemFailure, Landing, OpOutcome, OpProgress, Placed, Seen, SettledOp, Shell,
    ShellError, WindowRef,
};

/// How long the list of an archive's contents is kept after it was last asked for.
const KEEP_TREES: Duration = Duration::from_mins(10);

/// The archives open as folders, for the app: their files taken out go where downloads go, and
/// passwords are asked for in the window used last.
pub(crate) fn start(shell: Arc<dyn Shell>, remotes: &Remotes, cx: &gpui::App) -> Arc<Archives> {
    let ansi = Arc::clone(&shell);
    let archives = Archives::new(ArchiveConfig {
        cache_dir: remotes.cache_dir().to_path_buf(),
        decode_legacy: Box::new(move |bytes: &[u8]| ansi.decode_ansi(bytes)),
        local_time: Box::new(move |time| shell.local_parts(time)),
        keep_for: KEEP_TREES,
    });
    let (ask, questions) = flume::unbounded::<PasswordQuestion>();
    archives.set_ask(Box::new(move |question: &Question<'_>| {
        wait_for_password(&ask, question)
    }));
    cx.spawn(async move |cx| {
        while let Ok(question) = questions.recv_async().await {
            cx.update(|cx| {
                // Without a window nobody can answer, and dropping the question says so.
                let Some(window) = crate::app_windows::last_window(cx) else {
                    return;
                };
                let _ = window.update(cx, |workspace, window, cx| {
                    workspace.answer_password(question, window, cx);
                });
            });
        }
    })
    .detach();
    archives
}

/// Hands `question` to the window and waits for the answer, until it isn't wanted any more.
fn wait_for_password(
    ask: &flume::Sender<PasswordQuestion>,
    question: &Question<'_>,
) -> Option<String> {
    /// How often a question nobody answers looks whether it is still wanted.
    const LOOK: Duration = Duration::from_millis(100);
    let (reply, answer) = flume::bounded(1);
    // Dropped with this function: the dialog goes then.
    let (_here, waiting) = flume::bounded::<()>(1);
    let name = place_of(question.archive).map_or_else(
        || {
            let name = question.archive.file_name();
            name.map_or_default(|name| name.to_string_lossy().into_owned())
        },
        |place| place.name(),
    );
    ask.send(PasswordQuestion {
        name,
        wrong: question.wrong,
        reply,
        waiting,
    })
    .ok()?;
    loop {
        match answer.recv_timeout(LOOK) {
            Ok(password) => return password,
            Err(flume::RecvTimeoutError::Timeout) if !(question.gone)() => {}
            Err(_) => return None,
        }
    }
}

/// The place in an archive `path` is, if it is one.
pub(super) fn place_of(path: &Path) -> Option<ArchivePath> {
    match site_of(path) {
        Site::Archive(place) => Some(place),
        Site::Disk | Site::Server(_) | Site::Unknown => None,
    }
}

/// What reading for another program says when an archive doesn't give it.
pub(super) fn as_remote(error: TakeError) -> RemoteError {
    match error {
        TakeError::Cancelled => RemoteError::Cancelled,
        error @ TakeError::Failed(_) => RemoteError::Local(error.into()),
    }
}

/// Adds what is reported of one unpacking to the explorer's progress, which may count other items
/// too, and holds the unpacking while that is paused.
pub(super) struct Meter<'a> {
    to: &'a OpProgress,
    /// What was last reported, and when a file was last finished (or the first report came), for
    /// the time per file in the operation's summary line.
    last: Mutex<(ExtractProgress, Option<std::time::Instant>)>,
}

impl<'a> Meter<'a> {
    pub(super) fn new(to: &'a OpProgress) -> Self {
        // Counts bytes from here on, on top of any total the operation has already.
        to.grow_work_total(0, true);
        to.log.ran("archive");
        Self {
            to,
            last: Mutex::new((ExtractProgress::default(), None)),
        }
    }

    pub(super) fn report(&self, now: ExtractProgress) {
        let before = {
            let mut last = self.last.lock();
            let before = std::mem::replace(&mut last.0, now);
            // Several threads may finish files between two reports, and the archive is read
            // before the first: the time per file is the time between files finished (the first
            // report starts the clock), shared by those that finished together.
            let finished = now.files.saturating_sub(before.files);
            if finished > 0 || last.1.is_none() {
                let at = std::time::Instant::now();
                let from = last.1.replace(at);
                if let Some(from) = from.filter(|_| finished > 0) {
                    let each = at.saturating_duration_since(from)
                        / u32::try_from(finished).unwrap_or(u32::MAX);
                    for _ in 0..finished {
                        self.to.log.files.record(each);
                    }
                }
            }
            drop(last);
            before
        };
        let add = |to: &AtomicU64, now: u64, before: u64| {
            to.fetch_add(now.saturating_sub(before), Ordering::Relaxed);
        };
        let to = self.to;
        to.grow_work_total(now.total.saturating_sub(before.total), true);
        add(&to.bytes_total, now.total, before.total);
        to.add_work_done(now.done.saturating_sub(before.done));
        add(&to.bytes, now.done, before.done);
        add(&to.done, now.files, before.files);
        to.wait_if_paused();
    }
}

/// Copies of some items in a folder of their own, which goes with this.
pub(crate) struct Staged {
    pub(crate) paths: Vec<PathBuf>,
    folder: Option<StageGuard>,
}

impl Staged {
    /// Items that are on the disk already.
    pub(crate) const fn none_needed(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            folder: None,
        }
    }

    /// The copies stay when this goes; a later start of Arke deletes them.
    pub(super) fn keep(mut self) -> Vec<PathBuf> {
        if let Some(folder) = &mut self.folder {
            folder.keep();
        }
        self.paths
    }
}

impl RemoteShell {
    /// With the archives whose items may be taken out. Without them every place in an archive says
    /// it isn't available.
    #[must_use]
    pub(crate) fn with_archives(mut self, archives: Arc<Archives>) -> Self {
        self.archives = Some(archives);
        self
    }

    pub(super) fn archives(&self) -> Result<&Arc<Archives>, ShellError> {
        self.archives.as_ref().ok_or(ShellError::NotInArchive)
    }

    /// `path` as one the system can be given: itself, or the copy of a file in an archive. `ask`:
    /// the user may be asked for its password.
    pub(super) fn local<'p>(&self, path: &'p Path, ask: bool) -> Result<Cow<'p, Path>, ShellError> {
        if !in_archive(path) {
            return on_disk(path).map(|()| Cow::Borrowed(path));
        }
        let progress = OpProgress::default();
        let copy = self.locals(&[path.to_path_buf()], ask, &progress)?.pop();
        copy.map(Cow::Owned).ok_or(ShellError::NotInArchive)
    }

    /// [`Self::local`] for several files, in one pass over each archive.
    pub(super) fn locals(
        &self,
        paths: &[PathBuf],
        ask: bool,
        progress: &OpProgress,
    ) -> Result<Vec<PathBuf>, ShellError> {
        let places: Vec<ArchivePath> = paths.iter().filter_map(|path| place_of(path)).collect();
        if places.is_empty() {
            return all_on_disk(paths).map(|()| paths.to_vec());
        }
        let archives = self.archives()?;
        let meter = Meter::new(progress);
        let report = |now| meter.report(now);
        let job = Job {
            cancel: &progress.cancel,
            progress: &report,
            ask,
            workers: 1,
        };
        let mut copies = archives.copies_of(&places, &job)?.into_iter();
        paths
            .iter()
            .map(|path| match site_of(path) {
                Site::Archive(_) => copies.next().ok_or(ShellError::NotInArchive),
                _ => on_disk(path).map(|()| path.clone()),
            })
            .collect()
    }

    /// Copies of `paths`, folders with everything in them, side by side in a new staging folder;
    /// what isn't in an archive stays where it is.
    pub(super) fn staged(
        &self,
        paths: &[PathBuf],
        progress: &OpProgress,
    ) -> Result<Staged, ShellError> {
        if !paths.iter().any(|path| in_archive(path)) {
            return Ok(Staged::none_needed(paths.to_vec()));
        }
        let folder = stage_dir(&self.remotes)?;
        let guard = StageGuard(Some(folder.clone()));
        let mut taken = HashSet::new();
        let mut wanted = Vec::new();
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            let Some(place) = place_of(path) else {
                out.push(path.clone());
                continue;
            };
            // As Windows can have it.
            let name = super::free_name(&local_name(&place.name()), false, &taken);
            taken.insert(name.to_lowercase());
            let to = folder.join(name);
            out.push(to.clone());
            wanted.push((place, to));
        }
        self.take(&wanted, progress)?;
        Ok(Staged {
            paths: out,
            folder: Some(guard),
        })
    }

    /// The refusal, when the folders `items` go to keep the user from making them there and an
    /// administrator could: known before anything is taken out.
    fn refused_there(&self, items: &[Placed]) -> Result<(), ShellError> {
        let mut folders: Vec<(&Path, bool, bool)> = Vec::new();
        for item in items {
            let Some(place) = place_of(&item.source) else {
                continue;
            };
            let is_folder = self.archives()?.is_folder(&place);
            let (file, folder) = (is_folder == Some(false), is_folder == Some(true));
            match folders.iter_mut().find(|(at, ..)| *at == item.folder) {
                Some((_, files, dirs)) => {
                    *files |= file;
                    *dirs |= folder;
                }
                None => folders.push((&item.folder, file, folder)),
            }
        }
        for (folder, files, dirs) in folders {
            if (files || dirs)
                && self.inner.can_elevate(&[folder.to_path_buf()])
                && let Some(error) = self.inner.refuses_new(folder, files, dirs)
            {
                return Err(ShellError::Io(error));
            }
        }
        Ok(())
    }

    /// Why `items` couldn't leave their archives once they are in place: asked before a move
    /// asks for permission, so it doesn't end as a copy.
    fn gives_up(&self, items: &[Placed]) -> Result<(), ShellError> {
        let mut known: Vec<PathBuf> = Vec::new();
        for place in items.iter().filter_map(|item| place_of(&item.source)) {
            let file = place.file();
            if known.iter().any(|known| known == file) {
                continue;
            }
            self.archives()?.can_change(&place)?;
            // A changed zip is written beside the old one first.
            if let Some(folder) = file.parent()
                && let Some(source) = self.inner.refuses_new(folder, true, false)
            {
                let path = folder.to_path_buf();
                return Err(TakeError::from(ArchiveError::Create { path, source }).into());
            }
            known.push(file.to_path_buf());
        }
        Ok(())
    }

    /// A copy or move out of archives to a folder only administrators may change: the items are
    /// taken out as the user, into a staging folder, and only copied from there as administrator,
    /// who never reads or writes an archive. Each is in a folder of its own there, so it keeps its
    /// name. A move then deletes from the archives, as the user, what really got there.
    pub(super) fn copy_out_as_admin(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        let (FileOp::Copy { dest, .. } | FileOp::Move { dest, .. }) = &op.op else {
            return Err(ShellError::NotInArchive);
        };
        if op.is_move() {
            // Other items would have to be moved as administrator.
            if !op.items.iter().all(|item| in_archive(&item.source)) {
                return Err(ShellError::NotInArchive);
            }
            self.gives_up(&op.items)?;
        }
        let folder = stage_dir(&self.remotes)?;
        let _guard = StageGuard(Some(folder.clone()));
        let mut wanted = Vec::new();
        let mut items = op.items.clone();
        for (n, item) in items.iter_mut().enumerate() {
            if off_disk(&item.folder) {
                return Err(ShellError::NotInArchive);
            }
            let Some(place) = place_of(&item.source) else {
                on_disk(&item.source)?;
                continue;
            };
            let own = folder.join(n.to_string());
            std::fs::create_dir(&own)?;
            item.source = own.join(local_name(&place.name()));
            wanted.push((place, item.source.clone()));
        }
        match self.take(&wanted, progress) {
            Err(error) if error.is_cancelled() => return Ok(OpOutcome::Cancelled),
            Err(ShellError::Taken(TakeError::Failed(error)))
                if error
                    .system_error()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull) =>
            {
                return Err(ShellError::Io(no_room(&folder)));
            }
            result => result?,
        }
        // The copy reports its own progress, and counts what it copies.
        progress.reset_work();
        progress.done.store(0, Ordering::Relaxed);
        let staged = SettledOp {
            op: FileOp::Copy {
                sources: items.iter().map(|item| item.source.clone()).collect(),
                dest: dest.clone(),
            },
            // Folders in an archive, which the administrator's step hears nothing of.
            emptied: Vec::new(),
            ..op.with_items(items)
        };
        let mut result = self.inner.file_op_elevated(&staged, owner, progress);
        if let Err(ShellError::Items { failed } | ShellError::Stopped { failed, .. }) = &mut result
        {
            // Told of by where they are in the archive.
            for failure in failed {
                let at = staged
                    .items
                    .iter()
                    .position(|item| failure.path.starts_with(&item.source));
                if let Some(at) = at
                    && let Ok(rest) = failure.path.strip_prefix(&staged.items[at].source)
                {
                    let source = &op.items[at].source;
                    failure.path = if rest.as_os_str().is_empty() {
                        source.clone()
                    } else {
                        source.join(rest)
                    };
                }
            }
        }
        if !op.is_move() {
            return result;
        }
        // After a cancel or a stop halfway nothing leaves: what didn't get its turn can't be told
        // from a file that was at its place before.
        let failed: &[ItemFailure] = match &result {
            Ok(OpOutcome::Done) => &[],
            Err(ShellError::Items { failed }) => failed,
            _ => return result,
        };
        let gone = got_there(&op.items, &staged.items, failed);
        self.leave_archives(&gone, &op.emptied, owner, progress, result)
    }

    /// Takes `items` out, each to its path; the user may be asked for passwords.
    pub(super) fn take(
        &self,
        items: &[(ArchivePath, PathBuf)],
        progress: &OpProgress,
    ) -> Result<(), ShellError> {
        let Some((place, to)) = items.first() else {
            return Ok(());
        };
        let archives = self.archives()?;
        let meter = Meter::new(progress);
        let report = |now| meter.report(now);
        // Several threads only between solid-state drives, as for extracting. They are all on the
        // same ones, or nearly always.
        let solid = self.inner.solid_state(place.file())
            && to.parent().is_some_and(|to| self.inner.solid_state(to));
        let workers = if solid {
            std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
        } else {
            1
        };
        let job = Job {
            cancel: &progress.cancel,
            progress: &report,
            ask: true,
            workers,
        };
        archives.take_out(items, &|_| {}, &job)?;
        Ok(())
    }

    /// Takes `items` of `op` out to folders on this PC, each to where it was settled. One whose
    /// place was taken since goes to `failed`; `created` gets the others, also when it stops
    /// halfway. Returns those that are out, and where.
    pub(super) fn copy_here(
        &self,
        op: &SettledOp,
        items: &[Placed],
        progress: &OpProgress,
        created: &mut Vec<PathBuf>,
        failed: &mut Vec<ItemFailure>,
    ) -> Result<Vec<(Placed, PathBuf)>, ShellError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // A move with other items in it can't go on as administrator: they would have to be
        // moved so.
        if (!op.is_move() || op.items.iter().all(|item| in_archive(&item.source)))
            && let Err(refused) = self.refused_there(items)
        {
            if op.is_move() {
                self.gives_up(items)?;
            }
            return Err(refused);
        }
        let mut wanted = Vec::with_capacity(items.len());
        let mut out = Vec::with_capacity(items.len());
        // Files that replace one: complete beside it first.
        let mut swaps: Vec<(PathBuf, PathBuf)> = Vec::new();
        for item in items {
            let Some(place) = place_of(&item.source) else {
                continue;
            };
            let name = match &item.landing {
                Landing::Renamed(name) => name.clone(),
                Landing::Free | Landing::Replaces | Landing::Duplicate => local_name(&place.name()),
            };
            let target = item.folder.join(name);
            let found = self.found_at(&target);
            let agreed = item.landing == Landing::Replaces;
            let replaced: &[Seen] = if agreed { &op.replaced } else { &[] };
            if !SettledOp::may_write(replaced, None, &target, found.as_ref()) {
                let taken = ItemFailure::new(target, FailReason::NameTaken, String::new());
                failed.push(taken);
                continue;
            }
            out.push((item.clone(), target.clone()));
            if found.is_some() {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let part = format!("arke-new-{}-{n}.tmp", std::process::id());
                let part = item.folder.join(part);
                swaps.push((part.clone(), target));
                wanted.push((place, part));
            } else {
                created.push(target.clone());
                wanted.push((place, target));
            }
        }
        let mut result = self.take(&wanted, progress);
        for (part, target) in swaps {
            let swapped = result.is_ok().then(|| std::fs::rename(&part, &target));
            // Gone already once it has taken the place.
            let _ = std::fs::remove_file(&part);
            if let Some(Err(error)) = swapped {
                result = Err(error.into());
            }
        }
        result.map(|()| out)
    }
}

/// Those of `items` whose staged `copies` are where they were to go, and aren't among `failed`.
/// Looked at, not only taken from what the engine told: what is named here leaves its archive.
fn got_there(items: &[Placed], copies: &[Placed], failed: &[ItemFailure]) -> Vec<PathBuf> {
    let arrived = |(item, copy): &(&Placed, &Placed)| {
        let name = match &copy.landing {
            Landing::Renamed(name) => Some(OsStr::new(name)),
            Landing::Free | Landing::Replaces | Landing::Duplicate => copy.source.file_name(),
        };
        name.is_some_and(|name| {
            let target = copy.folder.join(name);
            let refused =
                |f: &ItemFailure| f.path.starts_with(&item.source) || f.path.starts_with(&target);
            !failed.iter().any(refused) && is_at(&copy.source, &target)
        })
    };
    items
        .iter()
        .zip(copies)
        .filter(arrived)
        .map(|(item, _)| item.source.clone())
        .collect()
}

/// Whether everything of `from` is at `to` too: each folder, and each file with its size and date,
/// which a copy keeps.
fn is_at(from: &Path, to: &Path) -> bool {
    let (Ok(here), Ok(there)) = (
        std::fs::symlink_metadata(from),
        std::fs::symlink_metadata(to),
    ) else {
        return false;
    };
    if here.is_dir() {
        there.is_dir()
            && std::fs::read_dir(from).is_ok_and(|mut items| {
                items.all(|item| {
                    item.is_ok_and(|item| is_at(&item.path(), &to.join(item.file_name())))
                })
            })
    } else {
        there.is_file()
            && here.len() == there.len()
            && here.modified().ok() == there.modified().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The summary line gets the time per file and the path that ran: one record per file
    /// finished, also when several finish between two reports.
    #[test]
    fn the_meter_records_the_time_per_file_for_the_summary() {
        let progress = OpProgress::default();
        let meter = Meter::new(&progress);
        let at = |files, done| ExtractProgress {
            done,
            total: 100,
            files,
        };
        meter.report(at(0, 0));
        meter.report(at(0, 10));
        assert_eq!(progress.log.files.count(), 0, "bytes alone are no file");
        meter.report(at(1, 20));
        meter.report(at(4, 80));
        assert_eq!(progress.log.files.count(), 4);
        assert_eq!(progress.log.paths(), ["archive"]);
        assert_eq!(progress.done.load(Ordering::Relaxed), 4);
    }
}
