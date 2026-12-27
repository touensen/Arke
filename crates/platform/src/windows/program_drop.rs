// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Files dropped on a program (#458): it starts with them as its arguments, as File Explorer
//! starts a program, a batch script or a shortcut that files are dropped on.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::error::PlatformError;
use arke_core::wide;

/// Starts `program` (a program, a batch script, or a shortcut, which Windows follows) with
/// `files` as its arguments, in the program's folder, as File Explorer does for files dropped on
/// it. Returns once it has started. Background thread.
pub fn run_with_files(program: &Path, files: &[PathBuf]) -> Result<(), PlatformError> {
    start(
        program.as_os_str(),
        &crate::terminal::argument(program, arguments(files)),
        program.parent(),
        false,
    )
}

/// Asks Windows to start `program` with the command line `args` in `dir`, as a double click
/// would. `quiet`: a program that isn't there is only the error returned, not a message of
/// Windows' too. Returns once it has started. Background thread.
pub(super) fn start(
    program: &OsStr,
    args: &OsStr,
    dir: Option<&Path>,
    quiet: bool,
) -> Result<(), PlatformError> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    let file = wide(program);
    let params = wide(args);
    let dir = dir.map(|p| wide(p.as_os_str()));
    // SAFETY: initializes STA on this background thread; ShellExecuteEx needs COM.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: return only when started, since this thread exits right after.
        fMask: if quiet {
            SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI
        } else {
            SEE_MASK_NOASYNC
        },
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info stay valid for the call.
    let started = unsafe { ShellExecuteExW(&raw mut info) };
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    started?;
    Ok(())
}

/// `files` as a command line of arguments: each in quotes (a Windows path holds none), with the
/// backslashes that end one doubled, so `"C:\"` doesn't read as an escaped quote.
pub fn arguments(files: &[PathBuf]) -> OsString {
    let mut line = OsString::new();
    for (i, file) in files.iter().enumerate() {
        if i > 0 {
            line.push(" ");
        }
        line.push("\"");
        line.push(file.as_os_str());
        let trailing = file
            .as_os_str()
            .to_string_lossy()
            .chars()
            .rev()
            .take_while(|c| *c == '\\')
            .count();
        line.push("\\".repeat(trailing));
        line.push("\"");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_file_is_one_quoted_argument() {
        let files = [
            PathBuf::from(r"C:\a b\x.txt"),
            PathBuf::from(r"D:\y.txt"),
            PathBuf::from(r"E:\"),
        ];
        assert_eq!(
            arguments(&files),
            OsString::from(r#""C:\a b\x.txt" "D:\y.txt" "E:\\""#)
        );
        assert_eq!(arguments(&[]), OsString::new());
    }
}
