// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows side of menus in their own windows (`popup.rs`): the monitors' work areas and scales,
//! moving a popup window, and letting the mouse through one that is fading out or beside its
//! panel.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOTOWNER, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
};
use windows::core::BOOL;

use crate::popup::{Monitor, ScreenRect};

#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
const fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

/// Every monitor with its work area (the screen minus the taskbar and docked bars) and scale.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
pub(crate) fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `Vec` passed to `EnumDisplayMonitors` below, alive for the call.
        let list = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a MONITORINFO with its size set; `monitor` comes from the enumeration.
        if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
            let (mut dpi, mut dpi_y) = (96, 96);
            // Ignored: when the DPI can't be read, the monitor counts as unscaled (96).
            // SAFETY: plain out parameters.
            let _ = unsafe {
                GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut dpi_y)
            };
            list.push(Monitor {
                bounds: screen_rect(info.rcMonitor),
                work: screen_rect(info.rcWork),
                scale: dpi as f32 / 96.,
            });
        }
        BOOL(1)
    }
    let mut list: Vec<Monitor> = Vec::new();
    // Ignored: `list` holds every monitor the enumeration got to, which is all there is to use.
    // SAFETY: the callback only runs during the call and only touches `list`.
    let _ =
        unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM((&raw mut list) as isize)) };
    list
}

/// Where the client area of window `hwnd` starts on the screen (physical pixels), as the system
/// has it now; `None` for a window that is gone. One call without a message to the window: cheap
/// enough for every pointer move over a menu.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place windows where GPUI says")
)]
pub(crate) fn client_origin(hwnd: isize) -> Option<(i32, i32)> {
    let mut at = POINT::default();
    // SAFETY: `at` is a valid in/out pointer; a stale handle only makes the call fail.
    unsafe { ClientToScreen(HWND(hwnd as _), &raw mut at) }
        .as_bool()
        .then_some((at.x, at.y))
}

/// Whose window is in front, as seen from Arke's window `hwnd`.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests say whose window is in front")
)]
pub(crate) fn whose_in_front(hwnd: isize) -> crate::popup::InFront {
    use crate::popup::InFront;
    // SAFETY: plain call.
    let front = unsafe { GetForegroundWindow() };
    let this = HWND(hwnd as _);
    if front == this {
        return InFront::This;
    }
    // SAFETY: plain call; a window gone meanwhile has no owner.
    if !front.is_invalid() && unsafe { GetAncestor(front, GA_ROOTOWNER) } == this {
        return InFront::Belongs;
    }
    InFront::Other
}

/// The window in front, for the log: whether it is one of Arke's, and its class (never its title,
/// which can name files).
pub(crate) fn in_front() -> String {
    let (mut process, mut class) = (0, [0u16; 64]);
    // SAFETY: plain call.
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return "no window".to_owned();
    }
    // SAFETY: the out pointer is valid for the call; a window gone meanwhile leaves it 0.
    unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
    // SAFETY: `class` is writable for its whole length.
    let len = unsafe { GetClassNameW(window, &mut class) };
    let whose = if process == std::process::id() {
        "Arke"
    } else {
        "another program"
    };
    let class = String::from_utf16_lossy(&class[..usize::try_from(len).unwrap_or_default()]);
    format!("{whose}'s {class}")
}

/// Puts popup window `hwnd` at `frame` (physical screen pixels) and shows it, without activating
/// it. Run from a task, not while GPUI is drawing or dispatching: the window answers the move
/// right away.
pub(crate) fn move_popup(hwnd: isize, frame: ScreenRect) {
    // SAFETY: a stale handle only makes the call fail.
    let moved = unsafe {
        SetWindowPos(
            HWND(hwnd as _),
            None,
            frame.left,
            frame.top,
            frame.width(),
            frame.height(),
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        )
    };
    // Logged only: a popup closed meanwhile has a stale handle, and there is nothing to retry.
    if let Err(err) = moved {
        log::debug!("could not move a popup window: {err}");
    }
}

/// Lets the mouse through popup window `hwnd` to Arke's window below it (a menu fading out).
pub(crate) fn pass_mouse_through(hwnd: isize) {
    gpui_windows::set_popup_mouse_passthrough(hwnd, true);
}

/// Makes only `area` of popup window `hwnd` (its client area's physical pixels, here the panel)
/// take the mouse: presses and moves on the rest of it (the room around the panel for its
/// shadow) go to the window below it, as if the popup weren't there.
pub(crate) fn set_hit_area(hwnd: isize, area: ScreenRect) {
    gpui_windows::set_popup_hit_area(hwnd, Some((area.left, area.top, area.right, area.bottom)));
}
