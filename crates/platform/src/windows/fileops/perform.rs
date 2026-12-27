// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The file operations the app runs: copies and moves Arke has settled, with its own fast paths
//! for what they can take and the copy engine for the rest, recycling and permanent deletes,
//! and operations run as administrator; and how their parts' results and undo steps merge.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::Win32::Foundation::ERROR_CANCELLED;

use super::engine::{Elevated, EngineUndo, perform_recorded};
use super::recycle::{ask_over, recycle_tracked};
use super::{Com, HIDE_PROGRESS, WINDOWS_ASKS, run_on_sta};
use crate::error::PlatformError;
use crate::types::WindowRef;
use crate::types::{FileOp, ItemFailure, Landing, OpOutcome, Placed, PutBack, SettledOp, Undo};
use crate::windows::{fast_copy, fast_move, fast_recycle, purge, shell_notify};

/// Runs a file operation. `silent` suppresses all dialogs, including the permanent
/// delete confirmation; tests only.
pub fn perform(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
) -> Result<OpOutcome, PlatformError> {
    perform_undoable(op, owner, silent).0
}

/// Runs a file operation and records how to undo it. A copy or move goes under the items' own
/// names: one whose name is taken is refused ([`SettledOp::unchecked`]), never replaced, and
/// Windows asks nothing about it.
pub fn perform_undoable(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    let _watches = arke_core::watches::hold(op.leaving());
    let (result, undo) = perform_recorded(op, owner, silent, None, None, false);
    (result, undo.recorded())
}

/// Pastes the clipboard's own data object into `dest` through the copy engine, with progress
/// reported to `progress` and no window of the engine's own (#678): for files the clipboard lists
/// that aren't there, which their program (a virtual machine's tools) brings over only then
/// ([`perform_data_object`](super::engine::perform_data_object)). OLE must be up on this thread
/// (`ComThread::ole`).
pub fn perform_clipboard_paste(
    dest: &Path,
    owner: Option<WindowRef>,
    progress: &Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    // SAFETY: plain call; OLE is initialized on this thread by the caller.
    let data = match unsafe { windows::Win32::System::Ole::OleGetClipboard() } {
        Ok(data) => data,
        Err(e) => return (Err(e.into()), None),
    };
    let started = std::time::Instant::now();
    let (result, undo) =
        super::engine::perform_data_object(&data, dest, owner, Arc::clone(progress));
    log::info!(
        "paste: the clipboard's data object copied by the engine in {:?}: {}",
        started.elapsed(),
        if result.is_ok() { "done" } else { "failed" }
    );
    (result, undo.recorded())
}

/// Runs a file operation with progress reported to `progress` instead of Windows'
/// progress window. A copy or move Arke hasn't settled goes under the items' own names, and one
/// whose name is taken is refused ([`SettledOp::unchecked`]); Windows shows no conflict dialog.
pub fn perform_tracked(
    op: &FileOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    summarized(op, progress, || tracked(op, owner, progress))
}

/// Runs `run`, an operation of Arke's with `progress`, and leaves the line that sums it up on
/// `progress.log` for the app's log (see [`crate::op_summary`]). Only copies, moves and deletes
/// get one: a rename or a new folder says all there is in the app's own line.
fn summarized<T>(
    op: &FileOp,
    progress: &crate::types::OpProgress,
    run: impl FnOnce() -> (Result<OpOutcome, PlatformError>, T),
) -> (Result<OpOutcome, PlatformError>, T) {
    let items = match op {
        FileOp::Copy { sources: paths, .. }
        | FileOp::Move { sources: paths, .. }
        | FileOp::Delete { paths, .. } => paths.len(),
        _ => return run(),
    };
    let started = std::time::Instant::now();
    let done = run();
    summarize(items, started, progress, &done.0);
    done
}

/// Leaves the summary line of an operation of `items` items that began at `started` and ended in
/// `result` on `progress.log`. Looks up which programs hold the first few files in use that
/// weren't looked up already, which is why this runs on the operation's own thread, after it.
pub(super) fn summarize(
    items: usize,
    started: std::time::Instant,
    progress: &crate::types::OpProgress,
    result: &Result<OpOutcome, PlatformError>,
) {
    use std::sync::atomic::Ordering;
    let failed: &[ItemFailure] = match result {
        Err(PlatformError::Items { failed } | PlatformError::Stopped { failed, .. }) => failed,
        _ => &[],
    };
    let ran = progress.log.paths();
    let facts = crate::op_summary::Facts {
        items,
        entries: progress.done.load(Ordering::Relaxed),
        bytes: progress.bytes.load(Ordering::Relaxed),
        took: started.elapsed(),
        ran: &ran,
        files: &progress.log.files,
        failed,
    };
    progress.log.set_line(crate::op_summary::summary(
        &facts,
        crate::windows::inuse::holders,
    ));
}

