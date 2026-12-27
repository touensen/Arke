// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Undoing an operation: moving items back where they were, or recycling the items it created.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::wide;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, FileOperation, IFileOperation,
    IFileOperationProgressSink, IShellItem, SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

use super::engine::{finish, run};
use super::perform::with_failures;
use super::recorder::Recorder;
use super::recycle_bin::forget_recycled;
use super::{Com, Guard, HIDE_PROGRESS, TopItems, WINDOWS_ASKS, failures, message, shell_item};
use crate::error::PlatformError;
use crate::types::WindowRef;
use crate::types::{FileOp, ItemFailure, OpOutcome, PutBack, Undo};
use crate::windows::fast_recycle::{self, Fit};
use crate::windows::{long_path, shell_notify};

/// Undoes an operation: moves items back, or recycles newly created ones.
pub fn undo(
    undo: &Undo,
    owner: Option<WindowRef>,
    silent: bool,
) -> Result<OpOutcome, PlatformError> {
    undo_with(undo, owner, silent, None)
}

/// Undo with progress shown in Arke instead of Windows' progress window.
pub fn undo_tracked(
    undo: &Undo,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> Result<OpOutcome, PlatformError> {
    let recorder: IFileOperationProgressSink = Recorder {
        done: std::cell::RefCell::new(Vec::new()),
        progress: Some(Arc::clone(progress)),
        failed: std::cell::RefCell::new(Vec::new()),
        // Undoing a copy recycles the copies: count those like any recycle.
        top: match undo {
            Undo::Remove(paths) => Some(TopItems::new(paths, &[])),
            Undo::PutBack(_) => None,
        },
        // Putting items back asks nothing (`undo_with`): one whose old name is taken now stays
        // where it is, reported, and nothing there is replaced.
        guard: match undo {
            Undo::PutBack(_) => Some(Guard::new(Vec::new())),
            Undo::Remove(_) => None,
        },
    }
    .into();
    // Also over what is finished here after the engine.
    let touched = undo.touched();
    let _watches = arke_core::watches::hold(touched.iter().map(PathBuf::as_path));
    HIDE_PROGRESS.set(true);
    let result = undo_with(undo, owner, false, Some(&recorder));
    HIDE_PROGRESS.set(false);
    // SAFETY: recorder wraps the Recorder created above on this thread; as_impl returns it.
    let sink = unsafe { windows::core::AsImpl::<Recorder>::as_impl(&recorder) };
    let failed = failures(sink.failed.take());
    let result = match undo {
        Undo::PutBack(items) => {
            match super::long_retry::complete_put_back(items, result, &failed, progress) {
                Ok(completed) => return completed,
                Err(as_it_was) => as_it_was,
            }
        }
        Undo::Remove(_) => result,
    };
    let refused: Vec<ItemFailure> = failed
        .into_iter()
        .filter(|f| f.reason == arke_core::failure::FailReason::NameTaken)
        .collect();
    if refused.is_empty() {
        result
    } else {
        Err(PlatformError::Items { failed: refused })
    }
}

fn undo_with(
    undo: &Undo,
    owner: Option<WindowRef>,
    silent: bool,
    sink: Option<&IFileOperationProgressSink>,
) -> Result<OpOutcome, PlatformError> {
    // Arke's own folder watches inside the items would keep them where they are (#1131).
    let touched = undo.touched();
    let _watches = arke_core::watches::hold(touched.iter().map(PathBuf::as_path));
    match undo {
        // Created items already gone count as undone.
        Undo::Remove(paths) => {
            // More than the Recycle Bin holds: Windows asks about it, as for its own undo.
            let mut limits = fast_recycle::Limits::default();
            let fits = paths
                .iter()
                .all(|path| matches!(limits.take(path, None, &|| false), Fit::Bin(_)));
            WINDOWS_ASKS.set(!fits);
            let result = run(
                &FileOp::Delete {
                    paths: paths.clone(),
                    recycle: true,
                },
                owner,
                silent,
                sink,
                &mut Vec::new(),
                // An undo isn't offered for undo itself: without the sink only its progress is
                // lost.
                &mut false,
                None,
                false,
            );
            WINDOWS_ASKS.set(false);
            result
        }
        Undo::PutBack(items) => {
            let _com = Com::init()?;
            // SAFETY: COM is initialized on this thread.
            let fo: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }?;
            let mut queued = 0usize;
            let mut refused = Vec::new();
            // Told to the shell after the loop, or if it stops early on an error.
            let mut direct = shell_notify::Pending::default();
            for item in items {
                if put_back_directly(item, &mut refused, &mut direct) {
                    continue;
                }
                queued += 1;
                let w = wide(long_path::shell_form(Path::new(&item.now)).as_os_str());
                // SAFETY: w is a NUL-terminated wide string that outlives the call.
                let now = unsafe {
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None)
                }
                .map_err(|e| {
                    log::warn!("undo: {} can't be found: {e}", item.now);
                    if long_path::engine_cannot_take(Path::new(&item.now)) {
                        return PlatformError::Path {
                            path: PathBuf::from(&item.now),
                            source: e.into(),
                        };
                    }
                    PlatformError::Missing {
                        name: item.name.clone(),
                    }
                })?;
                // A move that merged a folder into one of the same name moved its items one by
                // one and removed the folder they were in: it comes back for them.
                if let Err(error) = shell_notify::make_folders(&item.parent) {
                    log::warn!("undo: {} can't be made: {error}", item.parent.display());
                }
                let name = wide(&item.name);
                // SAFETY: valid interfaces and a live wide string; no per-item sink.
                unsafe {
                    fo.MoveItem(
                        &now,
                        &shell_item(&item.parent)?,
                        PCWSTR(name.as_ptr()),
                        None,
                    )
                }?;
            }
            // What went back here is done: the engine tells the shell about the rest itself.
            drop(direct);
            if queued == 0 {
                forget_recycled(items.iter().map(|item| item.now.as_str()));
                return with_failures(Ok(OpOutcome::Done), refused);
            }
            let cookie = sink.and_then(|sink| {
                // SAFETY: valid interfaces; the sink stays registered until Unadvise below.
                unsafe { fo.Advise(sink) }
                    .inspect_err(|e| log::warn!("copy engine didn't take the progress sink: {e}"))
                    .ok()
            });
            // With Arke's sink, which refuses any old name that is taken now, a name taken in the
            // moment after its look gets a new one instead of a question. Without it Windows asks
            // as it always did, but only where its window is shown: with Arke's progress
            // (`FOF_SILENT`) the engine would wait on a question nobody sees (#642), so the name
            // is renamed then too.
            let flags = if cookie.is_some() || HIDE_PROGRESS.get() {
                FOF_RENAMEONCOLLISION | FOF_NOCONFIRMMKDIR
            } else {
                FILEOPERATION_FLAGS(0)
            };
            // SAFETY: COM is initialized on this thread and fo was created on it.
            let result = unsafe { finish(&fo, flags, owner, silent, false) };
            if let Some(cookie) = cookie {
                // The operation is over and fo is released right after, sink and all: nothing to
                // do if this fails.
                // SAFETY: the cookie came from Advise on this operation.
                let _ = unsafe { fo.Unadvise(cookie) };
            }
            forget_recycled(items.iter().map(|item| item.now.as_str()));
            with_failures(result, refused)
        }
    }
}

