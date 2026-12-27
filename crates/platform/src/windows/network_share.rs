// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Sharing a folder with people on the network, through Windows' own window for it: the one File
//! Explorer opens for "Give access to › Specific people" (#2141). Arke runs no sharing of its own.
//!
//! Both calls are in `ntshrui.dll`, looked up when first asked for: a Windows without it (a
//! stripped install) has no sharing, and Arke shows none.

use std::ffi::c_void;
use std::path::Path;
use std::sync::OnceLock;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::core::{BOOL, HRESULT, HSTRING, PCWSTR, s, w};

use crate::error::PlatformError;
use crate::types::WindowRef;

type IsShared = unsafe extern "system" fn(PCWSTR, BOOL) -> BOOL;
type ShowUi = unsafe extern "system" fn(HWND, PCWSTR) -> HRESULT;

/// The two entry points, or none where the DLL or one of them is missing.
fn calls() -> Option<(IsShared, ShowUi)> {
    static CALLS: OnceLock<Option<(IsShared, ShowUi)>> = OnceLock::new();
    *CALLS.get_or_init(|| {
        // SAFETY: a DLL load restricted to System32; the module stays loaded for the process.
        let module =
            unsafe { LoadLibraryExW(w!("ntshrui.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()?;
        // SAFETY: NUL-terminated literal names in a loaded module.
        let shared = unsafe { GetProcAddress(module, s!("IsPathSharedW")) }?;
        // SAFETY: as above.
        let show = unsafe { GetProcAddress(module, s!("ShowShareFolderUI")) }?;
        // SAFETY: the signature documented for it (shlobj.h).
        let shared = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, IsShared>(shared)
        };
        // SAFETY: as above.
        let show =
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, ShowUi>(show) };
        Some((shared, show))
    })
}

/// Whether Windows can share folders here at all.
pub fn can_share() -> bool {
    calls().is_some()
}

/// Whether `folder` is shared on the network now. Background thread: asks the server service.
pub fn is_shared(folder: &Path) -> bool {
    let Some((shared, _)) = calls() else {
        return false;
    };
    let folder = HSTRING::from(folder.as_os_str());
    // SAFETY: a NUL-terminated path alive through the call.
    unsafe { shared(PCWSTR(folder.as_ptr()), BOOL::from(true)) }.as_bool()
}

/// Opens Windows' window for choosing who `folder` is shared with, over `owner`, and waits until it
/// is closed. Background thread: it runs its own loop of messages there.
pub fn share_folder(folder: &Path, owner: Option<WindowRef>) -> Result<(), PlatformError> {
    let Some((_, show)) = calls() else {
        return Err(PlatformError::Unsupported);
    };
    let window = HWND(owner.map_or(std::ptr::null_mut(), |o| o.raw() as *mut c_void));
    let folder = HSTRING::from(folder.as_os_str());
    // SAFETY: this thread's own OLE start, undone below; the window needs it for its controls.
    unsafe { OleInitialize(None) }?;
    // SAFETY: a live window of this process or none, and a NUL-terminated path alive through the
    // call.
    let result = unsafe { show(window, PCWSTR(folder.as_ptr())) };
    // SAFETY: pairs with the successful OleInitialize above.
    unsafe { OleUninitialize() };
    result.ok()?;
    Ok(())
}