/// [`perform_tracked`], without the summary.
fn tracked(
    op: &FileOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) {
        return settled(&SettledOp::unchecked(op.clone()), owner, progress);
    }
    if let FileOp::Delete {
        paths,
        recycle: true,
    } = op
    {
        return recycle_tracked(paths, owner, progress);
    }
    let _watches = arke_core::watches::hold(op.leaving());
    // Permanent deletes are done by Arke (no Windows error UI, links removed without touching
    // their targets; see windows/purge.rs). Nothing to undo.
    if let FileOp::Delete {
        paths,
        recycle: false,
    } = op
    {
        return (purge::purge(paths, progress), None);
    }
    HIDE_PROGRESS.set(true);
    let (result, undo) =
        perform_recorded(op, owner, false, Some(Arc::clone(progress)), None, false);
    HIDE_PROGRESS.set(false);
    (result, undo.recorded())
}

/// Runs a copy or move whose name conflicts Arke has settled with the user ([`SettledOp`]), with
/// Arke's progress: every item lands where it says, the engine asks nothing, and a target taken by
/// anything the user didn't choose to replace is refused ([`guard`](super::guard)). Same-volume
/// renames and fast copies take what they can of the items going under their own names, as before.
/// A move removes the folders it emptied by moving their items one by one into folders of the same
/// names. Any other operation runs as [`perform_tracked`] runs it.
pub fn perform_settled(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    summarized(&op.op, progress, || settled(op, owner, progress))
}

/// [`perform_settled`], without the summary.
fn settled(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    match &op.op {
        // With fast copy off too when items come from WSL, which the engine can't copy (#594).
        FileOp::Copy { sources, dest } if fast_copy::takes(sources, fast_copy::enabled()) => {
            copy_tracked(op, dest, owner, progress)
        }
        FileOp::Copy { .. } => {
            let (result, undo) = engine_settled(op, owner, progress, false);
            (result, undo.recorded())
        }
        FileOp::Move { .. } => move_tracked(op, owner, progress),
        other => tracked(other, owner, progress),
    }
}

/// What undoes an operation that Arke did in part itself (`fast`) and in part through the
/// engine. Nothing when the engine's part went unrecorded: an undo of only some of the items
/// would look like it undid the whole operation.
pub(super) fn with_fast(engine: EngineUndo, fast: Vec<PutBack>) -> Option<Undo> {
    match engine {
        EngineUndo::Unrecorded => None,
        EngineUndo::Recorded(undo) if fast.is_empty() => undo,
        EngineUndo::Recorded(Some(Undo::PutBack(mut items))) => {
            items.extend(fast);
            Some(Undo::PutBack(items))
        }
        EngineUndo::Recorded(_) => Some(Undo::PutBack(fast)),
    }
}

/// The result of two parts of one operation run one after the other: failures of both, or the
/// first that stopped it.
pub(super) fn and_then(
    first: Result<OpOutcome, PlatformError>,
    then: Result<OpOutcome, PlatformError>,
) -> Result<OpOutcome, PlatformError> {
    match first {
        Ok(OpOutcome::Done) => then,
        Err(PlatformError::Items { failed }) => with_failures(then, failed),
        stopped => stopped,
    }
}

/// Whether the second part of an operation should still run after `first`.
fn goes_on(first: &Result<OpOutcome, PlatformError>) -> bool {
    matches!(
        first,
        Ok(OpOutcome::Done) | Err(PlatformError::Items { .. })
    )
}

