// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the copy engine leaves of an item with a path past `MAX_PATH` (#1905, #2234).
//!
//! The engine can't copy or move such a path. It reports the first item it can't take (as an 8.3
//! name, or as a bare name with no folder, `SEGMEN~1`) and stops the whole operation there, so
//! besides that item what comes after it is never tried and nothing says so. After it ran,
//! [`complete`] finds the items of the operation that hold the failed path, and copies here, by
//! [`fast_copy::copy_too_long`], whatever of them is not at the destination yet (the same for the
//! items it never got to), to any drive. Costs nothing when the engine had no such failure.
//!
//! A move goes the same way. What only needs a new name (on a share, where only the engine tried
//! it) is renamed; the rest is copied, and then each file of the source is deleted once its copy is
//! found to be complete ([`remove_moved`]). A file whose copy is missing or differs stays, and so
//! does its folder: what couldn't be moved is still where it was. The undo of such a move is another
//! move, and is finished the same way ([`complete_put_back`]).

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use arke_core::failure::FailReason;
use arke_core::path::{key, key_within, unverbatim, verbatim};
use windows::Win32::Foundation::ERROR_NOT_SAME_DEVICE;
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

use super::engine::EngineUndo;
use super::perform::put_back;
use crate::error::PlatformError;
use crate::types::{
    FileOp, ItemFailure, Landing, OpOutcome, OpProgress, Placed, PutBack, SettledOp, Undo,
};
use crate::windows::purge::remove_writable;
use crate::windows::shell_notify::{Change, Pending};
use crate::windows::{fast_copy, long_path};

/// Entries looked at, at most, when finding a failed item by its short name.
const SCAN_MAX: usize = 200_000;

/// Whether the engine failed on `failure` for a path it can't take: its reason (every code the
/// engine and Windows give for a path too long map to [`FailReason::PathTooLong`], in
/// `arke_core::failure`), or a path past `MAX_PATH` whatever it says (a long path that "isn't
/// found" is one the engine couldn't parse).
fn too_long(failure: &ItemFailure) -> bool {
    failure.reason == FailReason::PathTooLong || long_path::engine_cannot_take(&failure.path)
}

/// `path` relative to `base`, the names compared without regard to case; `None` when it isn't in it.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    let (path, base) = (unverbatim(path), unverbatim(base));
    let lower = |c: std::path::Component<'_>| c.as_os_str().to_string_lossy().to_lowercase();
    let mut inside = path.components();
    for part in base.components() {
        if lower(inside.next()?) != lower(part) {
            return None;
        }
    }
    Some(inside.as_path().to_path_buf())
}

/// Whether anything under `root` is named `short` (an 8.3 name) or has it as its short name.
fn holds_short_name(root: &Path, short: &std::ffi::OsStr) -> bool {
    let mut dirs = vec![verbatim(root)];
    let mut seen = 0usize;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > SCAN_MAX {
                return false;
            }
            let path = entry.path();
            let named = entry.file_name().eq_ignore_ascii_case(short)
                || long_path::short_form(&path)
                    .and_then(|s| s.file_name().map(|n| n.eq_ignore_ascii_case(short)))
                    .unwrap_or(false);
            if named {
                return true;
            }
            if entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
            {
                dirs.push(path);
            }
        }
    }
    false
}

/// Whether `failed` is given by a path rather than only by a name.
fn has_folder(failed: &Path) -> bool {
    failed.parent().is_some_and(|p| !p.as_os_str().is_empty())
}

/// Which of `sources` (the items being copied) holds `failed`, as the engine reported it: by a
/// path (in 8.3 form or not, read back to the long names), or, when it gave only a name, by that
/// name looked for inside each (as its short name too).
fn owner_of(sources: &[&Path], failed: &Path) -> Option<usize> {
    if has_folder(failed) {
        let long = super::long_form(failed);
        // A source can be given in 8.3 form too (a temp folder under C:\Users\RUNNER~1): both
        // sides are compared by their long names as well.
        return sources.iter().position(|source| {
            relative_to(failed, source).is_some()
                || relative_to(&long, source).is_some()
                || relative_to(&long, &super::long_form(source)).is_some()
        });
    }
    let name = failed.file_name()?;
    sources
        .iter()
        .position(|source| holds_short_name(source, name))
}

fn cancelled(progress: &OpProgress) -> bool {
    progress.cancel.load(Ordering::Relaxed)
}

/// Something to bring over, and the folder it goes into.
type Part = (PathBuf, PathBuf);

/// What of the folder `source` isn't in its copy `copy` yet. Folders in both are looked into. What
/// can't be told goes to `failed`: nothing left out here counts as copied.
fn missing_in(
    source: &Path,
    copy: &Path,
    progress: &OpProgress,
    failed: &mut Vec<ItemFailure>,
) -> Vec<Part> {
    let mut out = Vec::new();
    let mut folders = vec![(source.to_path_buf(), copy.to_path_buf())];
    while let Some((source, copy)) = folders.pop() {
        if cancelled(progress) {
            break;
        }
        let entries = match fs::read_dir(verbatim(&source)) {
            Ok(entries) => entries,
            // Gone meanwhile, with everything in it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                failed.push(ItemFailure::io(source, &e));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    failed.push(ItemFailure::io(source, &e));
                    break;
                }
            };
            let name = entry.file_name();
            let (from, into) = (source.join(&name), copy.join(&name));
            let is_dir = entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink());
            match fs::symlink_metadata(verbatim(&into)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => out.push((from, copy.clone())),
                Err(e) => failed.push(ItemFailure::io(from, &e)),
                Ok(there) if there.is_dir() && is_dir => folders.push((from, into)),
                Ok(there) if there.is_dir() != is_dir => {
                    failed.push(ItemFailure::new(from, FailReason::NameTaken, String::new()));
                }
                Ok(_) => {}
            }
        }
    }
    out
}

