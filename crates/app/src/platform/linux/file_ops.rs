// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File operations as the app asks for them on Linux. Arke runs them itself
//! (`arke_platform::linux::file_ops`), with the trash the desktop's file managers share and the
//! app's words for what the system has none for. Name conflicts are settled with the user before
//! (`explorer/conflicts.rs`) and the progress center draws the progress, so nothing here shows a
//! window.

use std::sync::Arc;

use arke_platform::linux::file_ops::{self, Trash, Words};
use rust_i18n::t;

use crate::shell::{FileOp, OpOutcome, OpProgress, SettledOp, ShellError, Undo};

/// The app's words the operations put in failures.
fn words() -> Words {
    Words {
        into_itself: t!("fail.into_itself").into_owned(),
    }
}

/// Runs `op`: a copy or move goes under its items' own names, and one whose name is taken is
/// refused. Background thread.
pub(super) fn run(
    op: &FileOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "file operations must not run on the UI thread"
    );
    let (result, undo) = file_ops::run(op, progress, &Trash, &words());
    (result.map_err(ShellError::from), undo)
}

/// Runs a copy or move whose name conflicts were settled with the user. Background thread.
pub(super) fn run_settled(
    op: &SettledOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "file operations must not run on the UI thread"
    );
    let (result, undo) = file_ops::run_settled(op, progress, &words());
    (result.map_err(ShellError::from), undo)
}

/// Undoes an operation: puts items back (out of the trash for a delete), or takes away the items
/// it made. Background thread.
pub(super) fn undo(undo: &Undo, progress: &Arc<OpProgress>) -> Result<OpOutcome, ShellError> {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "undo must not run on the UI thread"
    );
    file_ops::undo(undo, progress, &Trash, &words()).map_err(ShellError::from)
}