/// Runs the items of a settled copy or move through the engine, with Arke's progress (and as
/// administrator when `elevate`). The files to replace need the engine to write over them without
/// asking (`FOF_NOCONFIRMATION`), everything else to get a new name rather than a question if its
/// name is taken after all (see [`settled_flags`](super::engine::settled_flags)): when both kinds
/// are there, they run one after the other.
pub(super) fn engine_settled(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
    elevate: bool,
) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
    if op.items.is_empty() {
        return (Ok(OpOutcome::Done), EngineUndo::Recorded(None));
    }
    let replacing = |item: &Placed| item.landing == Landing::Replaces;
    if op.items.iter().any(replacing) && !op.items.iter().all(replacing) {
        let (replace, rest): (Vec<Placed>, Vec<Placed>) =
            op.items.iter().cloned().partition(replacing);
        let (first, first_undo) = engine_settled(&op.with_items(rest), owner, progress, elevate);
        if !goes_on(&first) {
            return (first, first_undo);
        }
        let (then, then_undo) = engine_settled(&op.with_items(replace), owner, progress, elevate);
        return (and_then(first, then), first_undo.and(then_undo));
    }
    // A saved page chosen without its folder takes the folder along, as in File Explorer. The
    // engine is told not to bring connected files when a folder is among the items (`engine::run`),
    // since then they are copied by their own; a page that needs them runs on its own.
    if let Some((loose, rest)) = split_loose_pages(&op.items) {
        let (first, first_undo) = engine_settled(&op.with_items(rest), owner, progress, elevate);
        if !goes_on(&first) {
            return (first, first_undo);
        }
        let (then, then_undo) = engine_settled(&op.with_items(loose), owner, progress, elevate);
        return (and_then(first, then), first_undo.and(then_undo));
    }
    HIDE_PROGRESS.set(true);
    let done = perform_recorded(
        &op.op,
        owner,
        false,
        Some(Arc::clone(progress)),
        Some(op),
        elevate,
    );
    HIDE_PROGRESS.set(false);
    // The one place every copy and move meets the engine, so the one place what it can't take is
    // taken over (#1905, #2234). An elevated run is another process's: its failures are reported as
    // they are.
    let is_transfer = matches!(op.op, FileOp::Copy { .. } | FileOp::Move { .. });
    if !elevate && is_transfer && done.0.is_err() {
        return super::long_retry::complete(op, done, progress);
    }
    done
}

/// Whether `item` is a saved web page (the shell copies a folder with it).
fn is_page(item: &Placed) -> bool {
    item.source.extension().is_some_and(|ext| {
        ["htm", "html", "xhtml", "mht", "mhtml"]
            .iter()
            .any(|page| ext.eq_ignore_ascii_case(page))
    })
}

/// Whether another of `items` is beside the page `page` and named after it (`a_files`, `a files`):
/// its folder is chosen too, so the shell need not bring it. Names only, nothing is read.
fn has_companion(items: &[Placed], page: &Placed) -> bool {
    let (Some(folder), Some(stem)) = (page.source.parent(), page.source.file_stem()) else {
        return false;
    };
    let stem = stem.to_string_lossy().to_lowercase();
    items.iter().any(|other| {
        other.source != page.source
            && other
                .source
                .parent()
                .is_some_and(|p| arke_core::path::key(p) == arke_core::path::key(folder))
            && other
                .source
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .and_then(|n| {
                    n.strip_prefix(&stem)
                        .map(|rest| rest.starts_with(|c: char| c != '.'))
                })
                == Some(true)
    })
}

/// The saved pages among `items` whose folder isn't chosen, apart from the rest, when the rest
/// holds a folder (the only case the engine is told not to bring connected files); `None` when
/// the items run as one. Reads the disk only when a page is there to be kept apart.
fn split_loose_pages(items: &[Placed]) -> Option<(Vec<Placed>, Vec<Placed>)> {
    if !items.iter().any(is_page) {
        return None;
    }
    let (loose, rest): (Vec<Placed>, Vec<Placed>) = items
        .iter()
        .cloned()
        .partition(|item| is_page(item) && !has_companion(items, item));
    (!loose.is_empty() && rest.iter().any(|item| item.source.is_dir())).then_some((loose, rest))
}

/// Whether `placed` goes under its own name straight into the folder `dest`: what the fast paths
/// may take.
fn free_in(placed: &Placed, dest: &Path) -> bool {
    placed.landing == Landing::Free
        && arke_core::path::key(&placed.folder) == arke_core::path::key(dest)
}

/// A settled copy with fast copy on, or with items from WSL (windows/fast_copy.rs): Arke copies
/// what it can take of the items going under their own names into the destination, then the
/// engine copies the rest, so whatever it renames sees Arke's copies. Failures and undo are
/// merged.
fn copy_tracked(
    op: &SettledOp,
    dest: &Path,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    let (free, others): (Vec<&Placed>, Vec<&Placed>) =
        op.items.iter().partition(|item| free_in(item, dest));
    let sources: Vec<PathBuf> = free.iter().map(|item| item.source.clone()).collect();
    let fast = fast_copy::copy(&sources, dest, progress);
    finish_copy(op, dest, fast, &free, others, &mut |part| {
        // The engine reports its own work, starting from nothing.
        progress.reset_work();
        engine_settled(part, owner, progress, false)
    })
}

/// Runs a part of a settled copy through the engine.
type Engine<'a> = dyn FnMut(&SettledOp) -> (Result<OpOutcome, PlatformError>, EngineUndo) + 'a;