/// Part of a destination's path that makes it another drive in tests, where nothing is a rename.
#[cfg(test)]
const ANOTHER_DRIVE: &str = "arke-another-drive";

fn rename(from: &Path, to: &Path) -> windows::core::Result<Change> {
    #[cfg(test)]
    if to.to_string_lossy().contains(ANOTHER_DRIVE) {
        return Err(ERROR_NOT_SAME_DEVICE.to_hresult().into());
    }
    long_path::rename(from, to)
}

/// Moves what it can of `parts` by giving it a new name; returns what is on another drive, to be
/// copied, and whether anything was renamed. What can't be renamed on its own drive for another reason (in use, no permission) would
/// not be moved by copying it either: that reason goes to `failed`.
fn rename_parts(
    parts: Vec<Part>,
    changes: &mut Pending,
    failed: &mut Vec<ItemFailure>,
) -> (Vec<Part>, bool) {
    let mut across = Vec::new();
    let mut renamed = false;
    let mut parts = parts.into_iter();
    while let Some((from, folder)) = parts.next() {
        // Under its real name, also when it was given by its 8.3 one.
        let Some(to) = fast_copy::long(&from).file_name().map(|n| folder.join(n)) else {
            continue;
        };
        match rename(&from, &to) {
            Ok(change) => {
                renamed = true;
                changes.push(change);
            }
            Err(e) if e.code() == ERROR_NOT_SAME_DEVICE.to_hresult() => {
                across.push((from, folder));
                // So are the others: they go to the same drive.
                across.extend(parts.by_ref());
            }
            Err(e) => {
                let reason = arke_core::failure::from_hresult(e.code().0);
                failed.push(
                    ItemFailure::new(from, reason, super::message(&e))
                        .with_code(e.code().0.cast_unsigned()),
                );
            }
        }
    }
    (across, renamed)
}

/// Copies `parts`, folder by folder, until cancelled. Returns the copies made in the folder `top`.
fn copy_parts(
    parts: &[Part],
    top: &Path,
    progress: &OpProgress,
    failed: &mut Vec<ItemFailure>,
) -> Vec<PathBuf> {
    let mut made_top = Vec::new();
    let mut folders: Vec<&PathBuf> = Vec::new();
    for (_, folder) in parts {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    for folder in folders {
        if cancelled(progress) {
            break;
        }
        let from: Vec<PathBuf> = parts
            .iter()
            .filter(|(_, into)| into == folder)
            .map(|(from, _)| from.clone())
            .collect();
        let copied = fast_copy::copy_too_long(&from, folder, progress);
        failed.extend(copied.failed);
        // The engine can't be asked to try these: it can't take their paths.
        failed.extend(copied.denied.into_iter().map(|denied| denied.failure));
        if !copied.cancelled {
            // What it couldn't take stays unsaid by the engine too: say it here.
            failed.extend(
                copied
                    .rest
                    .into_iter()
                    .map(|(_, path)| not_taken(path, folder)),
            );
        }
        if folder == top {
            made_top.extend(copied.made.into_iter().map(|(_, shown)| shown));
        }
    }
    made_top
}

/// Why [`fast_copy::copy_too_long`] left the item at `path` out of `folder`.
fn not_taken(path: PathBuf, folder: &Path) -> ItemFailure {
    let taken = |name: &std::ffi::OsStr| !fast_copy::absent(&verbatim(&folder.join(name)));
    let reason = if fast_copy::absent(&verbatim(&path)) {
        FailReason::Gone
    } else if path.file_name().is_some_and(taken) {
        FailReason::NameTaken
    } else {
        FailReason::PathTooLong
    };
    ItemFailure::new(path, reason, String::new())
}

/// What [`remove_moved`] did.
#[derive(Default)]
struct Removed {
    /// Something of the source was deleted.
    any: bool,
    /// What stays, and why.
    kept: Vec<ItemFailure>,
}

/// The second half of a move done by copying: deletes from `source` every file whose copy under
/// `copy` is complete ([`remove_copied`]), then the folders this leaves empty. Anything else stays:
/// a file with no copy or one that differs, a link, a folder that can't be read or still holds
/// something. Stops when cancelled.
fn remove_moved(source: &Path, copy: &Path, progress: &OpProgress) -> Removed {
    let mut out = Removed::default();
    let keep = |path: &Path, reason| ItemFailure::new(unverbatim(path), reason, String::new());
    // Each folder comes after the one it is in.
    let mut folders: Vec<(PathBuf, bool)> = Vec::new();
    let mut pending = vec![(verbatim(source), verbatim(copy))];
    while let Some((from, to)) = pending.pop() {
        progress.wait_if_paused();
        if cancelled(progress) {
            return out;
        }
        let meta = match fs::symlink_metadata(&from) {
            Ok(meta) => meta,
            // Moved already.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                out.kept.push(ItemFailure::io(unverbatim(&from), &e));
                continue;
            }
        };
        if meta.is_symlink() {
            out.kept.push(keep(&from, FailReason::Other));
        } else if !meta.is_dir() {
            match remove_copied(&from, &to, &meta, progress) {
                Ok(()) => out.any = true,
                Err(failure) => out.kept.push(failure),
            }
        } else if !fs::symlink_metadata(&to).is_ok_and(|there| there.is_dir()) {
            out.kept.push(keep(&from, FailReason::StillBusy));
        } else {
            match fs::read_dir(&from).and_then(Iterator::collect::<io::Result<Vec<_>>>) {
                Ok(entries) => {
                    folders.push((from, meta.permissions().readonly()));
                    pending.extend(
                        entries
                            .iter()
                            .map(|entry| (entry.path(), to.join(entry.file_name()))),
                    );
                }
                Err(e) => out.kept.push(ItemFailure::io(unverbatim(&from), &e)),
            }
        }
    }
    for (folder, readonly) in folders.iter().rev() {
        match remove_writable(folder, *readonly, |p| fs::remove_dir(p)) {
            Ok(()) => out.any = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            // What it still holds says why, or came into it just now.
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {
                if out.kept.is_empty() {
                    out.kept.push(keep(folder, FailReason::StillBusy));
                }
            }
            Err(e) => out.kept.push(ItemFailure::io(unverbatim(folder), &e)),
        }
    }
    out
}

