// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a pane does with files in archives that something wants on the disk (#515): they are
//! unpacked to the download cache first, all in one pass, and the program gets those copies.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_core::archive_path::{ArchivePath, in_archive};
use arke_core::site::off_disk;
use gpui::{App, Context};

use super::enter::{EnterIn, as_folder, opens_here};
use super::preview::PreviewPane;
use super::{AppEvent, ErrorAction, Explorer, spawn_thread};
use crate::op_center::OpCenter;
use crate::shell::{OpOutcome, OpProgress, Shell, ShellError};

/// An unpacking that takes longer is listed in the operation center, where it can be paused and
/// cancelled.
const SHOW_AFTER: Duration = Duration::from_millis(700);

impl Explorer {
    /// Opens the files `paths`, which are in archives, with their programs. Arke goes into the
    /// archives among them as it does outside of one (`enter.rs`).
    pub(super) fn open_packed(&self, paths: Vec<PathBuf>, cx: &mut App) {
        self.with_copies(
            paths,
            true,
            |shell, copies| {
                // As for any file: what opens with Arke itself isn't handed over (#913).
                if copies.iter().any(|copy| shell.opens_with_arke(copy)) {
                    return Err(ShellError::OpensWithArke);
                }
                match copies {
                    [copy] => shell.open(copy, None),
                    copies => {
                        let failed = shell.open_many(copies, None).into_iter().next();
                        failed.map_or(Ok(()), |(_, error)| Err(error))
                    }
                }
            },
            cx,
        );
    }

    /// Windows' "Open with" dialog for a copy of `path`, which is in an archive.
    pub(super) fn choose_app_for_packed(
        &self,
        path: PathBuf,
        owner: Option<crate::shell::WindowRef>,
        cx: &mut App,
    ) {
        self.with_copies(
            vec![path],
            false,
            move |shell, copies| {
                copies
                    .iter()
                    .try_for_each(|copy| shell.choose_app(copy, owner))
            },
            cx,
        );
    }

    /// Opens a copy of `path`, which is in an archive, with the program `app`.
    pub(super) fn open_packed_with(&self, path: PathBuf, app: PathBuf, cx: &mut App) {
        self.with_copies(
            vec![path],
            false,
            move |_, copies| {
                let args = copies
                    .iter()
                    .map(|copy| arke_platform::terminal::argument(&app, copy.clone().into()));
                match std::process::Command::new(&app).args(args).spawn() {
                    Ok(_) => Ok(()),
                    Err(error) => Err(error.into()),
                }
            },
            cx,
        );
    }

