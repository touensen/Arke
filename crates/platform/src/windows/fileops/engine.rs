// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Running an operation through `IFileOperation`, the copy engine: queuing its items, the flags
//! that keep the engine from asking about names Arke has settled, what is done here instead of
//! by the engine (paths past `MAX_PATH`), and turning what the progress sink recorded into
//! failures and an undo.

use std::path::{Path, PathBuf};

use arke_core::wide;
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    BIND_OPTS, BIND_OPTS3, CLSCTX_ALL, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoGetObject,
    IClassFactory,
};
use windows::Win32::System::SystemServices::SFGAO_FOLDER;
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FOFX_REQUIREELEVATION, FileOperation, IFileOperation,
    IFileOperationProgressSink, IShellItem, SHCreateItemFromParsingName,
};
use windows::core::{Interface as _, PCWSTR};

use super::recorder::{CancelWindow, Done, Recorder};
use super::{
    COPYENGINE_E_USER_CANCELLED, Com, Guard, HIDE_PROGRESS, TopItems, WINDOWS_ASKS, explain,
    failures, message, shell_item,
};
use crate::error::PlatformError;
use crate::types::WindowRef;
use crate::types::{FileOp, ItemFailure, Landing, OpOutcome, PutBack, SettledOp, Undo};
use crate::windows::stuck_io::{Cutter, IoThreads};
use crate::windows::{long_path, shell_notify};

/// Turns completed items into undo steps.
fn undo_from(done: Vec<Done>) -> Option<Undo> {
    if done.is_empty() {
        return None;
    }
    if done.iter().all(|d| matches!(d, Done::Created(_))) {
        return Some(Undo::Remove(
            done.into_iter()
                .filter_map(|d| match d {
                    Done::Created(p) => Some(p),
                    Done::Relocated { .. } => None,
                })
                .collect(),
        ));
    }
    let items: Vec<PutBack> = done
        .into_iter()
        .filter_map(|d| match d {
            Done::Relocated { from, now } => Some(PutBack {
                now,
                parent: from.parent()?.to_path_buf(),
                name: from.file_name()?.to_string_lossy().into_owned(),
            }),
            Done::Created(_) => None,
        })
        .collect();
    (!items.is_empty()).then_some(Undo::PutBack(items))
}

/// What the copy engine's part of an operation leaves to undo.
pub(super) enum EngineUndo {
    /// Recorded item by item by the progress sink (`None`: nothing to undo).
    Recorded(Option<Undo>),
    /// The engine didn't take the progress sink, so what it did is unknown: the operation can't
    /// be undone, not even the part Arke did itself.
    Unrecorded,
}

impl EngineUndo {
    pub(super) fn recorded(self) -> Option<Undo> {
        match self {
            Self::Recorded(undo) => undo,
            Self::Unrecorded => None,
        }
    }

    /// The undo of two parts of one operation run one after the other.
    pub(super) fn and(self, then: Self) -> Self {
        match (self, then) {
            (Self::Unrecorded, _) | (_, Self::Unrecorded) => Self::Unrecorded,
            (Self::Recorded(None), other) | (other, Self::Recorded(None)) => other,
            (Self::Recorded(Some(Undo::Remove(mut a))), Self::Recorded(Some(Undo::Remove(b)))) => {
                a.extend(b);
                Self::Recorded(Some(Undo::Remove(a)))
            }
            (
                Self::Recorded(Some(Undo::PutBack(mut a))),
                Self::Recorded(Some(Undo::PutBack(b))),
            ) => {
                a.extend(b);
                Self::Recorded(Some(Undo::PutBack(a)))
            }
            // One part created items and the other moved them: no single undo does both.
            (Self::Recorded(Some(_)), Self::Recorded(Some(_))) => Self::Unrecorded,
        }
    }
}

