// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Continue as administrator" (#586): an operation refused for lack of permission (in Program
//! Files, at the root of the system drive) runs again with the system's permission prompt, but
//! only once the user says so; nothing asks for permission by itself.
//!
//! - [`elevation_of`] picks out what can go through as administrator: items refused with "access
//!   denied", and nothing that was in use, missing or too long, which permission doesn't fix.
//! - A copy, move or delete asks on its own card: its progress toast and its row in the operation
//!   center turn into a request (`op_center::AdminAsk`, `view/toasts.rs`, `op_view.rs`) once its
//!   other items are done. A rename or a new item has no card, and asks in a dialog instead
//!   (`confirm.rs`). One Continue covers every item waiting; whatever is still refused as
//!   administrator is only reported, never asked about again.
//! - Run as administrator, the copy engine shows no window of its own, and would settle a name
//!   conflict by replacing what is there. A copy or move settles its names with the user first,
//!   in the same dialog as any other (`conflicts.rs`, `conflict_dialog.rs`), on the job's thread
//!   before anything runs; the platform layer stops the engine if a name is taken after that.
//! - A compression or extraction asks on its card too, before it does anything: it is made as the
//!   user in a folder of Arke's own, and only moved as administrator (`menu/archive/admin.rs`).
//!   So does a copy or move out of an open archive (`remote_shell/unpack.rs`); a move then
//!   deletes from the archive, as the user, only what got there.
//! - The operation itself runs like any other job (`ops.rs`, `Explorer::run_elevated`), with
//!   nothing to undo. A "no" at the system's prompt changes nothing, and the card or the dialog
//!   asks again.

use std::path::{Path, PathBuf};

use arke_core::failure::FailReason;
use arke_core::format::format_count;
use gpui::Context;
use rust_i18n::t;

use super::Explorer;
use crate::op_center::{AdminAsk, AdminPhase, OpCenter};
use crate::shell::{FileOp, ShellError};

/// What is told when the disk of `folder`, one of Arke's own that something is made in before it
/// is put in place as administrator, is full: that disk, not the one the user chose.
pub(crate) fn no_room(folder: &Path) -> std::io::Error {
    let drive = folder.ancestors().last().unwrap_or(folder);
    let drive = drive.display().to_string();
    std::io::Error::other(t!("elevate.no_room", drive = drive).into_owned())
}

/// What can run again as administrator after `op` failed with `error`: the items refused with
/// "access denied" (for a delete, a folder when something inside it was), or the whole operation
/// when it was refused before it started. An item refused inside a folder being copied or moved is
/// not in it: running the folder again would make a second copy of all that did arrive (#2698), so
/// only what was refused runs again, where it was going (`ops::denied_rerun`). `None` when nothing
/// was refused for lack of permission: an item in use, gone or with a path too long fails the same
/// way as administrator. Whether the places are ones elevation can help with is
/// `Shell::can_elevate`'s to say.
pub(crate) fn elevation_of(op: &FileOp, error: &ShellError) -> Option<FileOp> {
    use arke_core::failure::{from_hresult, from_io};
    let denied: Vec<&Path> = match error {
        ShellError::Items { failed } => failed
            .iter()
            .filter(|f| f.reason == FailReason::AccessDenied)
            .map(|f| f.path.as_path())
            .collect(),
        ShellError::Os(e) | ShellError::Path { source: e, .. } => {
            return (from_hresult(e.code()) == FailReason::AccessDenied).then(|| op.clone());
        }
        ShellError::Io(e) => return (from_io(e) == FailReason::AccessDenied).then(|| op.clone()),
        _ => return None,
    };
    let inside = !matches!(op, FileOp::Copy { .. } | FileOp::Move { .. });
    roots_with(op, &denied, inside)
}

/// The part of `op` on the items `failed` names: each by itself, `inside` it when that counts, or
/// (a copy or move) where it was going; or by name alone, when the engine gave no path. `None`
/// when none is.
fn roots_with(op: &FileOp, failed: &[&Path], inside: bool) -> Option<FileOp> {
    if failed.is_empty() {
        return None;
    }
    let denied = failed;
    // A failure reported by name alone (the engine gave no path) still finds its item.
    let hit = |path: &Path| {
        denied.iter().any(|d| {
            (arke_core::path::is_within(d, path) && (inside || arke_core::path::is_within(path, d)))
                || (d.parent().is_none_or(|p| p.as_os_str().is_empty())
                    && path
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case(d.as_os_str())))
        })
    };
    let again = match op {
        FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => {
            // Reported by the item, or by where it was going.
            let sources: Vec<PathBuf> = sources
                .iter()
                .filter(|s| hit(s) || s.file_name().is_some_and(|n| hit(&dest.join(n))))
                .cloned()
                .collect();
            if sources.is_empty() {
                return None;
            }
            let dest = dest.clone();
            if matches!(op, FileOp::Copy { .. }) {
                FileOp::Copy { sources, dest }
            } else {
                FileOp::Move { sources, dest }
            }
        }
        FileOp::Delete { paths, recycle } => {
            let paths: Vec<PathBuf> = paths.iter().filter(|p| hit(p)).cloned().collect();
            if paths.is_empty() {
                return None;
            }
            FileOp::Delete {
                paths,
                recycle: *recycle,
            }
        }
        FileOp::RenameMany { items } => {
            let items: Vec<(PathBuf, String)> = items
                .iter()
                .filter(|(path, name)| hit(path) || hit(&path.with_file_name(name)))
                .cloned()
                .collect();
            if items.is_empty() {
                return None;
            }
            FileOp::RenameMany { items }
        }
        // One item: what failed is it.
        FileOp::Rename { .. } | FileOp::NewFolder { .. } | FileOp::NewFile { .. } => op.clone(),
    };
    Some(again)
}