/// Deletes the file `from` (its `meta`) if `to` is a complete copy of it, both `\\?\`: as big, and
/// written at the same time, which a copy gets only once it is whole; where the drive rounds times
/// or something else put the file there, every byte is compared. `to` is held open meanwhile
/// without letting anyone delete it, so if the two turn out to be one file by two paths (a share of
/// this PC, a link), Windows refuses to delete it.
fn remove_copied(
    from: &Path,
    to: &Path,
    meta: &fs::Metadata,
    progress: &OpProgress,
) -> Result<(), ItemFailure> {
    let keep = |reason| ItemFailure::new(unverbatim(from), reason, String::new());
    let held = match fs::OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(to)
    {
        Ok(held) => held,
        // It came into the source after that was read, or its copy failed, which was reported.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(keep(FailReason::StillBusy)),
        Err(e) => return Err(ItemFailure::io(unverbatim(from), &e)),
    };
    let there = held
        .metadata()
        .map_err(|e| ItemFailure::io(unverbatim(from), &e))?;
    let same_time = matches!((meta.modified(), there.modified()), (Ok(a), Ok(b)) if a == b);
    let whole = there.is_file()
        && there.len() == meta.len()
        && (same_time
            || (arke_core::verify::compare(from, to, &progress.cancel, &mut |_| {}).is_empty()
                && !cancelled(progress)));
    if !whole {
        return Err(keep(FailReason::NameTaken));
    }
    remove_writable(from, meta.permissions().readonly(), |p| fs::remove_file(p))
        .map_err(|e| ItemFailure::io(unverbatim(from), &e))
}

/// What finishing one item of the operation here came to ([`finish_item`]).
#[derive(Default)]
struct Finished {
    /// What failed, or couldn't be taken.
    failed: Vec<ItemFailure>,
    /// Top-level copies made, for the undo of a copy.
    made_top: Vec<PathBuf>,
    /// For a move: something of the item was moved here.
    moved: bool,
    /// Everything of the item is now at its copy (and, for a move, nothing where it was).
    clean: bool,
}

/// Brings over what is missing of `item` at `copy` (all of it when nothing is there), folder by
/// folder. Stops when the operation is cancelled; what is copied then stays, and so does all of a
/// move's source.
fn finish_item(
    op: &SettledOp,
    item: &Placed,
    copy: &Path,
    progress: &OpProgress,
    changes: &mut Pending,
) -> Finished {
    let mut done = Finished::default();
    let is_dir = fs::symlink_metadata(verbatim(&item.source)).is_ok_and(|m| m.is_dir());
    let mut parts = if fast_copy::absent(&verbatim(copy)) {
        vec![(item.source.clone(), item.folder.clone())]
    } else if is_dir {
        missing_in(&item.source, copy, progress, &mut done.failed)
    } else {
        Vec::new()
    };
    if op.is_move() && !cancelled(progress) {
        (parts, done.moved) = rename_parts(parts, changes, &mut done.failed);
        // Streams the destination can't keep would be gone with the source: those parts stay until
        // the user says so, as the engine keeps back what loses them.
        if !op.drop_properties && !parts.is_empty() && !fast_copy::keeps_streams(&item.folder) {
            parts.retain(|(from, _)| {
                let loses = fast_copy::holds_streams(&verbatim(from), &progress.cancel);
                if loses {
                    done.failed.push(ItemFailure::new(
                        from.clone(),
                        FailReason::PropertiesLost,
                        String::new(),
                    ));
                }
                !loses
            });
        }
    }
    done.made_top = copy_parts(&parts, &item.folder, progress, &mut done.failed);
    let mut deleted = false;
    if op.is_move() && !cancelled(progress) {
        let removed = remove_moved(&item.source, copy, progress);
        done.moved |= removed.any;
        deleted = removed.any;
        // One whose copy failed is still there for that, already reported.
        let reported: Vec<String> = done.failed.iter().map(|f| key(&f.path)).collect();
        done.failed.extend(removed.kept.into_iter().filter(|kept| {
            let kept = key(&kept.path);
            !reported.iter().any(|failed| key_within(&kept, failed))
        }));
    }
    let gone = || fast_copy::absent(&verbatim(&item.source));
    done.clean = !cancelled(progress) && done.failed.is_empty() && (!op.is_move() || gone());
    if op.is_move() && !cancelled(progress) && !done.clean && done.failed.is_empty() {
        // Never a move that says it is done with its source still there.
        done.failed.push(ItemFailure::new(
            item.source.clone(),
            FailReason::PathTooLong,
            String::new(),
        ));
    }
    // Not one renamed whole, which its rename tells of.
    if done.clean && deleted {
        changes.push(Change::Removed {
            path: item.source.clone(),
            is_dir,
        });
    }
    done
}