/// Puts `item` back by renaming it with `\\?\` paths when where it is, or where it goes back to, is
/// past `MAX_PATH` (#645): the shell can't take such a path on a share, and on a drive the engine
/// would work by 8.3 names. Returns whether it was handled here; one that goes back to another
/// volume is left to the engine, which copies, and to
/// [`complete_put_back`](super::long_retry::complete_put_back) after it. A name taken now is
/// refused, never replaced, as the sink refuses it for the engine ([`guard`](super::guard)); that
/// and any other failure go to `failed`, and what was put back to `moved`, for the shell.
fn put_back_directly(
    item: &PutBack,
    failed: &mut Vec<ItemFailure>,
    moved: &mut shell_notify::Pending,
) -> bool {
    use arke_core::failure::{FailReason, from_hresult};
    use arke_core::path::over_max_path;
    let now = Path::new(&item.now);
    let target = item.parent.join(&item.name);
    if !over_max_path(now) && !over_max_path(&target) {
        return false;
    }
    // A move that merged a folder into one of the same name removed the folder its items were
    // in: it comes back for them.
    if let Err(error) = shell_notify::make_folders(&item.parent) {
        log::warn!("undo: {} can't be made: {error}", item.parent.display());
    }
    match long_path::rename(now, &target) {
        Ok(change) => {
            moved.push(change);
            true
        }
        Err(error)
            if error.code() == windows::Win32::Foundation::ERROR_NOT_SAME_DEVICE.to_hresult() =>
        {
            false
        }
        Err(error) => {
            let reason = from_hresult(error.code().0);
            let at = if reason == FailReason::NameTaken {
                target
            } else {
                now.to_path_buf()
            };
            failed.push(ItemFailure::new(at, reason, message(&error)));
            true
        }
    }
}