/// Runs `op` through the copy engine with the [`Recorder`] as its progress sink. `settled`: where
/// the items of a copy or move land (a copy or move without it goes under the items' own names,
/// [`SettledOp::unchecked`]), or for another operation run as administrator, that operation.
/// `elevate`: run it as administrator ([`perform_elevated`](super::perform_elevated)).
pub(super) fn perform_recorded(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
    progress: Option<std::sync::Arc<crate::types::OpProgress>>,
    settled: Option<&SettledOp>,
    elevate: bool,
) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
    let unchecked;
    let settled = match settled {
        None if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) => {
            unchecked = SettledOp::unchecked(op.clone());
            Some(&unchecked)
        }
        other => other,
    };
    let recycled = match op {
        FileOp::Delete {
            paths,
            recycle: true,
        } => Some(paths.as_slice()),
        _ => None,
    };
    // The engine reports items past `MAX_PATH` by their 8.3 names: recycled ones, and moved ones
    // (#645), whose undo would otherwise put them back under those names.
    let shorts = match (recycled, settled) {
        (Some(paths), _) => short_forms(paths.iter().map(PathBuf::as_path)),
        (None, Some(settled)) if settled.is_move() => {
            short_forms(settled.items.iter().map(|item| item.source.as_path()))
        }
        _ => Vec::new(),
    };
    let top = match op {
        // A permanent delete run as administrator goes through the engine too (Arke's own walk
        // can't), which also reports what is inside each item.
        FileOp::Delete { paths, .. } if recycled.is_some() || elevate => {
            Some(TopItems::new(paths, &shorts))
        }
        _ => None,
    };
    // A copy or move always: the engine asks about nothing (`run`), so every target is checked.
    // Run as administrator, an operation whose names the engine doesn't settle by renaming.
    // A rename too, before the engine would ask: Arke says itself what it can do instead (#2150).
    let guard = match op {
        FileOp::Rename { .. } => Some(Guard::new(Vec::new())),
        _ => settled.and_then(|settled| match &settled.op {
            FileOp::Copy { .. } | FileOp::Move { .. } => Some(Guard::new(settled.replaced.clone())),
            _ if elevate && !settled.renames_on_collision() => Some(Guard::new(Vec::new())),
            _ => None,
        }),
    };
    if let Some(progress) = &progress {
        progress.log.ran(if elevate {
            "copy engine (admin)"
        } else {
            "copy engine"
        });
    }
    let cancel = progress.clone();
    let recorder: IFileOperationProgressSink = Recorder {
        done: std::cell::RefCell::new(Vec::new()),
        progress,
        failed: std::cell::RefCell::new(Vec::new()),
        top,
        guard,
    }
    .into();
    let mut failed = Vec::new();
    let mut unrecorded = false;
    let mut direct = Vec::new();
    // Run as administrator, everything goes through the engine: only it runs elevated.
    let engine_part = if elevate {
        Some(std::borrow::Cow::Borrowed(op))
    } else {
        direct_part(op, cancel.as_deref(), &mut direct, &mut failed)
    };
    let result = match engine_part {
        Some(part) => run(
            &part,
            owner,
            silent,
            Some(&recorder),
            &mut failed,
            &mut unrecorded,
            settled,
            elevate,
        ),
        None => Ok(OpOutcome::Done),
    };
    // SAFETY: recorder wraps the Recorder created above on this thread; as_impl returns it.
    let sink = unsafe { windows::core::AsImpl::<Recorder>::as_impl(&recorder) };
    let mut done = direct;
    done.extend(sink.done.take());
    failed.extend(failures(sink.failed.take()));
    long_names_back(&shorts, &mut done);
    if let Some(paths) = recycled {
        let cancelled = cancel.is_some_and(|p| p.cancel.load(std::sync::atomic::Ordering::Relaxed));
        if matches!(result, Ok(OpOutcome::Cancelled)) && !cancelled {
            bad_names_inside(paths, &done, &mut failed);
        }
    }
    explain(&mut failed);
    // With Arke's own progress there is no error UI (FOF_NOERRORUI); report failures at the end.
    // An item refused because its name was taken stops the engine, which may then report the
    // whole operation as failed: what was refused is what to report.
    let refused = failed
        .iter()
        .any(|f| f.reason == arke_core::failure::FailReason::NameTaken);
    let result = match result {
        Ok(_) if !failed.is_empty() => Err(PlatformError::Items { failed }),
        Err(_) if refused => Err(PlatformError::Items { failed }),
        other => other,
    };
    if unrecorded {
        return (result, EngineUndo::Unrecorded);
    }
    (result, EngineUndo::Recorded(undo_from(done)))
}

/// Copies the items of `data`, the clipboard's data object, into `dest` through the copy engine,
/// with the [`Recorder`] as its progress sink, as File Explorer's paste does (#678).
///
/// For the files a virtual machine's tools put on the clipboard: they list paths that aren't
/// there (just a name, or a folder of theirs that is still empty), and bring the files over only
/// once the copy engine takes the data object itself. Nothing else does it: reading the list,
/// asking for the data, saying the paste happened or copying the listed paths (fast copy, or the
/// engine given the paths). Handed the data object, the engine gets them, and runs as any copy
/// here does: Arke's progress, no window of its own. A name already taken gets a new one, as
/// Arke can't settle names it only learns as they land.
pub(super) fn perform_data_object(
    data: &windows::Win32::System::Com::IDataObject,
    dest: &Path,
    owner: Option<WindowRef>,
    progress: std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
    let recorder: IFileOperationProgressSink = Recorder {
        done: std::cell::RefCell::new(Vec::new()),
        progress: Some(progress),
        failed: std::cell::RefCell::new(Vec::new()),
        top: None,
        guard: None,
    }
    .into();
    let mut unrecorded = false;
    let result = (|| {
        let _com = Com::init()?;
        // SAFETY: COM is initialized on this thread.
        let fo: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }?;
        let items: windows::core::IUnknown = data.cast()?;
        // SAFETY: valid interfaces that outlive the call.
        unsafe { fo.CopyItems(&items, &shell_item(dest)?) }?;
        // SAFETY: valid interfaces; the sink stays registered until Unadvise below.
        let cookie = unsafe { fo.Advise(&recorder) }
            .inspect_err(|e| {
                log::warn!("copy engine didn't take the progress sink: {e}");
                unrecorded = true;
            })
            .ok();
        // SAFETY: the sink is a Recorder of this process.
        unsafe { cancel_anytime(&fo, &recorder) };
        // SAFETY: COM is initialized on this thread and fo was created on it.
        let result = unsafe {
            finish(
                &fo,
                FOF_RENAMEONCOLLISION | FOF_NOCONFIRMMKDIR,
                owner,
                false,
                false,
            )
        };
        if let Some(cookie) = cookie {
            // SAFETY: the cookie came from Advise on this operation.
            let _ = unsafe { fo.Unadvise(cookie) };
        }
        result
    })();
    // SAFETY: recorder wraps the Recorder created above on this thread; as_impl returns it.
    let sink = unsafe { windows::core::AsImpl::<Recorder>::as_impl(&recorder) };
    let done = sink.done.take();
    let mut failed = failures(sink.failed.take());
    explain(&mut failed);
    let result = match result {
        Ok(_) if !failed.is_empty() => Err(PlatformError::Items { failed }),
        other => other,
    };
    if unrecorded {
        return (result, EngineUndo::Unrecorded);
    }
    (result, EngineUndo::Recorded(undo_from(done)))
}

