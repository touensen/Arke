// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A rename from the box onto a name something else has, answered as File Explorer answers it
//! (#2150):
//!
//! - A file given another file's name: Arke asks whether to name it with the first free number
//!   instead ("two (2).txt").
//! - A folder given another folder's name: Arke asks whether to merge them. The items of the
//!   renamed one are then moved into the other by the same code as any move
//!   (`explorer/conflicts.rs`), so what clashes inside is asked about, nothing is written over
//!   without an answer, and Ctrl+Z puts it all back. The folder goes once nothing is left in it.
//! - Anything else, a file against a folder say: the failure notice, as for any refused rename.
//!
//! What has the name is looked at only once the system has refused it, on the operation's own
//! thread: a rename that goes through costs nothing more. The user is asked only while they are
//! still where they were; otherwise the failure notice says what happened. Saying no brings the
//! rename box back with what was typed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::Fs;
use arke_core::failure::FailReason;
use gpui::{Context, ScrollStrategy, Window};
use rust_i18n::t;

use super::{JobEnv, OpFollowUp, RenameAgain, RenameInFlight, all_failed_for, still_busy};
use crate::explorer::confirm::{ConfirmAction, item_name};
use crate::explorer::{AppEvent, Explorer, conflicts, spawn_thread};
use crate::finish_first::deliver;
use crate::shell::{FileOp, OpOutcome, ShellError};

/// What a rename onto a taken name can do instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Instead {
    /// Give the file this name, the first free one.
    Rename(String),
    /// Move what is in the folder into the one with the name, spelled as it is there.
    Merge(String),
}

/// A refused rename waiting to ask, or asking, what to do instead.
pub(crate) struct TakenName {
    /// The item, and the name it was refused.
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) instead: Instead,
    /// Why it was refused, for the failure notice where nothing is asked.
    pub(super) error: ShellError,
    /// The folder shown when it was renamed.
    pub(super) folder: PathBuf,
    /// Brings the rename box back.
    pub(super) again: RenameAgain,
}

/// What the item `path` can do instead of taking `name`, which something else in its folder has.
/// `wanted` is the name the user typed: `name` itself, or, when `name` is the free one offered for
/// it before and taken since, the one to number again. `None` where there is nothing to offer.
/// Background thread.
fn instead(fs: &dyn Fs, path: &Path, name: &str, wanted: &str) -> Option<Instead> {
    let folder = path.parent()?;
    let there = conflicts::listing(fs, folder)?;
    let item = there.get(&item_name(path))?;
    let existing = there.get(name)?;
    if item.name == existing.name {
        return None;
    }
    if item.is_dir_like() {
        return conflicts::can_merge(fs, path, &folder.join(&*existing.name))
            .then(|| Instead::Merge(existing.name.to_string()));
    }
    if existing.is_dir_like() && name == wanted {
        return None;
    }
    let mut taken: HashSet<String> = there.lowered().collect();
    // Whatever had it may be gone by now, but it is what the user was told is taken.
    taken.insert(wanted.to_lowercase());
    let free = crate::remote_shell::free_name(wanted, false, &taken);
    // The number may make it longer than a name can be.
    arke_core::path::validate_file_name(&free)
        .is_ok()
        .then_some(Instead::Rename(free))
}

/// What gives the folder `path` the name of the folder `into` once the user agreed to merge them:
/// a move of everything in it, or the plain rename again if the name is no longer another
/// folder's. Background thread.
fn merge_op(fs: &dyn Fs, path: &Path, into: &Path) -> Result<FileOp, ShellError> {
    if !conflicts::can_merge(fs, path, into) {
        return Ok(FileOp::Rename {
            path: path.to_path_buf(),
            new_name: item_name(into),
        });
    }
    // A copy or a move still running is putting items into it, which would be left behind.
    if crate::op_queue::is_being_filled(fs, path) {
        return Err(ShellError::Items {
            failed: vec![still_busy(path.to_path_buf())],
        });
    }
    let sources = conflicts::items(fs, path)?
        .iter()
        .map(|entry| path.join(&*entry.name))
        .collect();
    Ok(FileOp::Move {
        sources,
        dest: into.to_path_buf(),
    })
}

impl OpFollowUp {
    /// This follow-up of `op`, which ended in `result`, with what only the job's thread can find
    /// out: what a rename onto a taken name can do instead, and whether a merged folder is gone.
    /// Looks at nothing after any other operation.
    pub(super) fn looked_after(
        mut self,
        op: &FileOp,
        result: &Result<OpOutcome, ShellError>,
        fs: &dyn Fs,
    ) -> Self {
        if let (FileOp::Rename { path, new_name }, Err(error), Some(again)) =
            (op, result, &self.rename_again)
            && all_failed_for(error, |reason| reason == FailReason::NameTaken) == Some(true)
        {
            self.instead = instead(fs, path, new_name, &again.wanted);
        }
        if let (FileOp::Move { .. }, Some(merged)) = (op, &self.merged) {
            self.merged_gone = fs
                .stat(merged)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        }
        self
    }
}

impl Explorer {
    /// Renames `path`, holding what is opened under its old name meanwhile ([`RenameInFlight`]).
    pub(super) fn send_rename(
        &mut self,
        path: PathBuf,
        new_name: String,
        follow: OpFollowUp,
        cx: &mut Context<Self>,
    ) {
        self.rename_in_flight = Some(RenameInFlight {
            from: path.clone(),
            to: path.with_file_name(&new_name),
            open: None,
        });
        self.run_op(FileOp::Rename { path, new_name }, follow, cx);
    }