/// The rest of [`copy_tracked`] once Arke copied what it could (`fast`, of the items `free`): the
/// `engine` copies what Arke left and the `others`, then tries what Arke was refused
/// ([`retry_denied`]).
fn finish_copy(
    op: &SettledOp,
    dest: &Path,
    mut fast: fast_copy::Copied,
    free: &[&Placed],
    others: Vec<&Placed>,
    engine: &mut Engine<'_>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    if fast.cancelled {
        // Like the engine: what is copied stays, and undo removes it.
        let undo = fast_copy::merged_undo(&fast, dest, None);
        return (Ok(OpOutcome::Cancelled), undo);
    }
    let left: Vec<Placed> = fast
        .rest
        .iter()
        .filter_map(|(ix, _)| free.get(*ix).copied().cloned())
        .chain(others.into_iter().cloned())
        .collect();
    let (mut result, mut engine_undo) = if left.is_empty() {
        (Ok(OpOutcome::Done), EngineUndo::Recorded(None))
    } else {
        engine(&op.with_items(left))
    };
    if !fast.denied.is_empty() && goes_on(&result) {
        let (tried, created) = retry_denied(op, &fast.denied, engine);
        result = and_then(result, tried);
        fast.date_again();
        engine_undo = match created {
            Some(created) => {
                let others = fast.adopt(created);
                let others = (!others.is_empty()).then_some(Undo::Remove(others));
                engine_undo.and(EngineUndo::Recorded(others))
            }
            None => EngineUndo::Unrecorded,
        };
    }
    let undo = match engine_undo {
        EngineUndo::Recorded(engine) => fast_copy::merged_undo(&fast, dest, engine),
        // See EngineUndo::Unrecorded.
        EngineUndo::Unrecorded => None,
    };
    (with_failures(result, fast.failed), undo)
}

/// How many refused items the engine tries before the others ([`retry_denied`]).
const TRY_FIRST: usize = 16;

/// Has the `engine`, without administrator permission, copy what Windows refused Arke
/// ([`fast_copy::Denied`], #993, #2228), and only that: each refused item into the folder it was
/// going to, where nothing has its name. Permission is asked for only after this fails too. When it gets none
/// of the first few through, permission really is missing, and the others are reported as they
/// were refused instead of failing one by one a second time. Also returns what the engine made;
/// `None` when that went unrecorded ([`EngineUndo::Unrecorded`]).
fn retry_denied(
    op: &SettledOp,
    denied: &[fast_copy::Denied],
    engine: &mut Engine<'_>,
) -> (Result<OpOutcome, PlatformError>, Option<Vec<PathBuf>>) {
    let mut created = Some(Vec::new());
    let mut result = Ok(OpOutcome::Done);
    let (first, others) = denied.split_at(denied.len().min(TRY_FIRST));
    for part in [first, others] {
        if part.is_empty() {
            break;
        }
        let refused = || part.iter().map(|item| item.failure.clone()).collect();
        // Nothing got through before: no use trying the others.
        if !std::ptr::eq(part, first) && created.as_ref().is_some_and(Vec::is_empty) {
            result = with_failures(result, refused());
            break;
        }
        let items = part
            .iter()
            .map(|item| Placed {
                source: item.source.clone(),
                folder: item.folder.clone(),
                landing: Landing::Free,
            })
            .collect();
        let (tried, undo) = engine(&op.with_items(items));
        match undo {
            EngineUndo::Recorded(Some(Undo::Remove(made))) => {
                if let Some(created) = created.as_mut() {
                    created.extend(made);
                }
            }
            EngineUndo::Recorded(_) => {}
            EngineUndo::Unrecorded => created = None,
        }
        let tried = match tried {
            // It couldn't start: what Arke was told is what to report.
            Err(error) if !matches!(error, PlatformError::Items { .. }) => {
                log::info!("fast copy: Windows could not try the refused items: {error}");
                Err(PlatformError::Items { failed: refused() })
            }
            other => other,
        };
        result = and_then(result, tried);
        if !goes_on(&result) {
            break;
        }
    }
    log::info!(
        "fast copy: {} refused items handed to Windows, which made {}",
        denied.len(),
        created.as_ref().map_or(0, Vec::len)
    );
    (result, created)
}