/// A recycled item's key for [`long_names_back`]: its folder in long form ([`arke_core::path::key`])
/// plus its own name, lowercased. The folder still exists after the item is gone, so it can be
/// expanded, and any mix of short and long folder names (a temp folder like `RUNNER~1`) compares
/// equal.
pub(super) fn recycled_key(folder: &Path, name: &std::ffi::OsStr) -> (String, String) {
    (
        arke_core::path::key(&long_form(folder)),
        name.to_string_lossy().to_lowercase(),
    )
}

/// `path` with every 8.3 component expanded, or as given when that fails.
pub(crate) fn long_form(path: &Path) -> PathBuf {
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    let wide = windows::core::HSTRING::from(arke_core::path::verbatim(path).as_os_str());
    let mut buf = vec![0u16; 32_768];
    // SAFETY: `wide` is NUL-terminated and buf is writable for its whole length.
    let len = unsafe { GetLongPathNameW(&wide, Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return path.to_path_buf();
    }
    arke_core::path::unverbatim(&PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Short (8.3) names of items whose paths are past `MAX_PATH`, which the copy engine reports
/// recycled and moved items by. Mapped back with [`long_names_back`] so undo restores the real
/// names. Costs nothing more than a length count for a path that fits.
fn short_forms<'a>(paths: impl Iterator<Item = &'a Path>) -> Vec<((String, String), PathBuf)> {
    paths
        .filter(|p| arke_core::path::over_max_path(p))
        .filter_map(|path| {
            let folder = path.parent()?;
            let short = long_path::short_form(path)?;
            let name = short.file_name()?.to_os_string();
            Some((recycled_key(folder, &name), path.to_path_buf()))
        })
        .collect()
}

/// Replaces short (8.3) origins of recycled or moved items with the paths that were asked for.
fn long_names_back(shorts: &[((String, String), PathBuf)], done: &mut [Done]) {
    if shorts.is_empty() {
        return;
    }
    for item in done {
        if let Done::Relocated { from, .. } = item {
            let from_plain = arke_core::path::unverbatim(from);
            let (Some(folder), Some(name)) = (from_plain.parent(), from_plain.file_name()) else {
                continue;
            };
            let key = recycled_key(folder, name);
            if let Some((_, long)) = shorts.iter().find(|(short, _)| *short == key) {
                from.clone_from(long);
            }
        }
    }
}

/// What of `op` is done here rather than by the engine: a rename, a new folder or a new file whose
/// path is past `MAX_PATH` (#645). The shell can't take such a path on a share at all, and on a
/// drive the engine works by 8.3 names and reports the item by them, so its undo would bring back
/// the 8.3 name. Done here by the file system with `\\?\` paths ([`long_path`]), each as the
/// engine would do it: nothing is replaced, and what fails is reported with the rest, and the shell
/// is told what was done ([`shell_notify`]). Returns what is left for the engine, `None` when
/// nothing is; for an operation with no such path, all of it.
fn direct_part<'a>(
    op: &'a FileOp,
    progress: Option<&crate::types::OpProgress>,
    done: &mut Vec<Done>,
    failed: &mut Vec<ItemFailure>,
) -> Option<std::borrow::Cow<'a, FileOp>> {
    use arke_core::path::over_max_path;
    use std::borrow::Cow;
    let long = |path: &Path, name: &str| {
        over_max_path(path) || path.parent().is_some_and(|p| over_max_path(&p.join(name)))
    };
    let mut changes = Vec::new();
    let rest = match op {
        FileOp::Rename { path, new_name } if long(path, new_name) => {
            direct_rename(path, new_name, progress, done, failed, &mut changes);
            None
        }
        FileOp::RenameMany { items } if items.iter().any(|(p, n)| long(p, n)) => {
            let mut rest = Vec::new();
            for (path, new_name) in items {
                if long(path, new_name) {
                    direct_rename(path, new_name, progress, done, failed, &mut changes);
                } else {
                    rest.push((path.clone(), new_name.clone()));
                }
            }
            (!rest.is_empty()).then_some(Cow::Owned(FileOp::RenameMany { items: rest }))
        }
        FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name }
            if over_max_path(&parent.join(name)) =>
        {
            let path = parent.join(name);
            let folder = matches!(op, FileOp::NewFolder { .. });
            match long_path::create(&path, folder) {
                Ok(change) => {
                    changes.push(change);
                    done.push(Done::Created(path));
                    if let Some(p) = progress {
                        p.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Err(error) => failed.push(ItemFailure::new(
                    path,
                    arke_core::failure::from_io(&error),
                    error.to_string(),
                )),
            }
            None
        }
        _ => Some(Cow::Borrowed(op)),
    };
    shell_notify::tell(&changes);
    rest
}

/// Renames `path` to `new_name` in its folder with `\\?\` paths ([`direct_part`]); what it did
/// goes to `changes`, for the shell.
fn direct_rename(
    path: &Path,
    new_name: &str,
    progress: Option<&crate::types::OpProgress>,
    done: &mut Vec<Done>,
    failed: &mut Vec<ItemFailure>,
    changes: &mut Vec<shell_notify::Change>,
) {
    let Some(folder) = path.parent() else {
        return;
    };
    let target = folder.join(new_name);
    match long_path::rename(path, &target) {
        Ok(change) => {
            changes.push(change);
            done.push(Done::Relocated {
                from: path.to_path_buf(),
                now: target.to_string_lossy().into_owned(),
            });
            if let Some(p) = progress {
                p.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        Err(error) => failed.push(
            ItemFailure::new(
                path.to_path_buf(),
                arke_core::failure::from_hresult(error.code().0),
                message(&error),
            )
            .with_code(error.code().0.cast_unsigned()),
        ),
    }
}

/// Entries looked at, at most, when finding out why a folder couldn't be recycled.
const SCAN_MAX: usize = 20_000;

/// The copy engine gives up on a folder holding names it can't handle (`x.`, `con`) and reports
/// the whole operation as cancelled, with no error. When the user didn't cancel, finds such
/// folders among those not recycled so the report says why.
fn bad_names_inside(paths: &[PathBuf], done: &[Done], failed: &mut Vec<ItemFailure>) {
    for path in paths {
        let recycled = done
            .iter()
            .any(|d| matches!(d, Done::Relocated { from, .. } if from == path));
        if recycled || failed.iter().any(|f| f.path == *path) {
            continue;
        }
        if holds_bad_name(&arke_core::path::verbatim(path)) {
            failed.push(ItemFailure::new(
                path.clone(),
                arke_core::failure::FailReason::BadNameInside,
                String::new(),
            ));
        }
    }
}

/// Whether the folder at `root` (a `\\?\` path) holds an item the shell can't handle.
fn holds_bad_name(root: &Path) -> bool {
    let mut dirs = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > SCAN_MAX {
                return false;
            }
            if entry
                .file_name()
                .to_str()
                .is_some_and(arke_core::path::shell_unsafe_name)
            {
                return true;
            }
            if entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
            {
                dirs.push(entry.path());
            }
        }
    }
    false
}

/// Whether the shell item is a folder, as the shell's own attributes say (read from what it
/// already holds: no look at the disk).
fn is_folder(item: &IShellItem) -> bool {
    // SAFETY: a valid interface.
    unsafe { item.GetAttributes(SFGAO_FOLDER) }
        .is_ok_and(|attributes| attributes.0 & SFGAO_FOLDER.0 != 0)
}

/// Why a path to delete couldn't even be handed to the copy engine; `None` when it is already
/// gone (deleted meanwhile, which counts as done).
fn unqueued(path: &Path, error: &windows::core::Error) -> Option<ItemFailure> {
    use arke_core::failure::FailReason;
    if std::fs::symlink_metadata(arke_core::path::verbatim(path))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    let reason = arke_core::failure::from_hresult(error.code().0);
    // It exists, so "not found" or "bad device" means the shell can't parse its name.
    let bad_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(arke_core::path::shell_unsafe_name)
        || reason == FailReason::Gone
        || error.code() == windows::Win32::Foundation::ERROR_BAD_DEVICE.to_hresult()
        || error.code() == windows::Win32::Foundation::ERROR_INVALID_NAME.to_hresult();
    Some(
        ItemFailure::new(
            path.to_path_buf(),
            if bad_name {
                FailReason::BadName
            } else {
                reason
            },
            message(error),
        )
        .with_code(error.code().0.cast_unsigned()),
    )
}

/// Runs `op` through the copy engine. Items to delete that the engine can't even take (their
/// names, say) go to `skipped` while the rest still run; items already gone are left out.
/// `unrecorded` is set when the engine ran without taking `sink`, so the sink saw none of it.
/// `settled`: for a copy or move, where its items land (without it, under their own names into
/// the destination); `elevate`: run as administrator.
#[expect(
    clippy::too_many_lines,
    reason = "each kind of operation queued in turn"
)]
pub(super) fn run(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
    sink: Option<&IFileOperationProgressSink>,
    skipped: &mut Vec<ItemFailure>,
    unrecorded: &mut bool,
    settled: Option<&SettledOp>,
    elevate: bool,
) -> Result<OpOutcome, PlatformError> {
    let _com = Com::init()?;
    let fo: IFileOperation = if elevate {
        // SAFETY: COM is initialized on this thread.
        unsafe { elevated_engine(owner) }?
    } else {
        // SAFETY: COM is initialized on this thread.
        unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }?
    };
    let mut flags = if silent {
        FOF_NO_UI
    } else {
        FILEOPERATION_FLAGS(0)
    };
    // IFileOperation arguments below are valid interfaces or wide strings that outlive the
    // calls; per-item sinks are always None.
    match op {
        FileOp::Copy { .. } | FileOp::Move { .. } => {
            let unchecked;
            let settled = if let Some(settled) = settled {
                settled
            } else {
                unchecked = SettledOp::unchecked(op.clone());
                &unchecked
            };
            let is_copy = matches!(op, FileOp::Copy { .. });
            flags |= settled_flags(settled);
            if settled.items.is_empty() {
                return Ok(OpOutcome::Done);
            }
            let mut folder: Option<(&Path, IShellItem)> = None;
            let mut has_folder = false;
            for placed in &settled.items {
                let item = shell_item(&placed.source)?;
                has_folder = has_folder || is_folder(&item);
                // Most items go into the same folder as the one before.
                let known = folder
                    .as_ref()
                    .filter(|(path, _)| *path == placed.folder.as_path())
                    .map(|(_, into)| into.clone());
                let into = if let Some(into) = known {
                    into
                } else {
                    let into = shell_item(&placed.folder)?;
                    folder = Some((placed.folder.as_path(), into.clone()));
                    into
                };
                // "Keep both": the free name Arke picked. An item past `MAX_PATH` may be handed
                // over by its 8.3 name (`shell_item`): it keeps its own (#645).
                let new_name = placed
                    .new_name()
                    .map(wide)
                    .or_else(|| own_name_if_shortened(&placed.source).map(wide));
                let name = new_name
                    .as_ref()
                    .map_or_else(PCWSTR::null, |n| PCWSTR(n.as_ptr()));
                if is_copy {
                    // SAFETY: valid interfaces, a null or live wide string; no per-item sink.
                    unsafe { fo.CopyItem(&item, &into, name, None) }
                } else {
                    // SAFETY: valid interfaces, a null or live wide string; no per-item sink.
                    unsafe { fo.MoveItem(&item, &into, name, None) }
                }?;
            }
            // A saved web page (`a.html` with `a_files`) is copied by the shell as a group: the
            // folder goes along with the page, before the engine reaches it as an item of its
            // own, and then its name is taken (#2310). Where a folder is among the items, the
            // folder's contents are listed one by one, so nothing is left to bring along. A page
            // alone still takes its folder with it.
            if has_folder {
                flags |= FOF_NO_CONNECTED_ELEMENTS;
            }
        }
        FileOp::Delete { paths, recycle } => {
            if *recycle {
                // Arke hands over only what fits its drive's bin (`Limits::take`). Where it can't
                // tell, Windows asks before deleting anything for good, as in File Explorer
                // (`WINDOWS_ASKS`), instead of doing it without a word (#586, #1132).
                flags |= FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING;
            } else {
                // Arke has already confirmed the permanent delete.
                flags |= FOF_NOCONFIRMATION;
            }
            let mut queued = 0usize;
            for path in paths {
                let w = wide(path.as_os_str());
                // SAFETY: w is a NUL-terminated wide string that outlives the call.
                let item = unsafe {
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None)
                };
                match item {
                    Ok(item) => {
                        // SAFETY: a valid interface; no per-item sink.
                        unsafe { fo.DeleteItem(&item, None) }?;
                        queued += 1;
                    }
                    Err(error) => skipped.extend(unqueued(path, &error)),
                }
            }
            if queued == 0 {
                return Ok(OpOutcome::Done);
            }
        }
        FileOp::Rename { path, new_name } => {
            let name = wide(new_name);
            // SAFETY: a valid interface and a live wide string; no per-item sink.
            unsafe { fo.RenameItem(&shell_item(path)?, PCWSTR(name.as_ptr()), None) }?;
        }
        FileOp::RenameMany { items } => {
            for (path, new_name) in items {
                let name = wide(new_name);
                // SAFETY: a valid interface and a live wide string; no per-item sink.
                unsafe { fo.RenameItem(&shell_item(path)?, PCWSTR(name.as_ptr()), None) }?;
            }
        }
        FileOp::NewFolder { parent, name } => {
            if elevate && settled.is_some_and(SettledOp::renames_on_collision) {
                flags |= FOF_RENAMEONCOLLISION;
            }
            let name = wide(name);
            // SAFETY: a valid interface and a live wide string; no template, no per-item sink.
            unsafe {
                fo.NewItem(
                    &shell_item(parent)?,
                    FILE_ATTRIBUTE_DIRECTORY.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    None,
                )
            }?;
        }
        FileOp::NewFile { parent, name } => {
            if elevate && settled.is_some_and(SettledOp::renames_on_collision) {
                flags |= FOF_RENAMEONCOLLISION;
            }
            let name = wide(name);
            // SAFETY: a valid interface and a live wide string; no template, no per-item sink.
            unsafe {
                fo.NewItem(
                    &shell_item(parent)?,
                    FILE_ATTRIBUTE_NORMAL.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    None,
                )
            }?;
        }
    }
    let cookie = sink.and_then(|sink| {
        // SAFETY: valid interfaces; the sink stays registered until Unadvise below.
        unsafe { fo.Advise(sink) }
            .inspect_err(|e| {
                // The operation still runs, but nothing records what it does.
                log::warn!("copy engine didn't take the progress sink: {e}");
                *unrecorded = true;
            })
            .ok()
    });
    if let Some(sink) = sink {
        // SAFETY: every sink given here is a Recorder of this process.
        unsafe { cancel_anytime(&fo, sink) };
    }
    // SAFETY: COM is initialized on this thread and fo was created on it.
    let result = unsafe { finish(&fo, flags, owner, silent, elevate) };
    if let Some(cookie) = cookie {
        // The operation is over and fo is released right after, sink and all: nothing to do if
        // this fails.
        // SAFETY: the cookie came from Advise on this operation.
        let _ = unsafe { fo.Unadvise(cookie) };
    }
    result
}

