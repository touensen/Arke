// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Recycle Bin page on Linux, over the trash of the freedesktop.org specification
//! (`arke_platform::linux::trash`): the items of every trash as the page's rows, restoring them,
//! and deleting them for good with the same report of what failed as on Windows.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use arke_core::failure::FailReason;
use arke_platform::linux::trash::{self, PurgeError, TrashedItem};

use crate::shell::{ItemFailure, OpOutcome, OpProgress, RecycledItem, ShellError};

/// The row for `item`. Its path in the trash is the row's key (`now`), so one that is not valid
/// text has none the page could hand back: it is left out (a name like that is rare).
fn recycled(item: TrashedItem) -> Option<RecycledItem> {
    let Some(now) = item.in_trash.to_str() else {
        log::debug!("recycle bin: {} is not valid text", item.in_trash.display());
        return None;
    };
    let name = item.original.file_name().map_or_else(
        || item.original.to_string_lossy().into_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let from = item.original.parent().map_or_default(Path::to_path_buf);
    Some(RecycledItem {
        now: now.to_owned(),
        name,
        from,
        deleted: item.deleted,
        size: item.size,
        is_dir: item.is_dir,
    })
}

/// The items of all trashes, handed to `found` as they are read (it returns `false` to stop).
pub(super) fn list(found: &mut dyn FnMut(Vec<RecycledItem>) -> bool) {
    trash::list_each(&mut |items| {
        let batch: Vec<RecycledItem> = items.into_iter().filter_map(recycled).collect();
        batch.is_empty() || found(batch)
    });
}

/// Puts `items` back where they were deleted from. One that can't go back (something is there
/// now, the folder can't be made) is reported by name while the rest still go.
pub(super) fn restore(items: &[RecycledItem]) -> Result<OpOutcome, ShellError> {
    let mut failed = Vec::new();
    for item in items {
        if let Err(error) = trash::restore(Path::new(&item.now)) {
            failed.push(failure(item.from.join(&item.name), &error));
        }
    }
    if failed.is_empty() {
        Ok(OpOutcome::Done)
    } else {
        Err(ShellError::Items { failed })
    }
}

/// Deletes `items` for good, as the Windows Recycle Bin does: progress goes to `progress`
/// (the items done of all, `done` files and folders removed), `progress.cancel` stops
/// before the next file, and the items that fail are reported by name while the rest still go.
/// Nothing is deleted if one of the items is not in a trash.
pub(super) fn purge(
    items: &[RecycledItem],
    progress: &OpProgress,
) -> Result<OpOutcome, ShellError> {
    if let Some(stray) = items.iter().find(|i| !trash::is_item(Path::new(&i.now))) {
        return Err(ShellError::Missing {
            name: stray.now.clone(),
        });
    }
    progress.set_work_total(u64::try_from(items.len()).unwrap_or(u64::MAX), false);
    let mut failed: Vec<ItemFailure> = Vec::new();
    let mut cancelled = false;
    let mut partial: Option<&RecycledItem> = None;
    for item in items {
        if progress.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let done_before = progress.done.load(Ordering::Relaxed);
        let result = trash::purge(Path::new(&item.now), &mut || {
            progress.done.fetch_add(1, Ordering::Relaxed);
            !progress.cancel.load(Ordering::Relaxed)
        });
        match result {
            Ok(true) => {}
            Ok(false) => {
                cancelled = true;
                // Started on but not finished: what is left stays in the trash.
                if progress.done.load(Ordering::Relaxed) > done_before {
                    partial = Some(item);
                }
            }
            Err(PurgeError { path, error }) => {
                failed.push(failure(shown_path(&path, item), &error));
            }
        }
        if cancelled {
            break;
        }
        progress.add_work_done(1);
    }
    match (cancelled, partial) {
        (true, None) if failed.is_empty() => Ok(OpOutcome::Cancelled),
        (true, partial) => Err(ShellError::Stopped {
            partial: partial.map(|item| item.name.clone()),
            failed,
        }),
        (false, _) if failed.is_empty() => Ok(OpOutcome::Done),
        (false, _) => Err(ShellError::Items { failed }),
    }
}

/// Whether deleting `path` can go to a trash.
pub(super) fn has_bin(path: &Path) -> bool {
    trash::can_trash(path)
}

/// A failed path inside an item's data, as the user knows it: under where the item was deleted
/// from. The item itself and its record are the item's original path.
fn shown_path(real: &Path, item: &RecycledItem) -> PathBuf {
    let shown = item.from.join(&item.name);
    match real.strip_prefix(&item.now) {
        Ok(inside) if !inside.as_os_str().is_empty() => shown.join(inside),
        _ => shown,
    }
}

/// `error` as the failure of `path`, with the system's text for it.
fn failure(path: PathBuf, error: &io::Error) -> ItemFailure {
    let reason = match error.kind() {
        io::ErrorKind::PermissionDenied => FailReason::AccessDenied,
        io::ErrorKind::NotFound => FailReason::Gone,
        io::ErrorKind::AlreadyExists => FailReason::NameTaken,
        io::ErrorKind::ReadOnlyFilesystem => FailReason::ReadOnly,
        io::ErrorKind::StorageFull => FailReason::DiskFull,
        _ => FailReason::Other,
    };
    let text = error.to_string();
    // Without the trailing "(os error N)".
    let detail = text
        .rfind(" (os error")
        .map_or(text.as_str(), |at| text[..at].trim_end())
        .to_owned();
    ItemFailure::new(path, reason, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(now: &str, from: &str, name: &str) -> RecycledItem {
        RecycledItem {
            now: now.to_owned(),
            name: name.to_owned(),
            from: PathBuf::from(from),
            deleted: None,
            size: 0,
            is_dir: true,
        }
    }

    #[test]
    fn a_failure_inside_an_item_is_shown_under_its_original_place() {
        let it = item("/t/files/d", "/home/me/docs", "d");
        assert_eq!(
            shown_path(Path::new("/t/files/d/sub/x"), &it),
            Path::new("/home/me/docs/d/sub/x")
        );
        assert_eq!(
            shown_path(Path::new("/t/files/d"), &it),
            Path::new("/home/me/docs/d")
        );
        assert_eq!(
            shown_path(Path::new("/t/info/d.trashinfo"), &it),
            Path::new("/home/me/docs/d")
        );
    }

    #[test]
    fn failures_have_a_reason_and_the_systems_words() {
        let taken = failure(
            PathBuf::from("/a"),
            &io::Error::from(io::ErrorKind::AlreadyExists),
        );
        assert_eq!(taken.reason, FailReason::NameTaken);
        let denied = failure(PathBuf::from("/a"), &io::Error::from_raw_os_error(13));
        assert_eq!(denied.reason, FailReason::AccessDenied);
        assert!(!denied.detail.contains("os error"), "{}", denied.detail);
    }

    #[test]
    fn purge_refuses_what_is_not_in_a_trash() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keep.txt");
        std::fs::write(&file, "x").unwrap();
        let items = [item(&file.to_string_lossy(), "/somewhere", "keep.txt")];
        let progress = OpProgress::default();
        assert!(matches!(
            purge(&items, &progress),
            Err(ShellError::Missing { .. })
        ));
        assert!(file.exists());
    }
}