    /// A rename from the box was refused, and something can be done instead: asked on the next
    /// frame ([`Self::poll_taken_name`]), since the dialog needs a window. `job`: a merge that
    /// ended up as this rename, which only stopped to ask.
    pub(super) fn ask_instead(
        &mut self,
        taken: TakenName,
        job: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(job) = job {
            crate::op_center::OpCenter::forget(cx, job);
        }
        // Nothing new to show in the list yet, as for any failure.
        self.scroll_to_cursor = None;
        if let Some(earlier) = self.taken_name.replace(Box::new(taken)) {
            self.report_taken_name(*earlier, cx);
        }
    }

    /// The failure notice for a rename nothing is asked about.
    fn report_taken_name(&mut self, taken: TakenName, cx: &mut Context<Self>) {
        let op = FileOp::Rename {
            path: taken.path,
            new_name: taken.name,
        };
        self.show_op_failure(op.verb(), &taken.error, Some(&op), None, None, cx);
        cx.notify();
    }

    /// Asks what to do about a refused rename, once no other dialog is open. Only while the user
    /// is where they were when they renamed ([`Self::undisturbed_since`]) and in the same folder:
    /// a question about something they have left would be in their way, so the failure notice
    /// tells them instead. Called during render, since the dialog takes focus.
    pub(crate) fn poll_taken_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_dialog.is_open() {
            return;
        }
        let Some(taken) = self.taken_name.take() else {
            return;
        };
        let here = self.current_path() == Some(taken.folder.as_path());
        if !here || !self.undisturbed_since(&taken.again, window) {
            self.report_taken_name(*taken, cx);
            return;
        }
        let (title, body, ok) = match &taken.instead {
            Instead::Rename(free) => (
                t!("confirm.taken_file_title"),
                t!(
                    "confirm.taken_file_body",
                    name = item_name(&taken.path),
                    free = free.as_str()
                ),
                t!("confirm.ext_ok"),
            ),
            Instead::Merge(name) => (
                t!("confirm.taken_folder_title"),
                t!("confirm.taken_folder_body", name = name.as_str()),
                t!("confirm.taken_folder_ok"),
            ),
        };
        self.ask(
            title.into_owned(),
            body.into_owned(),
            ok.into_owned(),
            false,
            ConfirmAction::TakenName(taken),
            window,
            cx,
        );
    }

    /// The user said yes: the file is renamed to the free name, or the folder merged. If that
    /// name has been taken as well by now, it is asked about in turn.
    pub(crate) fn taken_name_agreed(&mut self, taken: TakenName, cx: &mut Context<Self>) {
        let TakenName {
            path,
            instead,
            folder,
            again,
            ..
        } = taken;
        let (Instead::Rename(name) | Instead::Merge(name)) = &instead;
        let mut follow = OpFollowUp {
            dest: Some(folder),
            select_if_still: true,
            ..OpFollowUp::default()
        };
        let mut again = again;
        // A search hit and an item of a level's column follow the rename by themselves.
        if !again.in_search && again.level.is_none() {
            let row = arke_core::tree::join(arke_core::tree::parent(&again.name), name);
            // Selected from now on, as the name typed in the box was.
            self.selection.select_name(Arc::clone(&row));
            self.scroll_to_cursor = Some(ScrollStrategy::Nearest);
            follow.select = vec![Arc::clone(&row)];
            again.selected = vec![row];
        }
        follow.rename_again = Some(Box::new(again));
        match instead {
            Instead::Rename(free) => self.send_rename(path, free, follow, cx),
            Instead::Merge(name) => {
                // The folder merged into is in the list already.
                self.resolve_cursor();
                self.merge_folder(path, &name, follow, cx);
            }
        }
    }

    /// The user said no: the rename box comes back on the item with what was typed.
    pub(crate) fn taken_name_declined(&mut self, taken: &TakenName) {
        self.awaited.rename_again = Some(taken.again.clone());
    }

    /// Moves what is in the folder `path` into the folder `name` beside it, as a move the
    /// operation center lists, and takes `path` away once nothing is left in it.
    fn merge_folder(
        &mut self,
        path: PathBuf,
        name: &str,
        follow: OpFollowUp,
        cx: &mut Context<Self>,
    ) {
        let into = path.with_file_name(name);
        let env = JobEnv {
            merged: Some(path.clone()),
            ..self.job_env(false, cx)
        };
        let tx = self.events_tx.clone();
        self.running.start();
        self.notice.text = None;
        let subject = Some((item_name(&path), 1));
        let (job, progress) = self.track_op("op.move", subject, true, cx);
        spawn_thread("merge-folder", move || {
            let (op, result, undo, reruns) = match merge_op(&*env.fs, &path, &into) {
                Ok(op) => {
                    let (result, undo, _, _, reruns) = env.run(&op, &progress);
                    (Some(op), result, undo, reruns)
                }
                Err(error) => (None, Err(error), None, None),
            };
            let mut follow = OpFollowUp {
                undo,
                job,
                reruns,
                ..follow
            };
            // The rename again, when the name was free after all or something other than a folder
            // has it now.
            let verb = op.as_ref().map_or("op.move", FileOp::verb);
            if let Some(op) = op {
                if matches!(op, FileOp::Move { .. }) {
                    // What a move leaves behind isn't answered by another name.
                    follow.rename_again = None;
                    follow.undone_in = vec![into];
                    follow.merged = Some(path);
                }
                follow = follow.looked_after(&op, &result, &*env.fs);
                follow.op = Some(Box::new(op));
            }
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb,
                    result,
                    follow: Box::new(follow),
                },
            );
        });
        cx.notify();
    }
}