thread_local! {
    /// The copy engine's class object in its elevated server while [`Elevated`] lives on this
    /// thread: every part of an operation run as administrator comes from it, so the user is
    /// asked once.
    static ELEVATED: std::cell::RefCell<Option<IClassFactory>> =
        const { std::cell::RefCell::new(None) };
}

/// The copy engine's elevated server for one operation run as administrator (#586). The engine
/// in Arke's own process can't elevate with no window of its own (`FOF_NO_UI`): it fails with
/// "access denied" and never asks. So the engine itself runs elevated, in a COM surrogate
/// started through the elevation moniker, which is when the system asks the user (UAC). Each
/// [`run`] on this thread with `elevate` gets its engine from it until this drops. Create it
/// once COM is initialized on the thread and drop it before COM is uninitialized.
pub(super) struct Elevated(());

impl Elevated {
    /// Starts the elevated server; the prompt is owned by `owner`. Fails with `ERROR_CANCELLED`
    /// when the user says no.
    ///
    /// # Safety
    /// COM must be initialized on this thread.
    pub(super) unsafe fn begin(owner: Option<WindowRef>) -> windows::core::Result<Self> {
        // SAFETY: guaranteed by the caller.
        let factory = unsafe { elevated_class(owner) }?;
        ELEVATED.with_borrow_mut(|slot| *slot = Some(factory));
        Ok(Self(()))
    }
}