    /// Unpacks the files `paths`, asking for a password if it takes one, and gives their copies to
    /// `then`, in the background. What goes wrong is told as for opening them. `enter`: archives
    /// Arke opens as folders are gone into instead.
    fn with_copies(
        &self,
        paths: Vec<PathBuf>,
        enter: bool,
        then: impl FnOnce(&dyn Shell, &[PathBuf]) -> Result<(), ShellError> + Send + 'static,
        cx: &mut App,
    ) {
        const VERB: &str = "op.extract";
        let Some(first) = paths.first().cloned() else {
            return;
        };
        let subject = first
            .file_name()
            .map(|name| (name.to_string_lossy().into_owned(), paths.len()));
        let progress = Arc::new(OpProgress::default());
        let (done, ended) = flume::bounded::<Result<OpOutcome, String>>(1);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let running = Arc::clone(&progress);
        spawn_thread("open-packed", move || {
            let goes_in = |p: &PathBuf| enter && as_folder(p).is_some() && opens_here(&*shell, p);
            let (archives, paths): (Vec<PathBuf>, Vec<PathBuf>) =
                paths.into_iter().partition(goes_in);
            let mut folders: Vec<PathBuf> = archives.iter().filter_map(|p| as_folder(p)).collect();
            if paths.is_empty() && folders.len() == 1 {
                // As for one folder: here.
                let _ = tx.send(AppEvent::OpenFolder(folders.remove(0)));
                return;
            }
            if !folders.is_empty() {
                let how = EnterIn::Tab { activate: true };
                let _ = tx.send(AppEvent::EnterArchives { folders, how });
            }
            if paths.is_empty() {
                return;
            }
            let copies = shell.local_copies(&paths, true, &running);
            let _ = done.send(match &copies {
                Ok(_) => Ok(OpOutcome::Done),
                Err(error) if error.is_cancelled() => Ok(OpOutcome::Cancelled),
                Err(error) => Err(error.to_string()),
            });
            if copies.is_ok() {
                // The password was given for it, if it takes one: the preview may go on too.
                let _ = tx.send(AppEvent::ArchiveUnlocked);
            }
            let result = copies.and_then(|copies| then(&*shell, &copies));
            match result {
                Ok(()) => say_copies_stay_copies(&first, &tx),
                Err(error) if error.is_cancelled() => {}
                Err(error) => {
                    let _ = tx.send(AppEvent::OpenFailed { path: first, error });
                }
            }
        });
        cx.spawn(async move |cx| {
            cx.background_executor().timer(SHOW_AFTER).await;
            if !ended.is_empty() || ended.is_disconnected() {
                return;
            }
            let job = cx.update(|cx| OpCenter::begin_with(cx, VERB, subject, progress));
            let end = ended.recv_async().await;
            let end = end.unwrap_or(Ok(OpOutcome::Cancelled));
            cx.update(|cx| OpCenter::finish(cx, job, VERB, &end));
        })
        .detach();
    }

    /// Has the user asked for the password of the archive `path` is in, for a preview or a drag
    /// that stopped for it.
    pub(super) fn give_password(&self, path: PathBuf) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("archive-password", move || {
            let _ = tx.send(match shell.unlock_archive(&path) {
                Ok(()) => AppEvent::ArchiveUnlocked,
                Err(error) if error.is_cancelled() => return,
                Err(error) => AppEvent::Notice(Err(error.to_string())),
            });
        });
    }

    /// Says that the archive `path` is in needs its password first, with the button to give it.
    pub(crate) fn want_password(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let archive = ArchivePath::from_path(&path).map(|place| place.archive());
        let name = archive.as_deref().and_then(Path::file_name);
        let name = name.unwrap_or_default().to_string_lossy();
        self.error = Some(t!("archive_password.intro", name = name).into_owned());
        self.error_action = Some(ErrorAction::ArchivePassword(path));
        cx.notify();
    }

    /// A password was given: what is previewed is read again.
    pub(super) fn handle_archive_unlocked(&mut self, cx: &mut Context<Self>) {
        self.preview.update(cx, PreviewPane::unlocked);
        cx.notify();
    }
}

/// The folder a new file for items of `folder` goes into: that folder, and for one in an archive
/// the one the archive is in.
pub(super) fn folder_on_disk(folder: &Path) -> PathBuf {
    if !in_archive(folder) {
        return folder.to_path_buf();
    }
    let file = arke_core::archive_path::holding_file(folder);
    file.parent().map_or_default(Path::to_path_buf)
}

/// Says, the first time in a run that a file in an archive is opened and the first time one on a
/// server or a phone is (#2920), that it is a copy: changes to it don't end up where `path` is.
/// Nothing for a file on the disk.
pub(super) fn say_copies_stay_copies(path: &Path, tx: &flume::Sender<AppEvent>) {
    static SAID: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    if !off_disk(path) {
        return;
    }
    let packed = in_archive(path);
    if SAID[usize::from(packed)].swap(true, Ordering::Relaxed) {
        return;
    }
    let text = if packed {
        t!("archive.opened_copy")
    } else {
        t!("remote.opened_copy")
    };
    let _ = tx.send(AppEvent::Notice(Ok(text.into_owned())));
}
