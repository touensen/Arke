// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Windows "Open" dialog behind the Browse buttons in Settings (background image, "Open
//! with" program, settings import).
//!
//! `IFileOpenDialog` loads third-party shell extensions (namespace extensions, thumbnail and
//! preview handlers, icon overlays) into the process that shows it, and Arke never loads those
//! itself (see `shell_host.rs`). So the dialog runs in a short-lived child, `arke.exe
//! --pick-file`: Arke writes one JSON request line to its stdin, the child shows the dialog
//! owned by Arke's window (modal to it, as an in-process dialog would be) and writes one JSON
//! reply line with the chosen path, then exits.
//!
//! Arke waits for the reply on a background thread; the UI thread never blocks on the dialog.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::PCWSTR;

use crate::error::PlatformError;
use crate::types::PickRequest;
use crate::types::WindowRef;
use crate::windows::fileops::Com;
use arke_core::wide;

/// Starts arke.exe as a one-shot file dialog: no window of its own, no tray, no settings.
pub const PICK_ARG: &str = "--pick-file";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Serialize, Deserialize)]
struct Request {
    /// Arke's window, which owns the dialog.
    owner: Option<WindowRef>,
    pick: PickRequest,
}

/// The chosen file (`None` on cancel), or why the dialog failed.
#[derive(Debug, Serialize, Deserialize)]
struct Reply {
    result: Result<Option<PathBuf>, String>,
}

// ───────────────────────── Child side ─────────────────────────

/// Entry point of `arke.exe --pick-file`: one request in, one reply out.
pub fn run() {
    let mut line = String::new();
    let request = std::io::stdin()
        .read_line(&mut line)
        .ok()
        .and_then(|_| serde_json::from_str::<Request>(&line).ok());
    let reply = Reply {
        result: match request {
            Some(request) => show(&request.pick, request.owner).map_err(|e| e.to_string()),
            None => Err("bad request".into()),
        },
    };
    if let Ok(text) = serde_json::to_string(&reply) {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{text}").and_then(|()| out.flush());
    }
}

/// Shows the dialog and waits for it to close.
fn show(pick: &PickRequest, owner: Option<WindowRef>) -> Result<Option<PathBuf>, PlatformError> {
    let _com = Com::init()?;
    let title = wide(std::ffi::OsStr::new(&pick.title));
    let filter_name = wide(std::ffi::OsStr::new(&pick.filter_name));
    let patterns = wide(std::ffi::OsStr::new(&pick.patterns));
    let filters = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(filter_name.as_ptr()),
        pszSpec: PCWSTR(patterns.as_ptr()),
    }];
    // Every call below runs on this thread, where COM is initialized; every string pointer
    // handed to the dialog outlives the calls that use it.
    // SAFETY: as above.
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }?;
    // Files or folders; a dialog for folders takes no file types.
    let what = if pick.folders {
        FOS_PICKFOLDERS
    } else {
        // SAFETY: as above.
        unsafe { dialog.SetFileTypes(&filters) }?;
        FOS_FILEMUSTEXIST
    };
    // SAFETY: as above.
    unsafe { dialog.SetTitle(PCWSTR(title.as_ptr())) }?;
    // SAFETY: as above.
    let options = unsafe { dialog.GetOptions() }?;
    // SAFETY: as above.
    unsafe {
        dialog.SetOptions(
            options | what | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_DONTADDTORECENT,
        )
    }?;
    if let Some(folder) = &pick.folder {
        let folder = wide(folder.as_os_str());
        // SAFETY: as above.
        let item = unsafe {
            SHCreateItemFromParsingName::<_, _, windows::Win32::UI::Shell::IShellItem>(
                PCWSTR(folder.as_ptr()),
                None,
            )
        };
        if let Ok(item) = item {
            // Ignored: the dialog then opens where it would by itself.
            // SAFETY: as above.
            let _ = unsafe { dialog.SetFolder(&item) };
        }
    }
    let owner = owner.map(|h| HWND(h.raw() as *mut core::ffi::c_void));
    // SAFETY: as above; the call returns once the dialog closes.
    if let Err(e) = unsafe { dialog.Show(owner) } {
        return if e.code() == ERROR_CANCELLED.to_hresult() {
            Ok(None)
        } else {
            Err(e.into())
        };
    }
    // SAFETY: as above.
    let item = unsafe { dialog.GetResult() }?;
    // SAFETY: as above.
    let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }?;
    // Wide string as is, so unpaired surrogates in names survive.
    // SAFETY: a NUL-terminated string the call allocated.
    let path = PathBuf::from(std::ffi::OsString::from_wide(unsafe { name.as_wide() }));
    // SAFETY: allocated with CoTaskMemAlloc for this caller; copied above and freed once.
    unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
    Ok(Some(path))
}