/// Which of `sources` holds each of `failed` ([`owner_of`]).
fn owners_of(sources: &[&Path], failed: &[ItemFailure]) -> Vec<Option<usize>> {
    failed
        .iter()
        .map(|failure| {
            // A bare name has to be looked for on the disk: only for a long path's.
            let wanted = has_folder(&failure.path) || too_long(failure);
            wanted.then(|| owner_of(sources, &failure.path)).flatten()
        })
        .collect()
}

/// `failed`, then what of `extra` it doesn't say already.
fn merged(mut failed: Vec<ItemFailure>, extra: Vec<ItemFailure>) -> Vec<ItemFailure> {
    let mut said: HashSet<(String, FailReason)> =
        failed.iter().map(|f| (key(&f.path), f.reason)).collect();
    failed.extend(
        extra
            .into_iter()
            .filter(|f| said.insert((key(&f.path), f.reason))),
    );
    failed
}

/// Which items (by index) to finish: those holding a failure that is about a long path, and those
/// the engine never got to (nothing of them is at its copy, and nothing says why).
fn unfinished(
    copies: &[PathBuf],
    failed: &[ItemFailure],
    owners: &[Option<usize>],
) -> BTreeSet<usize> {
    let long = failed
        .iter()
        .zip(owners)
        .filter(|(failure, _)| too_long(failure))
        .filter_map(|(_, owner)| *owner);
    let untouched = copies
        .iter()
        .enumerate()
        .filter(|(at, copy)| fast_copy::absent(&verbatim(copy)) && !owners.contains(&Some(*at)));
    long.chain(untouched.map(|(at, _)| at)).collect()
}

/// The undo of a move whose engine part leaves `undo` to put back, once the items `whole` (source
/// and copy) are at their copies: each goes back as one, with whatever of it the engine had moved
/// before. `partly`: some item is only in part at its copy, which no undo here puts right.
fn undo_of_move(undo: EngineUndo, whole: &[(PathBuf, PathBuf)], partly: bool) -> EngineUndo {
    let mut items = match undo {
        _ if partly => return EngineUndo::Unrecorded,
        EngineUndo::Unrecorded | EngineUndo::Recorded(Some(Undo::Remove(_))) => {
            return EngineUndo::Unrecorded;
        }
        EngineUndo::Recorded(None) => Vec::new(),
        EngineUndo::Recorded(Some(Undo::PutBack(items))) => items,
    };
    let copies: Vec<String> = whole
        .iter()
        .map(|(_, copy)| key(&fast_copy::long(copy)))
        .collect();
    items.retain(|item| {
        let now = key(&fast_copy::long(Path::new(&item.now)));
        !copies.iter().any(|copy| key_within(&now, copy))
    });
    items.extend(whole.iter().filter_map(|(from, now)| put_back(from, now)));
    EngineUndo::Recorded((!items.is_empty()).then_some(Undo::PutBack(items)))
}