impl Drop for Elevated {
    fn drop(&mut self) {
        // Releases the server, which then exits.
        ELEVATED.with_borrow_mut(|slot| *slot = None);
    }
}

/// The copy engine's class object in a new elevated server. The class object rather than
/// `new:`, so the parts of one operation share one server and one prompt.
///
/// # Safety
/// COM must be initialized on this thread.
unsafe fn elevated_class(owner: Option<WindowRef>) -> windows::core::Result<IClassFactory> {
    let mut options = BIND_OPTS3::default();
    options.Base.Base.cbStruct = size_of::<BIND_OPTS3>() as u32;
    options.Base.dwClassContext = CLSCTX_LOCAL_SERVER.0;
    if let Some(owner) = owner {
        // Owns the prompt, so it comes up in front of Arke.
        options.hwnd = HWND(owner.raw() as *mut _);
    }
    // SAFETY: COM is initialized (the caller); options is a BIND_OPTS3 whose cbStruct says so,
    // alive for the call.
    unsafe {
        CoGetObject(
            ELEVATED_ENGINE,
            Some(std::ptr::from_ref(&options).cast::<BIND_OPTS>()),
        )
    }
}

/// The class object of `CLSID_FileOperation`, the copy engine, in an elevated server. Windows
/// registers the class for elevation (its `Elevation\Enabled` key).
const ELEVATED_ENGINE: PCWSTR =
    windows::core::w!("Elevation:Administrator!clsid:{3AD05575-8857-4850-9277-11B85BDB8E09}");

