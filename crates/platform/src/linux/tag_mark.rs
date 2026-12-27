// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The copy of an item's tags kept with the item itself: the `user.xdg.tags` attribute, names
//! separated by commas, which file managers and tools on Linux share. Reading and writing it
//! changes neither the data nor the date it was modified.
//!
//! Everything here opens files: background threads only.

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use arke_core::tags::{FileId, Mark, mark_names, merged, read_mark_names};

use crate::tag_mark::Whereabouts;

const ATTRIBUTE: &CStr = c"user.xdg.tags";
/// Longest value read: what ext4 has room for beside the others.
const LONGEST: usize = 64 * 1024;

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn read_attribute(path: &CStr) -> io::Result<Vec<Mark>> {
    let mut value = vec![0u8; LONGEST];
    // SAFETY: `path` and the name are NUL-terminated, and `value` is writable for its length.
    let read = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            ATTRIBUTE.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    let Ok(read) = usize::try_from(read) else {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA) => Ok(Vec::new()),
            _ => Err(error),
        };
    };
    Ok(read_mark_names(&String::from_utf8_lossy(&value[..read])))
}

/// The tags kept with the item at `path`; none where it has none or can't have any.
pub fn read(path: &Path) -> Vec<Mark> {
    c_path(path)
        .and_then(|path| read_attribute(&path))
        .unwrap_or_default()
}

/// Keeps the `now` tags with the item at `path`, beside those there that aren't `ours`. An error
/// where nothing can be kept with it, which is no failure of the tagging: Arke's list has them.
pub fn write(path: &Path, now: &[Mark], ours: &dyn Fn(&str) -> bool) -> io::Result<()> {
    let path = c_path(path)?;
    let says = read_attribute(&path)?;
    let text = mark_names(&merged(&says, now, ours));
    if text == mark_names(&says) {
        return Ok(());
    }
    let done = if text.is_empty() {
        // SAFETY: `path` and the name are NUL-terminated.
        unsafe { libc::lremovexattr(path.as_ptr(), ATTRIBUTE.as_ptr()) }
    } else {
        // SAFETY: `path` and the name are NUL-terminated, and `text` is readable for its length.
        unsafe {
            libc::lsetxattr(
                path.as_ptr(),
                ATTRIBUTE.as_ptr(),
                text.as_ptr().cast(),
                text.len(),
                0,
            )
        }
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The number the file system knows the item at `path` by.
pub fn file_id(path: &Path) -> Option<FileId> {
    let metadata = path.symlink_metadata().ok()?;
    Some(FileId {
        volume: metadata.dev(),
        item: metadata.ino().into(),
    })
}

/// Where the item numbered `_id` is, which was at `_last`: Linux finds nothing by its number for
/// a program without special rights.
pub const fn locate(_id: FileId, _last: &Path) -> Whereabouts {
    Whereabouts::Unknown
}
