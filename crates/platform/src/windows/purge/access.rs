// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Whether "access denied" while emptying the Recycle Bin is a missing permission (#1218).
//!
//! Right after an item goes to the bin, the shell, the indexer or a scanner may still hold it, and
//! deleting it is refused for a moment (#899): no missing permission, and the bin calls it busy.
//! But some items are only an administrator's to remove, such as a folder deleted from another
//! account's bin (`SYSTEM`'s `S-1-5-18`), which keeps its owner's permissions inside: it can't be
//! listed, nor what it holds deleted.
//!
//! Windows reports both as "access denied", but not underneath: opening the item again tells
//! `STATUS_ACCESS_DENIED` (the permissions say no) from `STATUS_DELETE_PENDING`, a mapped file's
//! `STATUS_CANNOT_DELETE` or a sharing violation (something holds it). The item is opened the way
//! the delete needs it, to delete it and, a folder, to list it; nothing is changed.

use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;

use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

/// `STATUS_ACCESS_DENIED`: the item's permissions refuse it.
const STATUS_ACCESS_DENIED: i32 = 0xC000_0022_u32.cast_signed();

#[link(name = "ntdll")]
unsafe extern "system" {
    /// The NT status behind this thread's last Win32 error.
    fn RtlGetLastNtStatus() -> i32;
}

/// Whether this user's permissions refuse deleting `path` (its real path, `\\?\` form): opening it
/// to delete it, or (a folder) to list it, is refused by its permissions. Not when something only
/// holds it, it is gone, or it opens.
pub(super) fn lacks_permission(path: &Path) -> bool {
    if refused(path, DELETE.0) {
        return true;
    }
    // Deleting a folder starts with listing it.
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
        && refused(path, FILE_LIST_DIRECTORY.0)
}

/// Whether opening `path` for `access` is refused by its permissions (its real path, `\\?\`
/// form); a reparse point is opened itself, not what it leads to.
pub(crate) fn refused(path: &Path, access: u32) -> bool {
    // The standard library's open: on failure it only reads the last error, where the `windows`
    // crate's wrapper also asks COM for error details, which replaces the thread's NT status.
    let opened = std::fs::OpenOptions::new()
        .access_mode(access)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path);
    if opened.is_ok() {
        return false;
    }
    // SAFETY: no arguments; read right after the failed open, on the same thread.
    let status = unsafe { RtlGetLastNtStatus() };
    status == STATUS_ACCESS_DENIED
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user may delete and list what they make; something that isn't there is no refusal.
    #[test]
    fn the_users_own_items_are_not_refused() {
        let dir = std::env::temp_dir().join(format!("arke-access-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mine.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(!lacks_permission(&file));
        assert!(!lacks_permission(&dir));
        assert!(!lacks_permission(&dir.join("not there.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