/// How many of `op`'s items failed (for any reason): all of them when the whole operation was
/// refused before it started.
pub(crate) fn failed_items(op: &FileOp, error: &ShellError) -> usize {
    match error {
        ShellError::Items { failed } | ShellError::Stopped { failed, .. } => {
            let paths: Vec<&Path> = failed.iter().map(|f| f.path.as_path()).collect();
            roots_with(op, &paths, true).map_or(0, |part| crate::op_center::item_count(&part))
        }
        _ => crate::op_center::item_count(op),
    }
}

/// The rest of a failure, apart from the items refused for lack of permission: what the error
/// toast still reports while the card or the dialog asks about those. `None` when permission is
/// all the operation lacked (every item that failed was refused, or the whole of it was).
pub(crate) fn other_failures(error: &ShellError) -> Option<ShellError> {
    let ShellError::Items { failed } = error else {
        return None;
    };
    let rest: Vec<_> = failed
        .iter()
        .filter(|f| f.reason != FailReason::AccessDenied)
        .cloned()
        .collect();
    (!rest.is_empty()).then_some(ShellError::Items { failed: rest })
}

/// Most characters of a name in the sentence that asks; a longer one keeps its start and its end
/// (the type) with "…" between, so the sentence stays short.
const SENTENCE_NAME: usize = 32;

/// `name`, cut in the middle to at most `max` characters.
pub(crate) fn shorten(name: &str, max: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max || max < 3 {
        return name.to_owned();
    }
    let tail = (max - 1) / 3;
    let head = max - 1 - tail;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// The name of `path` as the sentence that asks has it.
pub(crate) fn place_name(path: &Path) -> String {
    shorten(&super::confirm::item_name(path), SENTENCE_NAME)
}

/// The sentence that asks, on a card: a compression's or extraction's own, else [`sentence`].
pub(crate) fn card_sentence(ask: &AdminAsk) -> String {
    let own = ask.pack.as_ref().map(super::menu::Pack::sentence);
    own.unwrap_or_else(|| sentence(&ask.op))
}

/// The sentence that asks, naming what and where: "Copying to “Program Files” needs administrator
/// permission", "Deleting 3 items needs administrator permission".
pub(crate) fn sentence(op: &FileOp) -> String {
    let short = place_name;
    let count = |n: usize| format_count(n);
    match op {
        FileOp::Copy { dest, .. } => t!("elevate.title_copy", place = short(dest)),
        FileOp::Move { dest, .. } => t!("elevate.title_move", place = short(dest)),
        FileOp::Delete { paths, .. } => match paths.as_slice() {
            [one] => t!("elevate.title_delete", name = short(one)),
            many => t!("elevate.title_delete_many", count = count(many.len())),
        },
        FileOp::Rename { path, .. } => t!("elevate.title_rename", name = short(path)),
        FileOp::RenameMany { items } => match items.as_slice() {
            [(one, _)] => t!("elevate.title_rename", name = short(one)),
            many => t!("elevate.title_rename_many", count = count(many.len())),
        },
        FileOp::NewFolder { parent, .. } => t!("elevate.title_new_folder", place = short(parent)),
        FileOp::NewFile { parent, .. } => t!("elevate.title_new_file", place = short(parent)),
    }
    .into_owned()
}

/// The first item waiting, by name: what a card about one item says under its sentence.
pub(crate) fn first_name(op: &FileOp) -> String {
    let path = match op {
        FileOp::Copy { sources: paths, .. }
        | FileOp::Move { sources: paths, .. }
        | FileOp::Delete { paths, .. } => paths.first().cloned(),
        FileOp::Rename { path, .. } => Some(path.clone()),
        FileOp::RenameMany { items } => items.first().map(|(path, _)| path.clone()),
        FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
            Some(parent.join(name))
        }
    };
    path.map_or_else(String::new, |p| super::confirm::item_name(&p))
}

