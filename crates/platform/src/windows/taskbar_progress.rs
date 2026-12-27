// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The progress bar on a window's taskbar button (`ITaskbarList3`), for file operations under way
//! (#895).
//!
//! The calls go to the shell's taskbar, which can be slow or stuck, so they are made by a thread
//! of their own that the UI thread only hands requests to; nothing here waits for the taskbar. A
//! window with no button (not shown yet, or the shell restarted) is skipped without a word.

use std::sync::OnceLock;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList,
};

use crate::types::{TaskbarProgress, WindowRef};
use crate::windows::fileops::Com;

type Request = (WindowRef, TaskbarProgress);

/// Where requests go: the thread that talks to the taskbar, started by the first one (`None` when
/// it couldn't be started).
static WORKER: OnceLock<Option<flume::Sender<Request>>> = OnceLock::new();

/// Shows `progress` on `window`'s taskbar button. Returns at once.
pub fn set(window: WindowRef, progress: TaskbarProgress) {
    if let Some(requests) = WORKER.get_or_init(start) {
        // The thread only ends with the process.
        let _ = requests.send((window, progress));
    }
}

fn start() -> Option<flume::Sender<Request>> {
    let (tx, rx) = flume::unbounded();
    match std::thread::Builder::new()
        .name("taskbar progress".into())
        .spawn(move || run(&rx))
    {
        Ok(_) => Some(tx),
        Err(err) => {
            log::warn!("no thread for the taskbar progress: {err}");
            None
        }
    }
}

fn run(requests: &flume::Receiver<Request>) {
    let Ok(_com) = Com::init_waiting() else {
        log::warn!("taskbar progress: COM isn't available");
        return;
    };
    let mut list: Option<ITaskbarList3> = None;
    while let Ok((window, progress)) = requests.recv() {
        if list.is_none() {
            list = taskbar_list();
        }
        if let Some(list) = &list {
            apply(list, window, progress);
        }
    }
}

fn taskbar_list() -> Option<ITaskbarList3> {
    // SAFETY: COM is initialized on this thread; the class id is a constant.
    let made: windows::core::Result<ITaskbarList3> =
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) };
    let list = made
        .inspect_err(|err| log::warn!("taskbar progress: no taskbar list: {err}"))
        .ok()?;
    // SAFETY: a valid interface just created on this thread.
    unsafe { list.HrInit() }
        .inspect_err(|err| log::warn!("taskbar progress: the taskbar list wouldn't start: {err}"))
        .ok()?;
    Some(list)
}

fn apply(list: &ITaskbarList3, window: WindowRef, progress: TaskbarProgress) {
    let hwnd = HWND(window.raw() as *mut core::ffi::c_void);
    let (flag, share) = match progress {
        TaskbarProgress::Off => (TBPF_NOPROGRESS, None),
        TaskbarProgress::Indeterminate => (TBPF_INDETERMINATE, None),
        TaskbarProgress::Percent(share) => (TBPF_NORMAL, Some(share)),
        TaskbarProgress::Paused(share) => (TBPF_PAUSED, Some(share)),
    };
    if let Some(share) = share {
        // SAFETY: a valid interface on its own thread; the window is a plain handle, which the
        // call checks.
        let _ = unsafe { list.SetProgressValue(hwnd, u64::from(share.min(100)), 100) };
    }
    // Errors are for a window with no taskbar button (not shown yet, a tool window, or the
    // shell restarted), which has nothing to show.
    // SAFETY: as above.
    let _ = unsafe { list.SetProgressState(hwnd, flag) };
}