/// A copy engine in the elevated server of [`Elevated`]; outside one, in a server of its own,
/// which asks the user again.
///
/// # Safety
/// COM must be initialized on this thread.
unsafe fn elevated_engine(owner: Option<WindowRef>) -> windows::core::Result<IFileOperation> {
    let factory = match ELEVATED.with_borrow(Clone::clone) {
        Some(factory) => factory,
        // SAFETY: guaranteed by the caller.
        None => unsafe { elevated_class(owner) }?,
    };
    // SAFETY: COM is initialized (the caller); no aggregation.
    unsafe { factory.CreateInstance(None) }
}

/// The item's own name when [`shell_item`] hands it to the engine by its 8.3 name, which the
/// engine would otherwise give the copy; `None` for every path that fits `MAX_PATH`.
fn own_name_if_shortened(path: &Path) -> Option<&std::ffi::OsStr> {
    let name = path.file_name()?;
    (long_path::shell_form(path).file_name() != Some(name)).then_some(name)
}

/// What a copy or move adds to the engine's flags, so that its conflict dialog never comes up. Arke
/// has settled every name, and the sink refuses any target taken by anything else
/// ([`guard`](super::guard)) before the engine gets to it; a folder of the same name never reaches
/// the engine either (Arke hands over its items instead). Files the user chose to replace run on
/// their own ([`engine_settled`](super::perform::engine_settled)) and are written over without
/// asking (`FOF_NOCONFIRMATION`). Everything else gets a new name should its name be taken after
/// all, in the moment between the sink's look and the write (`FOF_RENAMEONCOLLISION`), which is
/// also how the engine names a copy beside itself, as File Explorer does ("a - Copy.txt"). Other
/// confirmations stay as Windows asks them; with Arke's progress there is no window to ask in
/// (`FOF_NOERRORUI`), so an item whose properties the destination can't keep fails
/// ([`FailReason::PropertiesLost`]) and Arke asks. Run again once the user agrees
/// ([`SettledOp::drop_properties`]), it goes without them (`FOF_NOCONFIRMATION`).
///
/// [`FailReason::PropertiesLost`]: arke_core::failure::FailReason::PropertiesLost
fn settled_flags(settled: &SettledOp) -> FILEOPERATION_FLAGS {
    let flags = if settled.renames_on_collision() {
        FOF_RENAMEONCOLLISION | FOF_NOCONFIRMMKDIR
    } else {
        debug_assert!(
            settled
                .items
                .iter()
                .all(|item| item.landing == Landing::Replaces),
            "only files to replace run without a question"
        );
        FOF_NOCONFIRMATION | FOF_NOCONFIRMMKDIR
    };
    if settled.drop_properties {
        flags | FOF_NOCONFIRMATION
    } else {
        flags
    }
}