// ───────────────────────── Arke side ─────────────────────────

/// Shows the dialog in a child process owned by `owner` and returns the chosen file, or `None`
/// on cancel. Blocks until the dialog closes; background thread.
pub fn pick(
    pick: &PickRequest,
    owner: Option<WindowRef>,
) -> Result<Option<PathBuf>, PlatformError> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    let request = serde_json::to_string(&Request {
        owner,
        pick: pick.clone(),
    })
    .map_err(PlatformError::Encode)?;
    let mut child = Command::new(crate::paths::own_exe()?)
        .arg(PICK_ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    // Arke has the foreground; let the child bring its dialog to the front. Ignored: when
    // refused, the dialog opens behind Arke's window, and there is nothing else to try.
    // SAFETY: plain Win32 call taking the child's PID.
    let _ = unsafe { AllowSetForegroundWindow(child.id()) };
    let mut line = String::new();
    let talked = (|| -> std::io::Result<()> {
        if let Some(mut stdin) = child.stdin.take() {
            writeln!(stdin, "{request}")?;
        }
        if let Some(stdout) = child.stdout.take() {
            BufReader::new(stdout).read_line(&mut line)?;
        }
        Ok(())
    })();
    let _ = child.wait();
    // A modal dialog disables its owner and enables it again when it closes. If the child died
    // with the dialog open that never happened; don't leave Arke's window disabled.
    if let Some(owner) = owner {
        let hwnd = HWND(owner.raw() as *mut core::ffi::c_void);
        // SAFETY: plain Win32 call on Arke's own window handle.
        if !unsafe { IsWindowEnabled(hwnd) }.as_bool() {
            // Its result (whether the window was disabled before) says nothing we need.
            // SAFETY: plain Win32 call on Arke's own window handle.
            let _ = unsafe { EnableWindow(hwnd, true) };
        }
    }
    talked?;
    let reply: Reply = serde_json::from_str(line.trim()).map_err(|e| {
        log::warn!("picker: unreadable reply from the shell host: {e}");
        PlatformError::HostGone
    })?;
    reply.result.map_err(PlatformError::Host)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Requests and replies survive the pipe, including non-ASCII paths and a cancel.
    #[test]
    fn messages_cross_the_wire() {
        let request = Request {
            owner: Some(WindowRef::from_raw(0x1234)),
            pick: PickRequest {
                folders: false,
                title: "背景".into(),
                filter_name: "Images".into(),
                patterns: "*.png;*.jpg".into(),
                folder: Some(PathBuf::from(r"C:\Users\me\圖片")),
            },
        };
        let back: Request =
            serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
        assert_eq!(back.owner, Some(WindowRef::from_raw(0x1234)));
        assert_eq!(back.pick, request.pick);
        for result in [
            Ok(Some(PathBuf::from(r"D:\相片\a.png"))),
            Ok(None),
            Err("x".to_string()),
        ] {
            let reply = Reply {
                result: result.clone(),
            };
            let back: Reply =
                serde_json::from_str(&serde_json::to_string(&reply).unwrap()).unwrap();
            assert_eq!(back.result, result);
        }
    }
}