/// A settled move: what is only a rename on one volume is renamed here (windows/fast_move.rs),
/// folder by folder, the rest goes through the engine. Then the folders whose items were moved
/// one by one into folders of the same names are removed when nothing is left in them.
fn move_tracked(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    let _watches = hold_watches(op);
    let mut fast = Vec::new();
    let mut left: Vec<Placed> = Vec::new();
    // The items going under their own names, by the folder they go into, in order.
    let mut groups: Vec<(PathBuf, Vec<&Placed>)> = Vec::new();
    for item in &op.items {
        if item.landing != Landing::Free {
            left.push(item.clone());
            continue;
        }
        match groups.iter_mut().find(|(folder, _)| free_in(item, folder)) {
            Some((_, group)) => group.push(item),
            None => groups.push((item.folder.clone(), vec![item])),
        }
    }
    for (folder, group) in groups {
        let sources: Vec<PathBuf> = group.iter().map(|item| item.source.clone()).collect();
        let renamed = fast_move::rename(&sources, &folder, progress);
        fast.extend(renamed.put_back);
        if renamed.cancelled {
            let undo = (!fast.is_empty()).then_some(Undo::PutBack(fast));
            remove_emptied(&op.emptied);
            return (Ok(OpOutcome::Cancelled), undo);
        }
        let rest: std::collections::HashSet<String> = renamed
            .rest
            .iter()
            .map(|p| arke_core::path::key(p))
            .collect();
        left.extend(
            group
                .into_iter()
                .filter(|item| rest.contains(&arke_core::path::key(&item.source)))
                .cloned(),
        );
    }
    let (result, undo) = if left.is_empty() {
        (Ok(OpOutcome::Done), EngineUndo::Recorded(None))
    } else {
        engine_settled(&op.with_items(left), owner, progress, false)
    };
    remove_emptied(&op.emptied);
    (result, with_fast(undo, fast))
}

/// Closes Arke's own folder watches inside what a settled operation takes away until the guard
/// drops: its items, and the folders a merging move empties and removes. A directory handle open
/// anywhere inside a folder, even one that shares delete, makes Windows refuse to move, rename or
/// delete the folder ("in use", #1131). See `arke_core::watches`.
fn hold_watches(op: &SettledOp) -> arke_core::watches::Hold<'static> {
    let emptied = op.emptied.iter().map(PathBuf::as_path);
    arke_core::watches::hold(op.op.leaving().into_iter().chain(emptied))
}

/// Removes each of `folders` (deepest first) that a move left empty, and tells the shell which
/// went. One that still holds anything (an item skipped or refused) stays as it is: only an empty
/// folder can be removed. One marked read-only, as Windows marks folders with an icon or a name of
/// their own, goes too, and keeps the mark when it stays.
fn remove_emptied(folders: &[PathBuf]) {
    let mut removed = Vec::new();
    let empty =
        |path: &Path| std::fs::read_dir(path).is_ok_and(|mut inside| inside.next().is_none());
    for folder in folders {
        let path = arke_core::path::verbatim(folder);
        let result = match std::fs::remove_dir(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && empty(&path) => {
                purge::remove_writable(&path, true, |p| std::fs::remove_dir(p))
            }
            other => other,
        };
        match result {
            Ok(()) => removed.push(shell_notify::Change::Removed {
                path: folder.clone(),
                is_dir: true,
            }),
            Err(error) => log::debug!("{} stays: {error}", folder.display()),
        }
    }
    shell_notify::tell(&removed);
}

/// `result` with the items kept back as too big for the Recycle Bin added to its failures. A
/// cancel, or a failure of the whole operation, stays what is reported; those items are still
/// where they were.
pub(super) fn with_too_big(
    result: Result<OpOutcome, PlatformError>,
    too_big: Vec<PathBuf>,
) -> Result<OpOutcome, PlatformError> {
    use arke_core::failure::FailReason;
    let big = too_big
        .into_iter()
        .map(|path| ItemFailure::new(path, FailReason::TooBigForBin, String::new()))
        .collect();
    with_failures(result, big)
}

/// `result` with `failed` added to its failures. A cancel, or a failure of the whole operation,
/// stays what is reported.
pub(super) fn with_failures(
    result: Result<OpOutcome, PlatformError>,
    failed: Vec<ItemFailure>,
) -> Result<OpOutcome, PlatformError> {
    if failed.is_empty() {
        return result;
    }
    match result {
        Ok(OpOutcome::Done) => Err(PlatformError::Items { failed }),
        Err(PlatformError::Items { failed: mut all }) => {
            all.extend(failed);
            Err(PlatformError::Items { failed: all })
        }
        other => other,
    }
}

