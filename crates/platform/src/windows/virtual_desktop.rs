// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Which of Arke's windows are on the virtual desktop in use (#664): a folder from another program,
//! Win+E or Arke started again reuse a window only from there, as File Explorer opens its window on
//! the desktop in use instead of switching to another one.
//!
//! The answer comes from `IVirtualDesktopManager::IsWindowOnCurrentVirtualDesktop`, the documented
//! interface. It asks the shell, which can be slow or stuck, and a COM call made on the UI thread
//! would let other messages in while it waits. So the calls are made by a thread of its own, and the
//! caller waits only briefly: whatever can't be told in time, or at all (no shell, a window it
//! doesn't know), counts as on the desktop in use, which is how every window counted before.

use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};

use crate::types::WindowRef;
use crate::windows::fileops::Com;

/// The windows to look at, and where the answer goes.
type Ask = (Vec<WindowRef>, flume::Sender<Vec<bool>>);

/// Where questions go: the thread that asks the shell, started by the first one (`None` when it
/// couldn't be started).
static WORKER: OnceLock<Option<flume::Sender<Ask>>> = OnceLock::new();

/// How long a caller waits for the shell's answer; the shell answers in well under a millisecond
/// when it is responsive.
const WAIT: Duration = Duration::from_millis(200);

/// Whether each of `windows` is on the virtual desktop in use, in the same order. A window pinned to
/// every desktop is on it. When the shell can't tell (or not in time) every window counts as on it.
pub fn on_current_desktop(windows: &[WindowRef]) -> Vec<bool> {
    let all_here = || vec![true; windows.len()];
    if windows.is_empty() {
        return Vec::new();
    }
    let Some(worker) = WORKER.get_or_init(start) else {
        return all_here();
    };
    let (reply, answer) = flume::bounded(1);
    if worker.send((windows.to_vec(), reply)).is_err() {
        // The thread ended (COM wasn't available there).
        return all_here();
    }
    match answer.recv_timeout(WAIT) {
        Ok(here) if here.len() == windows.len() => here,
        Ok(_) => all_here(),
        Err(_) => {
            log::info!(
                "virtual desktops: no answer from the shell within {} ms, every window counts as \
                 on this desktop",
                WAIT.as_millis()
            );
            all_here()
        }
    }
}

fn start() -> Option<flume::Sender<Ask>> {
    let (tx, rx) = flume::unbounded();
    match std::thread::Builder::new()
        .name("virtual desktops".into())
        .spawn(move || run(&rx))
    {
        Ok(_) => Some(tx),
        Err(err) => {
            log::warn!("no thread for the virtual desktop checks: {err}");
            None
        }
    }
}

fn run(asks: &flume::Receiver<Ask>) {
    let Ok(_com) = Com::init_waiting() else {
        log::warn!("virtual desktops: COM isn't available");
        return;
    };
    let mut manager: Option<IVirtualDesktopManager> = None;
    while let Ok((windows, reply)) = asks.recv() {
        if manager.is_none() {
            manager = desktop_manager();
        }
        let mut failed = false;
        let here: Vec<bool> = windows
            .iter()
            .map(|&window| match &manager {
                Some(manager) => on_current(manager, window).unwrap_or_else(|| {
                    failed = true;
                    true
                }),
                None => true,
            })
            .collect();
        // The caller may have stopped waiting: nothing to do then.
        let _ = reply.send(here);
        if failed {
            // The shell may have restarted, which leaves this object disconnected: the next
            // question makes a new one.
            manager = None;
        }
    }
}

fn desktop_manager() -> Option<IVirtualDesktopManager> {
    // SAFETY: COM is initialized on this thread; the class id is a constant.
    let made: windows::core::Result<IVirtualDesktopManager> =
        unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) };
    made.inspect_err(|err| log::info!("virtual desktops: no desktop manager: {err}"))
        .ok()
}

/// Whether `window` is on the desktop in use; `None` when the shell can't tell.
fn on_current(manager: &IVirtualDesktopManager, window: WindowRef) -> Option<bool> {
    let hwnd = HWND(window.raw() as *mut core::ffi::c_void);
    // SAFETY: a valid interface on its own thread; the window is a plain handle, which the call
    // checks.
    unsafe { manager.IsWindowOnCurrentVirtualDesktop(hwnd) }
        .map(windows::core::BOOL::as_bool)
        .ok()
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetDesktopWindow, GetWindowThreadProcessId, HWND_MESSAGE, SMTO_NORMAL,
        SendMessageTimeoutW, WM_NULL,
    };

    use super::*;
    use crate::types::TaskbarProgress;

    /// The threads that wait for work between calls to the shell own no hidden window that never
    /// answers: another program sending it something would wait for as long as Arke runs.
    #[test]
    fn waiting_threads_leave_no_window_that_never_answers() {
        // SAFETY: plain call, no arguments.
        let window = WindowRef::from_raw(unsafe { GetDesktopWindow() }.0 as isize);
        assert_eq!(on_current_desktop(&[window]).len(), 1);
        crate::windows::taskbar_progress::set(window, TaskbarProgress::Off);
        // Asked again, so the first question has been dealt with and its thread is waiting.
        assert_eq!(on_current_desktop(&[window]).len(), 1);
        std::thread::sleep(WAIT);

        let after = |window: HWND| {
            // SAFETY: walks the message-only windows; a window that is gone ends the walk.
            unsafe { FindWindowExW(Some(HWND_MESSAGE), Some(window), None, None) }
        };
        let mut looked_at = HWND::default();
        while let Ok(next) = after(looked_at) {
            looked_at = next;
            let mut pid = 0;
            // SAFETY: a plain handle and a valid out pointer.
            unsafe { GetWindowThreadProcessId(next, Some(&raw mut pid)) };
            if pid != std::process::id() {
                continue;
            }
            // SAFETY: WM_NULL has no arguments; the wait is limited.
            let answered = unsafe {
                SendMessageTimeoutW(next, WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, 2000, None)
            };
            assert_ne!(answered.0, 0, "{next:?} doesn't answer");
        }
    }
}