/// Logs while the copy engine is still in `PerformOperations` after [`EngineWatch::FIRST`] and
/// then every [`EngineWatch::EVERY`], so an operation that hangs inside it (a lock, a shell
/// extension, a dialog nobody sees) shows in the log while it hangs, not only once it ends. Once
/// the operation is cancelled (`progress`), cuts short the I/O the engine's thread (`io`) is stuck
/// in (`stuck_io.rs`): the engine looks at a cancel only between two reads or writes. Dropping it
/// stops the watch.
struct EngineWatch(Option<std::sync::mpsc::Sender<()>>);

impl EngineWatch {
    const FIRST: std::time::Duration = std::time::Duration::from_secs(10);
    const EVERY: std::time::Duration = std::time::Duration::from_secs(30);

    fn start(
        flags: FILEOPERATION_FLAGS,
        progress: Option<std::sync::Arc<crate::types::OpProgress>>,
        io: std::sync::Arc<IoThreads>,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let spawned = std::thread::Builder::new()
            .name("copy engine watch".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                let mut log_at = Self::FIRST;
                let mut cutter = Cutter::default();
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Cutter::EVERY)
                {
                    if let Some(progress) = &progress {
                        cutter.look(&progress.cancel, &io);
                    }
                    if started.elapsed() >= log_at {
                        log::info!(
                            "copy engine: still running after {:?} (flags {:#x})",
                            started.elapsed(),
                            flags.0
                        );
                        log_at += Self::EVERY;
                    }
                }
            });
        Self(spawned.is_ok().then_some(tx))
    }
}

thread_local! {
    /// The progress of the operation about to run on this thread, from its sink
    /// ([`cancel_anytime`]), for [`finish`]'s watch.
    static WATCHED: std::cell::RefCell<Option<std::sync::Arc<crate::types::OpProgress>>> =
        const { std::cell::RefCell::new(None) };
}

