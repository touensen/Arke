// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! This program's own exe, where it is now.
//!
//! A running exe can be renamed, or moved to another folder of its drive: Windows keeps it open
//! sharing delete, which allows both (a move to another drive copies it and then fails to delete
//! it, so the running file stays). `std::env::current_exe` keeps giving the path the program was
//! started from. So the resident Arke opens its exe once at the start ([`hold`]), sharing
//! everything so the handle holds nothing back, and asks the file system where that very file is
//! when its folder says it changed ([`image_now`]); what it moved to is noted with [`set_moved`],
//! and [`path`] gives it from then on to everything that starts or names this exe.
//!
//! [`path`] is `current_exe` until something moved: the file system's own name for the exe
//! ([`image_now`]) can differ from the path it was started by (a junction in between, as Scoop
//! has, a short 8.3 name, another letter case), and what was registered by that path must stay.

use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::PathBuf;
use std::sync::OnceLock;

use parking_lot::RwLock;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
};

/// The exe, open since [`hold`]; `None` when it couldn't be opened.
static IMAGE: OnceLock<Option<std::fs::File>> = OnceLock::new();
/// Where the exe went, once it was followed ([`set_moved`]).
static MOVED: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Opens the exe, so [`image_now`] can tell where it is later. Call it at the start, before the
/// exe can have moved; later calls change nothing. One open, which shares reading, writing and
/// deleting, so the exe can still be renamed, moved or replaced as before.
pub fn hold() {
    IMAGE.get_or_init(|| {
        use std::os::windows::fs::OpenOptionsExt as _;
        let exe = std::env::current_exe().ok()?;
        std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .open(exe)
            .inspect_err(|err| log::info!("own exe: can't keep it open to follow it: {err}"))
            .ok()
    });
}

/// Where the file system has the exe opened by [`hold`] now (`C:\...`, the names as they are on
/// the disk); `None` before [`hold`] or when it can't say. One query of the file system.
pub fn image_now() -> Option<PathBuf> {
    let file = IMAGE.get()?.as_ref()?;
    let handle = HANDLE(file.as_raw_handle());
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open for as long as the static holds the file; buf is writable
        // for the length the wrapper passes.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            let raw = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
            return Some(arke_core::link::strip_verbatim(&raw));
        }
        // Too small: `len` is the size it needs, the terminator included.
        buf.resize(len, 0);
    }
}

/// Notes that the exe is at `path` now, for [`path`].
pub fn set_moved(path: PathBuf) {
    *MOVED.write() = Some(path);
}

/// The exe of this program: where it moved to while it runs ([`set_moved`]), otherwise the path it
/// was started from.
///
/// # Errors
/// As `std::env::current_exe`.
pub fn path() -> std::io::Result<PathBuf> {
    let moved = MOVED.read().clone();
    moved.map_or_else(std::env::current_exe, Ok)
}