/// Runs `op` as administrator (#586), after it failed for lack of permission. The system asks for
/// that permission (UAC) once, before anything runs, and the copy engine then runs in an elevated
/// server (`engine::Elevated`); a "no" comes back as a cancel. The engine shows no window of its
/// own (`FOF_NO_UI`): progress goes to `progress`, and setting `progress.cancel` stops it before
/// the next item, as for any operation Arke tracks. Arke has settled every name conflict
/// ([`SettledOp`]); a name taken after that stops the operation instead of being replaced
/// ([`guard`](super::guard)). Items that don't fit the Recycle Bin are asked about first, before
/// the system asks for permission, as in [`perform_tracked`]. Nothing is recorded to undo: putting the items back would
/// need the same permission.
///
/// The engine runs on a thread of its own, a single-threaded apartment ([`run_on_sta`]); this
/// waits for it. Background thread.
pub fn perform_elevated(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &Arc<crate::types::OpProgress>,
) -> Result<OpOutcome, PlatformError> {
    summarized(&op.op, progress, || (elevated(op, owner, progress), ())).0
}

/// [`perform_elevated`], without the summary.
fn elevated(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &Arc<crate::types::OpProgress>,
) -> Result<OpOutcome, PlatformError> {
    let mut too_big = Vec::new();
    let mut unsure = false;
    let going;
    let op = match &op.op {
        FileOp::Delete {
            paths,
            recycle: true,
        } => {
            let Some(sorted) = fast_recycle::Limits::default().sort(paths, progress) else {
                return Ok(OpOutcome::Cancelled);
            };
            let Some(kept) = ask_over(paths.len(), sorted.over, progress) else {
                return Ok(OpOutcome::Cancelled);
            };
            too_big = kept;
            unsure = !sorted.windows.is_empty();
            // The elevated engine runs once for all of them.
            let mut rest = sorted.windows;
            rest.extend(sorted.fits.into_iter().map(|item| item.path));
            if rest.is_empty() {
                return with_too_big(Ok(OpOutcome::Done), too_big);
            }
            going = SettledOp::plain(FileOp::Delete {
                paths: rest,
                recycle: true,
            });
            &going
        }
        _ => op,
    };
    let _watches = hold_watches(op);
    let is_transfer = matches!(op.op, FileOp::Copy { .. } | FileOp::Move { .. });
    if is_transfer && op.items.is_empty() {
        // Every item was skipped when its name was settled: nothing to ask permission for.
        remove_emptied(&op.emptied);
        return Ok(OpOutcome::Done);
    }
    let progress = Arc::clone(progress);
    let result = run_on_sta(move || -> Result<OpOutcome, PlatformError> {
        // Held across every part, so the elevated server (and its proxies) outlive them all.
        let _com = Com::init()?;
        // The system asks here, once, before anything runs. Declared after `_com`: dropped first.
        // SAFETY: COM is initialized on this thread until `_com` drops.
        let _elevated = match unsafe { Elevated::begin(owner) } {
            Ok(elevated) => elevated,
            // The user said no, or the prompt went away without an answer (ended, timed out):
            // nothing ran, as with Cancel, and the card asks again.
            Err(e) => {
                if e.code() != ERROR_CANCELLED.to_hresult() {
                    log::warn!("elevation: the prompt ended without an answer: {e}");
                }
                progress
                    .refused
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                return Ok(OpOutcome::Cancelled);
            }
        };
        progress
            .approved
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if is_transfer {
            let (result, _) = engine_settled(op, owner, &progress, true);
            remove_emptied(&op.emptied);
            result
        } else {
            // This thread ends with the operation, and the setting with it.
            WINDOWS_ASKS.set(unsure);
            perform_recorded(&op.op, owner, false, Some(progress), Some(op), true).0
        }
    })
    .unwrap_or_else(|e| Err(e.into()));
    with_too_big(result, too_big)
}