/// After the copy engine ran a copy or move with `done`: finishes here what it couldn't for a path
/// past `MAX_PATH` (module docs). What that brings over is no longer a failure and joins the undo;
/// what can't be taken stays reported, and what fails there is reported with its own reason.
pub(super) fn complete(
    op: &SettledOp,
    (result, undo): (Result<OpOutcome, PlatformError>, EngineUndo),
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
    let items: Vec<&Placed> = op
        .items
        .iter()
        .filter(|item| item.landing == Landing::Free && item.source.file_name().is_some())
        .collect();
    let (mut failed, ran) = match &result {
        Err(PlatformError::Items { failed }) if failed.iter().any(too_long) => {
            (failed.clone(), true)
        }
        // An item or a folder the engine couldn't even be handed (its drive keeps no 8.3 names):
        // it did nothing at all.
        Err(PlatformError::Path { path, .. })
            if long_path::engine_cannot_take(path) && items.len() == op.items.len() =>
        {
            (Vec::new(), false)
        }
        _ => return (result, undo),
    };
    let sources: Vec<&Path> = items.iter().map(|item| item.source.as_path()).collect();
    let copies: Vec<PathBuf> = items
        .iter()
        .map(|item| {
            let real = fast_copy::long(&item.source);
            item.folder.join(real.file_name().unwrap_or_default())
        })
        .collect();
    let owners = owners_of(&sources, &failed);
    let wanted = unfinished(&copies, &failed, &owners);
    if ran && wanted.is_empty() {
        return (result, undo);
    }
    let mut extra: Vec<ItemFailure> = Vec::new();
    if !ran {
        // Refused by the engine before each item, had it run.
        extra.extend(
            (0..items.len())
                .filter(|at| !wanted.contains(at))
                .map(|at| not_taken(items[at].source.clone(), &items[at].folder)),
        );
    }
    let mut made_top: Vec<PathBuf> = Vec::new();
    let mut whole: BTreeSet<usize> = BTreeSet::new();
    let mut partly = false;
    let mut changes = Pending::default();
    for &at in &wanted {
        if cancelled(progress) {
            break;
        }
        let done = finish_item(op, items[at], &copies[at], progress, &mut changes);
        extra.extend(done.failed);
        made_top.extend(done.made_top);
        partly |= done.moved && !done.clean;
        if done.clean {
            whole.insert(at);
        }
    }
    drop(changes);
    log::info!(
        "long paths: {} of {} items finished here, {} whole; {} failures",
        wanted.len(),
        items.len(),
        whole.len(),
        extra.len()
    );
    super::explain(&mut extra);
    // What the engine said about a long path is answered: the item is whole, or its own failures
    // say what is left of it.
    let mut at = 0;
    failed.retain(|failure| {
        let owner = owners[at];
        at += 1;
        !owner.is_some_and(|item| {
            wanted.contains(&item) && (too_long(failure) || (op.is_move() && whole.contains(&item)))
        })
    });
    let failed = merged(failed, extra);
    let result = if cancelled(progress) {
        Ok(OpOutcome::Cancelled)
    } else if failed.is_empty() {
        Ok(OpOutcome::Done)
    } else {
        Err(PlatformError::Items { failed })
    };
    let undo = if op.is_move() {
        let whole: Vec<(PathBuf, PathBuf)> = whole
            .iter()
            .map(|&at| (items[at].source.clone(), copies[at].clone()))
            .collect();
        undo_of_move(undo, &whole, partly)
    } else if made_top.is_empty() {
        undo
    } else {
        undo.and(EngineUndo::Recorded(Some(Undo::Remove(made_top))))
    };
    (result, undo)
}