/// The card's line under its sentence: how many items wait and how many are done (or the item's
/// name, for one), "Waiting for administrator approval…" while the system's prompt is up, and
/// "Not approved. Nothing was changed." after a no.
pub(crate) fn status(ask: &AdminAsk) -> String {
    match ask.phase {
        AdminPhase::Preparing | AdminPhase::Approving => t!("search.service_busy").into_owned(),
        AdminPhase::NotApproved => t!("elevate.not_approved").into_owned(),
        AdminPhase::Asking if ask.of > 1 && ask.done == 0 => {
            tn!("elevate.items_waiting", ask.waiting()).into_owned()
        }
        AdminPhase::Asking if ask.of > 1 => tn!(
            "elevate.waiting",
            ask.waiting(),
            done = format_count(ask.done)
        )
        .into_owned(),
        AdminPhase::Asking => first_name(&ask.op),
    }
}

impl Explorer {
    /// Continue, on a card (#586): the job runs again on the items waiting for permission, as
    /// administrator, after the system's prompt. A copy or move asks about the names taken in its
    /// destination first, on the job's thread, so nothing lands on a taken name without a
    /// decision; names the user settled before Continue, still as they were, aren't asked again.
    pub(crate) fn continue_admin(&mut self, job: u64, cx: &mut Context<Self>) {
        if let Some(run) = OpCenter::continue_admin(cx, job) {
            if let Some(pack) = run.pack {
                self.pack_as_admin(job, run.progress, pack, cx);
            } else {
                let settled = match run.placed {
                    Some(placed) => super::ops::Names::Placed(placed),
                    None => super::ops::Names::Ask(run.answers),
                };
                self.run_elevated(run.op, Some((job, run.progress)), settled, cx);
            }
        }
        cx.notify();
    }

    /// Runs `op` as administrator with no card or dialog asking first (tests of what running so
    /// does: settling names, the engine's run).
    #[cfg(test)]
    pub(crate) fn run_elevated_for_test(&mut self, op: FileOp, cx: &mut Context<Self>) {
        self.run_elevated(op, None, super::ops::Names::Ask(Vec::new()), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::ItemFailure;

    fn failure(path: &str, reason: FailReason) -> ItemFailure {
        ItemFailure::new(PathBuf::from(path), reason, String::new())
    }

    fn copy(sources: &[&str], dest: &str) -> FileOp {
        FileOp::Copy {
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    /// Only items refused for lack of permission run again as administrator: a copy keeps the
    /// sources that were refused (by themselves or where they were going, not for something inside
    /// them: that runs again alone, #2698), a delete
    /// the selected items holding a refused path. Items in use, gone or with a path too long
    /// aren't offered: permission doesn't fix them.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn only_access_denied_is_offered_to_run_as_administrator() {
        let op = copy(
            &[r"C:\s\a.txt", r"C:\s\b", r"C:\s\c.txt"],
            r"C:\Program Files\X",
        );
        let error = ShellError::Items {
            failed: vec![
                failure(r"C:\s\a.txt", FailReason::AccessDenied),
                failure(r"C:\Program Files\X\b", FailReason::AccessDenied),
                failure(r"C:\s\c.txt", FailReason::InUse),
            ],
        };
        assert_eq!(
            elevation_of(&op, &error),
            Some(copy(&[r"C:\s\a.txt", r"C:\s\b"], r"C:\Program Files\X"))
        );
        let inside = ShellError::Items {
            failed: vec![
                failure(r"C:\Program Files\X\b\inner.dll", FailReason::AccessDenied),
                failure(r"C:\s\b\deep\locked", FailReason::AccessDenied),
            ],
        };
        assert_eq!(elevation_of(&op, &inside), None);
        assert_eq!(
            failed_items(&op, &inside),
            1,
            "the card still counts the folder"
        );
        let delete = FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\.cache"), PathBuf::from(r"C:\other")],
            recycle: true,
        };
        let denied = ShellError::Items {
            failed: vec![failure(r"C:\.cache\x\y.bin", FailReason::AccessDenied)],
        };
        assert_eq!(
            elevation_of(&delete, &denied),
            Some(FileOp::Delete {
                paths: vec![PathBuf::from(r"C:\.cache")],
                recycle: true,
            })
        );
        for reason in [
            FailReason::InUse,
            FailReason::Gone,
            FailReason::PathTooLong,
            FailReason::ReadOnly,
            FailReason::BadName,
            FailReason::DiskFull,
            FailReason::Other,
        ] {
            let error = ShellError::Items {
                failed: vec![failure(r"C:\.cache", reason)],
            };
            assert_eq!(elevation_of(&delete, &error), None, "{reason:?}");
        }
        // Refused as a whole, before any item: the whole operation.
        let new_folder = FileOp::NewFolder {
            parent: PathBuf::from(r"C:\"),
            name: "New folder".into(),
        };
        let refused = ShellError::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(
            elevation_of(&new_folder, &refused),
            Some(new_folder.clone())
        );
        let missing = ShellError::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(elevation_of(&new_folder, &missing), None);
        assert_eq!(elevation_of(&new_folder, &ShellError::Unsupported), None);
        // Reported by name alone.
        let by_name = ShellError::Items {
            failed: vec![failure("C.TXT", FailReason::AccessDenied)],
        };
        assert_eq!(
            elevation_of(&op, &by_name),
            Some(copy(&[r"C:\s\c.txt"], r"C:\Program Files\X"))
        );
    }
}