/// How to undo moving `from` to `now`.
pub(super) fn put_back(from: &Path, now: &Path) -> Option<PutBack> {
    Some(PutBack {
        now: now.to_string_lossy().into_owned(),
        parent: from.parent()?.to_path_buf(),
        name: from.file_name()?.to_string_lossy().into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use arke_core::failure::FailReason;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};

    use super::*;
    use crate::types::OpProgress;
    use crate::windows::fast_copy::{REFUSED, WITH_EAS};

    type Ran = (Result<OpOutcome, PlatformError>, Option<Undo>);

    /// `src` and `dst` in a temp folder of their own, deleted with it, and that folder's path: by
    /// its 8.3 name where it has one (as %TEMP% itself can be), while the engine reports what it
    /// made by long names.
    struct Place(
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
        PathBuf,
    );

    impl Place {
        fn new() -> Self {
            let dir = tempfile::Builder::new()
                .prefix("arke-test-refused-")
                .tempdir()
                .unwrap();
            fs::create_dir(dir.path().join("src")).unwrap();
            fs::create_dir(dir.path().join("dst")).unwrap();
            let path = crate::windows::long_path::short_form(dir.path())
                .unwrap_or_else(|| dir.path().to_path_buf());
            Self(dir, path)
        }

        fn src(&self, rel: &str) -> PathBuf {
            self.1.join("src").join(rel)
        }

        fn dst(&self, rel: &str) -> PathBuf {
            self.1.join("dst").join(rel)
        }

        fn file(&self, rel: &str) -> PathBuf {
            let path = self.src(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, rel).unwrap();
            path
        }

        /// Copies `sources` to `dst` as [`copy_tracked`] does, on whatever disk %TEMP% is on.
        fn copy(&self, sources: Vec<PathBuf>, engine: &mut Engine<'_>) -> Ran {
            let dest = self.1.join("dst");
            let progress = OpProgress::default();
            let fast = fast_copy::copy_with(&sources, &dest, &progress, false, true);
            let op = SettledOp::unchecked(FileOp::Copy {
                sources,
                dest: dest.clone(),
            });
            let free: Vec<&Placed> = op.items.iter().collect();
            finish_copy(&op, &dest, fast, &free, Vec::new(), engine)
        }
    }

    /// The Windows engine, which the test refusal doesn't reach.
    fn windows(part: &SettledOp) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
        engine_settled(part, None, &Arc::new(OpProgress::default()), false)
    }

    /// #993: what Arke alone is refused goes through Windows, only that, and the copy ends as if
    /// nothing had happened: complete, dated, and undone by its top-level copies in order.
    #[test]
    fn what_arke_is_refused_windows_copies() {
        let at = Place::new();
        let inner = format!(r"tree\sub\{REFUSED}.txt");
        let folder = format!(r"tree\{REFUSED}-folder\deep\b.txt");
        let sources = vec![
            at.file("a.txt"),
            at.file(&format!("{REFUSED}.txt")),
            at.src("tree"),
            at.file("z.txt"),
        ];
        at.file(&inner);
        at.file(&folder);
        at.file(r"tree\sub\plain.txt");
        // Long ago, so a folder that keeps the time it got its last item shows.
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_hours(416_666);
        for rel in [r"tree\sub", "tree"] {
            use std::os::windows::fs::OpenOptionsExt as _;
            fs::OpenOptions::new()
                .access_mode(FILE_WRITE_ATTRIBUTES.0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(at.src(rel))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let mut asked = Vec::new();
        let (result, undo) = at.copy(sources, &mut |part| {
            asked.extend(part.items.iter().map(|item| item.source.clone()));
            windows(part)
        });
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        asked.sort();
        let mut refused = vec![
            at.src(&format!("{REFUSED}.txt")),
            at.src(&inner),
            at.src(&format!(r"tree\{REFUSED}-folder")),
        ];
        refused.sort();
        assert_eq!(asked, refused, "only what was refused, each once");
        for rel in [&inner, &folder, r"tree\sub\plain.txt", "a.txt", "z.txt"] {
            assert_eq!(fs::read_to_string(at.dst(rel)).unwrap(), *rel);
        }
        for rel in ["tree", r"tree\sub"] {
            let now = fs::metadata(at.dst(rel)).unwrap().modified().unwrap();
            assert_eq!(now, old, "{rel} keeps its time");
        }
        assert_eq!(
            undo,
            Some(Undo::Remove(vec![
                at.dst("a.txt"),
                at.dst(&format!("{REFUSED}.txt")),
                at.dst("tree"),
                at.dst("z.txt"),
            ]))
        );
    }

    /// #2228: a file refused for extended attributes its destination doesn't keep goes through
    /// Windows, which leaves them behind; a folder is made without them here.
    #[test]
    fn what_is_refused_for_its_extended_attributes_is_copied() {
        let at = Place::new();
        let file = format!("{WITH_EAS}.txt");
        let inner = format!(r"{WITH_EAS}-folder\{WITH_EAS}-inner.txt");
        let sources = vec![at.file(&file), at.src(&format!("{WITH_EAS}-folder"))];
        at.file(&inner);
        let mut asked = 0;
        let (result, undo) = at.copy(sources, &mut |part| {
            asked += part.items.len();
            windows(part)
        });
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert_eq!(asked, 2, "the files only");
        for rel in [&file, &inner] {
            assert_eq!(fs::read_to_string(at.dst(rel)).unwrap(), *rel);
        }
        assert_eq!(
            undo,
            Some(Undo::Remove(vec![
                at.dst(&file),
                at.dst(&format!("{WITH_EAS}-folder")),
            ]))
        );
    }

    /// Where Windows is refused too, every item is reported once and the engine asked once, not
    /// for each of them.
    #[test]
    fn a_real_refusal_is_reported_once() {
        let at = Place::new();
        let sources: Vec<PathBuf> = (0..TRY_FIRST + 9)
            .map(|n| at.file(&format!("{REFUSED}{n:02}.txt")))
            .chain([at.file("fine.txt")])
            .collect();
        let mut asked = Vec::new();
        let (result, undo) = at.copy(sources, &mut |part| {
            asked.push(part.items.len());
            let failed = part
                .items
                .iter()
                .map(|item| {
                    ItemFailure::new(item.source.clone(), FailReason::AccessDenied, String::new())
                })
                .collect();
            (
                Err(PlatformError::Items { failed }),
                EngineUndo::Recorded(None),
            )
        });
        assert_eq!(asked, [TRY_FIRST]);
        let Err(PlatformError::Items { failed }) = result else {
            panic!("{result:?}");
        };
        let paths: std::collections::HashSet<&PathBuf> = failed.iter().map(|f| &f.path).collect();
        assert_eq!((failed.len(), paths.len()), (TRY_FIRST + 9, TRY_FIRST + 9));
        assert!(failed.iter().all(|f| f.reason == FailReason::AccessDenied));
        assert_eq!(undo, Some(Undo::Remove(vec![at.dst("fine.txt")])));
    }

    /// A cancel while Windows tries what was refused ends the copy; what is there can be undone.
    /// A file someone else put there meanwhile is neither replaced nor taken for a copy.
    #[test]
    fn a_retry_can_be_cancelled_and_never_takes_a_name() {
        let at = Place::new();
        let refused = format!("{REFUSED}.txt");
        let sources = vec![at.file("a.txt"), at.file(&refused)];
        let mut asked = 0;
        let (result, undo) = at.copy(sources.clone(), &mut |_| {
            asked += 1;
            (Ok(OpOutcome::Cancelled), EngineUndo::Recorded(None))
        });
        assert!(matches!(result, Ok(OpOutcome::Cancelled)));
        assert_eq!(asked, 1);
        assert_eq!(undo, Some(Undo::Remove(vec![at.dst("a.txt")])));

        fs::remove_file(at.dst("a.txt")).unwrap();
        let (result, undo) = at.copy(sources, &mut |part| {
            fs::write(at.dst(&refused), "theirs").unwrap();
            windows(part)
        });
        assert!(
            matches!(&result, Err(PlatformError::Items { failed })
                if !failed.is_empty() && failed.iter().all(|f| f.reason == FailReason::NameTaken)),
            "{result:?}"
        );
        assert_eq!(fs::read_to_string(at.dst(&refused)).unwrap(), "theirs");
        assert_eq!(undo, Some(Undo::Remove(vec![at.dst("a.txt")])));
    }

    /// A finished delete leaves one summary line on its progress for the app to log, naming the
    /// path that ran it.
    #[test]
    fn a_finished_operation_leaves_its_summary_on_the_progress() {
        let at = Place::new();
        let file = at.file("a.txt");
        let progress = Arc::new(OpProgress::default());
        let op = FileOp::Delete {
            paths: vec![file.clone()],
            recycle: false,
        };
        let (result, _) = perform_tracked(&op, None, &progress);
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert!(!file.exists());
        let line = progress.log.take_line().unwrap();
        assert!(line.starts_with("summary: 1 item"), "{line}");
        assert!(line.contains(" via purge"), "{line}");
        assert_eq!(progress.log.take_line(), None, "given once");
    }

    /// When the engine didn't take the progress sink, an operation it shared with Arke's own
    /// fast path is not offered for undo, not even the fast part; recorded parts still merge.
    #[test]
    fn unrecorded_engine_part_makes_the_operation_not_undoable() {
        let item = |name: &str| PutBack {
            now: format!(r"C:\dst\{name}"),
            parent: PathBuf::from(r"C:\src"),
            name: name.to_owned(),
        };
        assert_eq!(with_fast(EngineUndo::Unrecorded, vec![item("fast")]), None);
        assert_eq!(with_fast(EngineUndo::Unrecorded, Vec::new()), None);
        assert_eq!(EngineUndo::Unrecorded.recorded(), None);
        assert_eq!(
            with_fast(EngineUndo::Recorded(None), vec![item("fast")]),
            Some(Undo::PutBack(vec![item("fast")]))
        );
        assert_eq!(
            with_fast(
                EngineUndo::Recorded(Some(Undo::PutBack(vec![item("engine")]))),
                vec![item("fast")]
            ),
            Some(Undo::PutBack(vec![item("engine"), item("fast")]))
        );
    }
}
