// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Keeps Arke's own environment in step with the system's (#1568). Windows tells every top-level
//! window when the system or user variables change (`WM_SETTINGCHANGE`, "Environment"), and File
//! Explorer starts what it starts with the new ones. Arke stays running, so what it starts (a
//! terminal, a program from the menu) would get the values it had when it began.
//!
//! The variables the system holds are read in the background (`CreateEnvironmentBlock` for this
//! process's token, without this process's own variables), compared with the set read before, and
//! the difference is written into the process's environment with `SetEnvironmentVariableW`. Every
//! place Arke starts something inherits that environment: `ShellExecuteExW` and the shell's menu
//! verbs take no environment of their own, and `CreateProcess` without one takes the process's.
//!
//! `SetEnvironmentVariableW` is made for this: it and the calls that read the environment
//! (`GetEnvironmentVariableW`, what `std::env::var` uses on Windows, and the copy
//! `CreateProcess` makes) hold the same lock, so another thread reading while this one writes sees
//! the old value or the new, never half of one. `std::env::set_var` is `unsafe` for the C
//! library's `getenv`, which Windows' version doesn't use. The C runtime's own copy of the
//! environment (`getenv` in a native library Arke links) is not updated.

use arke_core::wide;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
use windows::Win32::System::Environment::{
    CreateEnvironmentBlock, DestroyEnvironmentBlock, SetEnvironmentVariableW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{Owned, PCWSTR};

use crate::env_sync::{Change, Var, parse_block, plan};

/// Starts the thread that follows the system's variables. Each `()` sent on the returned channel
/// says they may have changed; a notice sent while one is being handled is not lost, and several
/// in a row are one refresh.
pub(crate) fn start() -> flume::Sender<()> {
    let (tx, rx) = flume::bounded::<()>(1);
    crate::spawn_thread("env-sync", move || run(&rx));
    tx
}

fn run(notices: &flume::Receiver<()>) {
    // What the system held when Arke began is what a change is measured from.
    let Some(mut before) = system_vars() else {
        log::info!("environment: the system's variables could not be read");
        return;
    };
    while notices.recv().is_ok() {
        let Some(after) = system_vars() else {
            continue;
        };
        let changes = plan(&before, &after, &|name| std::env::var(name).ok());
        apply(&changes);
        before = after;
    }
}

fn apply(changes: &[Change]) {
    let mut failed = 0;
    for change in changes {
        let (name, value) = match change {
            Change::Set(name, value) => (name, Some(value)),
            Change::Remove(name) => (name, None),
        };
        let name = wide(name);
        let value = value.map(wide);
        let value = value
            .as_ref()
            .map_or_else(PCWSTR::null, |value| PCWSTR(value.as_ptr()));
        // SAFETY: both are NUL-terminated and outlive the call; a null value removes the variable.
        if unsafe { SetEnvironmentVariableW(PCWSTR(name.as_ptr()), value) }.is_err() {
            failed += 1;
        }
    }
    if !changes.is_empty() {
        log::info!(
            "environment: {} variables changed in the system, {failed} could not be applied",
            changes.len()
        );
    }
}

/// The variables the system holds for this user now (the machine's and the user's, expanded), or
/// `None` when they can't be read.
fn system_vars() -> Option<Vec<Var>> {
    let mut token = HANDLE::default();
    // SAFETY: plain call; the pseudo handle of this process needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: a process handle, and an out pointer that lives through the call.
    unsafe {
        OpenProcessToken(
            process,
            TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE,
            &raw mut token,
        )
    }
    .ok()?;
    // SAFETY: OpenProcessToken returned a new handle that only this function holds.
    let token = unsafe { Owned::new(token) };
    let mut block: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `block` is an out pointer that lives through the call; not inheriting leaves out
    // this process's own variables, so the block is the system's alone.
    unsafe { CreateEnvironmentBlock(&raw mut block, Some(*token), false) }.ok()?;
    let first = block.cast::<u16>().cast_const();
    let mut len = 0;
    // SAFETY: the block is NUL-ended entries followed by one more NUL; the loop below stops at the
    // first empty entry, and reads the second unit only after a NUL.
    let unit = |at: usize| unsafe { first.wrapping_add(at).read() };
    while unit(len) != 0 || unit(len + 1) != 0 {
        len += 1;
    }
    // SAFETY: the `len` units read above, which nothing changes while the block is held.
    let vars = parse_block(unsafe { std::slice::from_raw_parts(first, len) });
    // SAFETY: the block CreateEnvironmentBlock made above.
    let _ = unsafe { DestroyEnvironmentBlock(block) };
    Some(vars)
}
