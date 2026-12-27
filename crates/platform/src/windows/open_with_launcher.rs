// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows' "How do you want to open this file?" window as File Explorer shows it on Windows 10: with
//! "Always use this app" (#1004), and for Properties "Change…" as "How do you want to open .txt
//! files from now on?" (#1019).
//!
//! The documented `SHOpenWithDialog` offers neither on Windows 10: whatever its flags, it only opens
//! the file once, and with `OAIF_FORCE_REGISTRATION` it says to go to Settings › Apps › Default apps
//! (build 19045, every combination of its flags tried). A file's own `openas` verb does offer
//! "Always", but invoking it loads the file type's context menu extensions into Arke, where nothing
//! third-party goes. File Explorer asks the COM server of `OpenWith.exe`, which is what is done here.
//! On Windows 11 `SHOpenWithDialog` says the same about Settings by now (#1865, build 28000), where
//! this shows "Select a default app for .txt files"; opening a file once has its verb there.
//!
//! The interface isn't documented. A Windows that changed it would give it another id, and then
//! [`Launcher::start`] fails with nothing shown and the caller falls back to `SHOpenWithDialog`.
//! Without a window of the caller's in front, Windows 11 shows nothing.
//! The window is `OpenWith.exe`'s, so nothing else loads into Arke.

use std::path::Path;

use arke_core::wide;
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoAllowSetForegroundWindow, CoCreateInstance,
};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface as _, PCWSTR, interface};

use crate::windows::long_path;

/// The class `OpenWith.exe` serves (`HKCR\Unknown\shell\openas\command`, `DelegateExecute`).
const LAUNCHER: GUID = GUID::from_u128(0xe44e9428_bdbc_4987_a099_40dc8fd255e7);

mod com {
    #![expect(
        clippy::transmute_ptr_to_ptr,
        reason = "in what the macro writes; only on its trait does it have no effect"
    )]
    use super::{HRESULT, HWND, IUnknown, IUnknown_Vtbl, PCWSTR, interface};

    #[interface("6a283fe2-ecfa-4599-91c4-e80957137b26")]
    pub(super) unsafe trait IOpenWithLauncher: IUnknown {
        pub(super) fn launch(&self, owner: HWND, path: PCWSTR, flags: i32) -> HRESULT;
    }
}
use com::IOpenWithLauncher;

/// What the window is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Open the file with the app picked, and, where "Always" is ticked, its type from now on.
    Open,
    /// Only pick the app that opens the file's type from now on: nothing is opened.
    Default,
}

impl Ask {
    /// The launcher's flags: 1 asks although the type has an app, 4 opens nothing.
    const fn flags(self) -> i32 {
        match self {
            Self::Open => 1,
            Self::Default => 4,
        }
    }
}

/// `OpenWith.exe`, ready to ask.
pub struct Launcher(IOpenWithLauncher);

impl Launcher {
    /// Starts it. Where this fails nothing was shown, so the caller may ask another way. A
    /// background thread with COM initialized.
    pub fn start() -> windows::core::Result<Self> {
        // SAFETY: COM is initialized on this thread; a part of Windows, in a process of its own.
        unsafe { CoCreateInstance(&LAUNCHER, None, CLSCTX_LOCAL_SERVER) }.map(Self)
    }

    /// Shows the window for `path`, over `owner`. Blocks until it closes; closing it without a
    /// choice is no error.
    pub fn show(&self, path: &Path, owner: Option<HWND>, ask: Ask) -> windows::core::Result<()> {
        // Past `MAX_PATH`, by a form short enough (#645).
        let file = wide(long_path::shell_form(path).as_os_str());
        // Ignored: without it the window may open behind Arke's.
        let _ = self.0.cast::<IUnknown>().and_then(|launcher| {
            // SAFETY: the launcher is a valid interface; nothing is reserved.
            unsafe { CoAllowSetForegroundWindow(&launcher, None) }
        });
        // SAFETY: `file` is NUL-terminated and outlives the call; owner is Arke's own window or
        // none.
        let shown = unsafe {
            self.0.launch(
                owner.unwrap_or_default(),
                PCWSTR(file.as_ptr()),
                ask.flags(),
            )
        };
        log::info!("open with ({ask:?}) closed: {shown:?}");
        if shown == ERROR_CANCELLED.to_hresult() {
            return Ok(());
        }
        shown.ok()
    }
}