impl Drop for EngineWatch {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// With Arke's progress, lets a cancel stop the engine in the middle of an item ([`CancelWindow`]).
///
/// # Safety
/// `fo` must be valid on this thread and `sink` wrap a [`Recorder`] of this process.
pub(super) unsafe fn cancel_anytime(fo: &IFileOperation, sink: &IFileOperationProgressSink) {
    // SAFETY: guaranteed by the caller.
    let progress = unsafe { CancelWindow::progress_of(sink) };
    WATCHED.with(|watched| *watched.borrow_mut() = progress);
    if !HIDE_PROGRESS.get() || WINDOWS_ASKS.get() {
        return;
    }
    // SAFETY: guaranteed by the caller.
    if let Some(window) = unsafe { CancelWindow::of(sink) } {
        // Without it a cancel still stops the engine after the item.
        // SAFETY: both are valid interfaces; the engine keeps its own reference.
        if let Err(err) = unsafe { fo.SetProgressDialog(&window) } {
            log::info!("copy engine didn't take the progress window: {err}");
        }
    }
}

/// Sets flags and owner window, performs the operations and maps the result. `elevate`: `fo` runs
/// in an elevated server ([`Elevated`]) and shows no window of its own; progress goes to the sink.
///
/// # Safety
/// COM must be initialized on this thread and `fo` created on it.
pub(super) unsafe fn finish(
    fo: &IFileOperation,
    flags: FILEOPERATION_FLAGS,
    owner: Option<WindowRef>,
    silent: bool,
    elevate: bool,
) -> Result<OpOutcome, PlatformError> {
    let flags = if silent { flags | FOF_NO_UI } else { flags };
    let flags = if elevate {
        flags | FOFX_REQUIREELEVATION | FOF_NO_UI
    } else {
        flags
    };
    // With Arke's own progress: no progress window (FOF_SILENT) and no error UI
    // (FOF_NOERRORUI; failures are skipped and reported at the end). Confirmations remain, but
    // the engine asks some of them in its progress window: a name conflict it put off to the end
    // of a long copy (COPYENGINE_S_PENDING) is asked there, hidden, and the operation waits for
    // ever with neither progress nor a way to cancel (#642, in 0.10, when Windows still asked
    // about a paste's names). So nothing that can meet a taken name runs here without
    // FOF_NOCONFIRMATION or FOF_RENAMEONCOLLISION (`settled_flags`, `undo_with`).
    let flags = if HIDE_PROGRESS.get() {
        flags | FOF_SILENT | FOF_NOERRORUI
    } else {
        flags
    };
    // Its question about items that don't fit the Recycle Bin needs its window (#1132).
    let flags = if WINDOWS_ASKS.get() {
        FILEOPERATION_FLAGS(flags.0 & !FOF_SILENT.0)
    } else {
        flags
    };
    // SAFETY: guaranteed by the caller, see `# Safety`.
    unsafe { fo.SetOperationFlags(flags) }?;
    if let (Some(hwnd), false) = (owner, silent) {
        // Parent dialogs to the Arke window; failure doesn't affect the operation.
        // SAFETY: guaranteed by the caller; the window handle is only a parent for dialogs.
        let _ = unsafe { fo.SetOwnerWindow(HWND(hwnd.raw() as *mut _)) };
    }
    let started = std::time::Instant::now();
    let io = std::sync::Arc::new(IoThreads::default());
    let entered = io.enter();
    let progress = WATCHED.with(|watched| watched.borrow_mut().take());
    let watch = EngineWatch::start(flags, progress, std::sync::Arc::clone(&io));
    // SAFETY: guaranteed by the caller, see `# Safety`.
    let result = unsafe { fo.PerformOperations() };
    drop(watch);
    drop(entered);
    // SAFETY: guaranteed by the caller, see `# Safety`.
    let aborted = unsafe { fo.GetAnyOperationsAborted() }.is_ok_and(windows::core::BOOL::as_bool);
    log::info!(
        "copy engine: {} in {:?} (flags {:#x})",
        match &result {
            Ok(()) if aborted => "aborted".to_owned(),
            Ok(()) => "done".to_owned(),
            Err(e) => format!("failed {:#010x}", e.code().0),
        },
        started.elapsed(),
        flags.0
    );
    match result {
        Ok(()) if aborted => Ok(OpOutcome::Cancelled),
        Ok(()) => Ok(OpOutcome::Done),
        Err(e)
            if e.code() == ERROR_CANCELLED.to_hresult()
                || e.code() == COPYENGINE_E_USER_CANCELLED =>
        {
            Ok(OpOutcome::Cancelled)
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run as administrator, the engine comes from the elevation moniker for the copy engine's
    /// own class, asked for its class object so one prompt serves every part (#586).
    #[test]
    fn elevated_engine_is_the_copy_engine() {
        // SAFETY: a static NUL-terminated wide string.
        let moniker = unsafe { ELEVATED_ENGINE.to_string() }.unwrap();
        let (prefix, clsid) = moniker.split_once("!clsid:").unwrap();
        assert_eq!(prefix, "Elevation:Administrator");
        let clsid = clsid.strip_prefix('{').unwrap().strip_suffix('}').unwrap();
        assert_eq!(windows::core::GUID::try_from(clsid).unwrap(), FileOperation);
    }

    /// No copy or move lets the engine ask about a name: a run of files to replace writes over
    /// them, and any other run renames what turns out to be taken (which also names a copy beside
    /// itself); a run never mixes the two.
    #[test]
    fn copies_and_moves_never_let_windows_ask() {
        let has =
            |flags: FILEOPERATION_FLAGS, flag: FILEOPERATION_FLAGS| (flags.0 & flag.0) == flag.0;
        let copy = FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\s\a.txt")],
            dest: PathBuf::from(r"C:\d"),
        };
        let moved = FileOp::Move {
            sources: vec![PathBuf::from(r"C:\s\a.txt")],
            dest: PathBuf::from(r"C:\d"),
        };
        let beside = FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\s\a.txt")],
            dest: PathBuf::from(r"C:\s"),
        };
        for op in [copy.clone(), moved, beside] {
            let flags = settled_flags(&SettledOp::unchecked(op.clone()));
            assert!(has(flags, FOF_RENAMEONCOLLISION), "{op:?}");
            assert!(has(flags, FOF_NOCONFIRMMKDIR), "{op:?}");
            assert!(!has(flags, FOF_NOCONFIRMATION), "{op:?}");
        }
        let mut replacing = SettledOp::unchecked(copy.clone());
        replacing.items[0].landing = Landing::Replaces;
        let flags = settled_flags(&replacing);
        assert!(has(flags, FOF_NOCONFIRMATION));
        assert!(
            !has(flags, FOF_RENAMEONCOLLISION),
            "it would skip the replace"
        );
        // Items run again without the properties the destination can't keep (#613): the engine
        // goes on without them instead of failing, and still renames rather than replaces.
        let dropping = SettledOp {
            drop_properties: true,
            ..SettledOp::unchecked(copy)
        };
        let flags = settled_flags(&dropping);
        assert!(has(flags, FOF_NOCONFIRMATION));
        assert!(has(flags, FOF_RENAMEONCOLLISION));
        assert!(has(flags, FOF_NOCONFIRMMKDIR));
    }
}