/// After the copy engine put `items` back with `result` and `failed`: finishes here, as [`complete`]
/// does for the move it undoes, what it left where it was for a path past `MAX_PATH`. `Err` gives
/// `result` back when nothing of the kind failed.
pub(super) fn complete_put_back(
    items: &[PutBack],
    result: Result<OpOutcome, PlatformError>,
    failed: &[ItemFailure],
    progress: &Arc<OpProgress>,
) -> Result<Result<OpOutcome, PlatformError>, Result<OpOutcome, PlatformError>> {
    let ran = failed.iter().any(too_long);
    let not_handed = matches!(&result, Err(PlatformError::Path { path, .. })
        if long_path::engine_cannot_take(path));
    if cancelled(progress) || !(ran || not_handed) {
        return Err(result);
    }
    // What isn't there anymore went back. One that also gets another name back stays, and stays
    // reported.
    let (same, renamed): (Vec<&PutBack>, Vec<&PutBack>) = items
        .iter()
        .filter(|item| !fast_copy::absent(&verbatim(Path::new(&item.now))))
        .partition(|item| {
            fast_copy::long(Path::new(&item.now))
                .file_name()
                .is_some_and(|name| *name == *item.name)
        });
    if same.is_empty() || (not_handed && !renamed.is_empty()) {
        return Err(result);
    }
    let op = SettledOp {
        items: same
            .iter()
            .map(|item| Placed {
                source: PathBuf::from(&item.now),
                folder: item.parent.clone(),
                landing: Landing::Free,
            })
            .collect(),
        // Only `items` says where each goes: they needn't all go to one folder.
        ..SettledOp::plain(FileOp::Move {
            sources: same.iter().map(|item| PathBuf::from(&item.now)).collect(),
            dest: same[0].parent.clone(),
        })
    };
    let result = if ran {
        let failed = failed.to_vec();
        Err(PlatformError::Items { failed })
    } else {
        result
    };
    // No undo of an undo is kept.
    Ok(complete(&op, (result, EngineUndo::Unrecorded), progress).0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::fast_copy::REFUSED;

    /// A failed path is found inside its item whatever its case or `\\?\` form.
    #[test]
    fn a_failed_path_is_found_inside_its_item() {
        let base = Path::new(r"C:\Src\Folder");
        assert_eq!(
            relative_to(Path::new(r"c:\src\folder\a\b.txt"), base),
            Some(PathBuf::from(r"a\b.txt"))
        );
        assert_eq!(
            relative_to(Path::new(r"\\?\C:\Src\Folder"), base),
            Some(PathBuf::new())
        );
        assert_eq!(relative_to(Path::new(r"C:\Src\Other\a.txt"), base), None);
        assert_eq!(relative_to(Path::new(r"C:\Src"), base), None);
    }

    /// Every code the engine and Windows give for a path too long counts, and so does a failure
    /// of a path past the limit whatever its reason.
    #[test]
    fn a_too_long_failure_is_told_by_code_or_by_path() {
        let of = |hr: u32, path: &str| {
            ItemFailure::new(
                PathBuf::from(path),
                arke_core::failure::from_hresult(hr.cast_signed()),
                String::new(),
            )
        };
        // COPYENGINE_E_PATH_TOO_DEEP_SRC / _DEST, ERROR_FILENAME_EXCED_RANGE as an HRESULT.
        for hr in [0x8027_001D, 0x8027_001E, 0x8007_00CE] {
            assert!(too_long(&of(hr, r"C:\a")), "{hr:#x}");
        }
        assert!(!too_long(&of(0x8007_0005, r"C:\a")), "access denied");
        let deep = format!(r"C:\{}", "d".repeat(270));
        assert!(
            too_long(&of(0x8007_0003, &deep)),
            "not found on a long path"
        );
    }

    /// The engine reports the first long folder as `SEGMEN~1`, with its folder or with nothing:
    /// either finds the item that holds it. Needs 8.3 names on the temp drive.
    #[test]
    fn a_short_name_finds_its_item() {
        let tmp = tempfile::Builder::new()
            .prefix("arke-test-longretry-")
            .tempdir()
            .unwrap();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        let chain = one.join("segment-of-a-long-path-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
        fs::create_dir_all(&chain).unwrap();
        fs::write(chain.join("deep.txt"), b"x").unwrap();
        fs::create_dir_all(&two).unwrap();
        let Some(short) = long_path::short_form(&chain) else {
            return;
        };
        let sources = [two.as_path(), one.as_path()];
        assert_eq!(owner_of(&sources, &short), Some(1), "by its 8.3 path");
        let bare = PathBuf::from(short.file_name().unwrap());
        assert_eq!(owner_of(&sources, &bare), Some(1), "by the name alone");
        assert_eq!(owner_of(&sources, Path::new("NOTHER~1")), None);
    }

    /// `src` and `dst` in a temp folder of their own, `dst` said to be on another drive where a
    /// test asks for it.
    struct Place {
        _guard: tempfile::TempDir,
        src: PathBuf,
        dst: PathBuf,
    }

    impl Place {
        fn new(dst: &str) -> Self {
            let guard = crate::windows::long_tempdir("arke-test-longretry-");
            // As the fast paths report it, with every link resolved.
            let root = unverbatim(&fs::canonicalize(guard.path()).unwrap());
            let (src, dst) = (root.join("src"), root.join(dst));
            fs::create_dir_all(&src).unwrap();
            fs::create_dir_all(&dst).unwrap();
            Self {
                _guard: guard,
                src,
                dst,
            }
        }

        fn write(root: &Path, rel: &str, body: &str) -> PathBuf {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        }

        /// A move of `names` from `src` to `dst`, or a copy.
        fn op(&self, names: &[&str], moving: bool) -> SettledOp {
            let sources = names.iter().map(|name| self.src.join(name)).collect();
            let dest = self.dst.clone();
            SettledOp::unchecked(if moving {
                FileOp::Move { sources, dest }
            } else {
                FileOp::Copy { sources, dest }
            })
        }
    }

    /// The engine's answer when it stopped on `path` for being too long.
    fn stopped_on(path: PathBuf) -> Result<OpOutcome, PlatformError> {
        let failure = ItemFailure::new(path, FailReason::PathTooLong, String::new());
        Err(PlatformError::Items {
            failed: vec![failure],
        })
    }

    fn finish(
        op: &SettledOp,
        done: (Result<OpOutcome, PlatformError>, EngineUndo),
    ) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
        complete(op, done, &Arc::new(OpProgress::default()))
    }

    fn reasons(result: &Result<OpOutcome, PlatformError>) -> Vec<(String, FailReason)> {
        let Err(PlatformError::Items { failed }) = result else {
            panic!("{result:?}");
        };
        failed.iter().map(|f| (f.name(), f.reason)).collect()
    }

    /// What of a folder isn't in its copy yet, however deep, and not what is; a folder that can't
    /// be looked into is said, never taken for copied.
    #[test]
    fn what_is_missing_from_a_copy_is_found() {
        let at = Place::new("copy");
        let (src, copy) = (&at.src, &at.dst);
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::create_dir_all(copy.join("a")).unwrap();
        fs::write(src.join("a/there.txt"), b"1").unwrap();
        fs::write(copy.join("a/there.txt"), b"1").unwrap();
        fs::write(src.join("a/b/deep.txt"), b"2").unwrap();
        fs::write(src.join("top.txt"), b"3").unwrap();
        fs::create_dir_all(src.join("folder")).unwrap();
        fs::write(copy.join("folder"), b"a file").unwrap();
        let mut failed = Vec::new();
        let mut out = missing_in(src, copy, &OpProgress::default(), &mut failed);
        out.sort();
        assert_eq!(
            out,
            [
                (src.join("a").join("b"), copy.join("a")),
                (src.join("top.txt"), copy.clone()),
            ]
        );
        assert_eq!(failed.len(), 1);
        assert_eq!(
            (&failed[0].path, failed[0].reason),
            (&src.join("folder"), FailReason::NameTaken)
        );
    }

    /// #2234: a folder with a deep tree moves to another drive, whole: the copy past `MAX_PATH` is
    /// complete, the source is gone, and undo puts the folder back as one.
    #[test]
    fn a_deep_folder_moves_to_another_drive() {
        let at = Place::new(ANOTHER_DRIVE);
        let inner = Path::new("tree")
            .join("a".repeat(120))
            .join("b".repeat(120));
        let file = at.src.join(&inner).join("video.mp4");
        fs::create_dir_all(verbatim(&at.src.join(&inner))).unwrap();
        fs::write(verbatim(&file), "video").unwrap();
        let read_only = at.src.join("tree").join("locked.txt");
        fs::write(&read_only, "locked").unwrap();
        let mut permissions = fs::metadata(&read_only).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&read_only, permissions).unwrap();
        let copy = verbatim(&at.dst.join(&inner).join("video.mp4"));
        assert!(arke_core::path::over_max_path(&copy));

        let op = at.op(&["tree"], true);
        let (result, undo) = finish(
            &op,
            (stopped_on(at.src.join("tree")), EngineUndo::Recorded(None)),
        );
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert_eq!(fs::read_to_string(&copy).unwrap(), "video");
        assert!(!at.src.join("tree").exists());
        assert_eq!(
            undo.recorded(),
            Some(Undo::PutBack(vec![PutBack {
                now: at.dst.join("tree").to_string_lossy().into_owned(),
                parent: at.src.clone(),
                name: "tree".into(),
            }]))
        );
        // The guard's own removal takes neither a path this long nor a read-only file.
        let _ = remove_writable(&at.dst.join("tree").join("locked.txt"), true, |p| {
            fs::remove_file(p)
        });
        let _ = fs::remove_dir_all(verbatim(&at.dst.join("tree")));
    }

    /// The engine moved part of the folder before it stopped, and never got to the second item:
    /// both end up whole, and undo puts each back once.
    #[test]
    fn what_the_engine_began_moving_is_finished() {
        for dst in [ANOTHER_DRIVE, "same-drive"] {
            let at = Place::new(dst);
            Place::write(&at.src, r"tree\left\b.txt", "b");
            Place::write(&at.dst, r"tree\a.txt", "a");
            Place::write(&at.src, "later.txt", "later");
            let begun = Undo::PutBack(vec![PutBack {
                now: at.dst.join(r"tree\a.txt").to_string_lossy().into_owned(),
                parent: at.src.join("tree"),
                name: "a.txt".into(),
            }]);
            let op = at.op(&["tree", "later.txt"], true);
            let (result, undo) = finish(
                &op,
                (
                    stopped_on(at.src.join(r"tree\left")),
                    EngineUndo::Recorded(Some(begun)),
                ),
            );
            assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
            for (rel, body) in [
                (r"tree\a.txt", "a"),
                (r"tree\left\b.txt", "b"),
                ("later.txt", "later"),
            ] {
                assert_eq!(fs::read_to_string(at.dst.join(rel)).unwrap(), body);
            }
            assert_eq!(fs::read_dir(&at.src).unwrap().count(), 0, "{dst}");
            let Some(Undo::PutBack(back)) = undo.recorded() else {
                panic!("no undo");
            };
            let names: Vec<&str> = back.iter().map(|item| item.name.as_str()).collect();
            assert_eq!(names, ["tree", "later.txt"]);
        }
    }

    /// The undo of a move across drives, which the engine stops at the first path past `MAX_PATH`
    /// as it does the move: what it had put back stays, the rest follows, and nothing is left at
    /// the copy. An item whose old name is taken stays where it is.
    #[test]
    fn an_undo_the_engine_stopped_is_finished() {
        let at = Place::new(ANOTHER_DRIVE);
        Place::write(&at.dst, r"tree\a.txt", "a");
        Place::write(&at.src, r"tree\left\b.txt", "b");
        Place::write(&at.src, "later.txt", "later");
        Place::write(&at.src, "taken.txt", "moved");
        Place::write(&at.dst, "taken.txt", "newer");
        let back = |name: &str| PutBack {
            now: at.src.join(name).to_string_lossy().into_owned(),
            parent: at.dst.clone(),
            name: name.into(),
        };
        let items = [back("tree"), back("later.txt"), back("taken.txt")];
        let stop = |rel: &str, reason| ItemFailure::new(at.src.join(rel), reason, String::new());
        let failed = [
            stop("taken.txt", FailReason::NameTaken),
            stop(r"tree\left", FailReason::PathTooLong),
        ];
        let progress = Arc::new(OpProgress::default());
        let result =
            complete_put_back(&items, Ok(OpOutcome::Cancelled), &failed, &progress).unwrap();
        assert_eq!(
            reasons(&result),
            [("taken.txt".to_owned(), FailReason::NameTaken)]
        );
        for (rel, body) in [
            (r"tree\a.txt", "a"),
            (r"tree\left\b.txt", "b"),
            ("later.txt", "later"),
            ("taken.txt", "newer"),
        ] {
            assert_eq!(fs::read_to_string(at.dst.join(rel)).unwrap(), body);
        }
        assert!(!at.src.join("tree").exists() && !at.src.join("later.txt").exists());
        assert_eq!(
            fs::read_to_string(at.src.join("taken.txt")).unwrap(),
            "moved"
        );
    }

    /// Without a long path, and once cancelled, the engine's own answer stands.
    #[test]
    fn an_undo_without_long_paths_is_left_alone() {
        let at = Place::new(ANOTHER_DRIVE);
        let stays = Place::write(&at.src, "a.txt", "a");
        let items = [PutBack {
            now: stays.to_string_lossy().into_owned(),
            parent: at.dst,
            name: "a.txt".into(),
        }];
        let progress = Arc::new(OpProgress::default());
        let of = |reason| [ItemFailure::new(stays.clone(), reason, String::new())];
        let ask = |failed: &[ItemFailure]| {
            complete_put_back(&items, Ok(OpOutcome::Cancelled), failed, &progress)
        };
        assert!(ask(&of(FailReason::InUse)).is_err());
        progress.request_cancel();
        assert!(ask(&of(FailReason::PathTooLong)).is_err());
        assert!(stays.exists());
    }

    /// A file that couldn't be copied stays where it is, reported with its own reason, while the
    /// others move; no undo is offered for half a move.
    #[test]
    fn a_file_that_fails_to_copy_is_never_deleted() {
        let at = Place::new(ANOTHER_DRIVE);
        let refused = format!("{REFUSED}.txt");
        let stays = Place::write(&at.src, &format!(r"tree\sub\{refused}"), "mine");
        let goes = Place::write(&at.src, r"tree\sub\fine.txt", "fine");
        let op = at.op(&["tree"], true);
        let (result, undo) = finish(
            &op,
            (stopped_on(at.src.join("tree")), EngineUndo::Recorded(None)),
        );
        assert_eq!(reasons(&result), [(refused, FailReason::AccessDenied)]);
        assert_eq!(fs::read_to_string(&stays).unwrap(), "mine");
        assert!(!goes.exists());
        assert_eq!(
            fs::read_to_string(at.dst.join(r"tree\sub\fine.txt")).unwrap(),
            "fine"
        );
        assert!(matches!(undo, EngineUndo::Unrecorded));
    }

    /// The same file refused in a copy is reported, not taken for copied.
    #[test]
    fn a_file_refused_in_a_copy_is_reported() {
        let at = Place::new("dst");
        let refused = format!("{REFUSED}.txt");
        Place::write(&at.src, &format!(r"tree\{refused}"), "mine");
        let op = at.op(&["tree"], false);
        let (result, _) = finish(
            &op,
            (stopped_on(at.src.join("tree")), EngineUndo::Recorded(None)),
        );
        assert_eq!(reasons(&result), [(refused, FailReason::AccessDenied)]);
    }

    /// A file whose copy isn't the same stays: another size, or as big with other bytes. One that
    /// is the same but for its time goes.
    #[test]
    fn only_a_complete_copy_lets_its_source_go() {
        let at = Place::new(ANOTHER_DRIVE);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_hours(416_666);
        for (name, source, copy) in [
            ("shorter.txt", "whole", "who"),
            ("other.txt", "whole", "WHOLE"),
            ("same.txt", "whole", "whole"),
        ] {
            Place::write(&at.src, &format!(r"tree\{name}"), source);
            let there = Place::write(&at.dst, &format!(r"tree\{name}"), copy);
            fs::OpenOptions::new()
                .write(true)
                .open(there)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let tree = at.src.join("tree");
        let removed = remove_moved(&tree, &at.dst.join("tree"), &OpProgress::default());
        let mut kept: Vec<(String, FailReason)> =
            removed.kept.iter().map(|f| (f.name(), f.reason)).collect();
        kept.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            kept,
            [
                ("other.txt".to_owned(), FailReason::NameTaken),
                ("shorter.txt".to_owned(), FailReason::NameTaken),
            ]
        );
        assert!(removed.any);
        assert!(tree.join("other.txt").exists() && tree.join("shorter.txt").exists());
        assert!(!tree.join("same.txt").exists());
    }

    /// A source and a copy that are one file by two paths: nothing is deleted.
    #[test]
    fn a_file_is_never_deleted_as_its_own_copy() {
        let at = Place::new("dst");
        let file = Place::write(&at.src, r"tree\a.txt", "only one");
        let link = at.dst.join("tree");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(at.src.join("tree"))
            .output();
        if !made.is_ok_and(|o| o.status.success()) {
            return;
        }
        let meta = fs::symlink_metadata(&file).unwrap();
        let progress = OpProgress::default();
        let kept = remove_copied(&file, &link.join("a.txt"), &meta, &progress);
        assert!(kept.is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "only one");
        // The junction itself, never what it points to.
        let _ = fs::remove_dir(&link);
    }

    /// Cancelled: nothing of the source goes.
    #[test]
    fn a_cancelled_move_keeps_its_source() {
        let at = Place::new(ANOTHER_DRIVE);
        let file = Place::write(&at.src, r"tree\a.txt", "a");
        let progress = Arc::new(OpProgress::default());
        progress.request_cancel();
        let op = at.op(&["tree"], true);
        let done = (stopped_on(at.src.join("tree")), EngineUndo::Recorded(None));
        let (result, _) = complete(&op, done, &progress);
        assert!(matches!(result, Ok(OpOutcome::Cancelled)), "{result:?}");
        assert!(file.exists());
    }

    /// The engine couldn't be handed the item at all (its drive keeps no 8.3 names): all of it is
    /// done here, and an item whose name is taken is refused, never replaced.
    #[test]
    fn what_the_engine_could_not_be_handed_is_copied() {
        let at = Place::new("dst");
        Place::write(&at.src, "a.txt", "a");
        Place::write(&at.src, "taken.txt", "new");
        Place::write(&at.dst, "taken.txt", "old");
        let op = at.op(&["a.txt", "taken.txt"], false);
        let refused = Err(PlatformError::Path {
            path: PathBuf::from(format!(r"C:\{}", "d".repeat(270))),
            source: crate::types::OsError::new(0, "not found"),
        });
        let (result, _) = finish(&op, (refused, EngineUndo::Recorded(None)));
        assert_eq!(
            reasons(&result),
            [("taken.txt".to_owned(), FailReason::NameTaken)]
        );
        assert_eq!(fs::read_to_string(at.dst.join("a.txt")).unwrap(), "a");
        assert_eq!(fs::read_to_string(at.dst.join("taken.txt")).unwrap(), "old");
    }
}
