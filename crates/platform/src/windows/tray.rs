// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Notification area icon (resident mode only).
//!
//! With its last window closed Arke keeps running in the background; without an icon there's no
//! sign of it and no way to bring it back or quit.
//! - Left click opens a new window. Right click shows a small menu (new window, quit Arke).
//! - The icon is the exe's own resource (id 1); no separate file.
//! - Re-added automatically when Explorer restarts (taskbar recreated).
//! - Windows notifications come from it ([`notify`]): unlike the toast API they need no Start menu
//!   shortcut or registry entry, so every copy of Arke has them. With the icon turned off one is
//!   there for as long as the notification.
//!
//! A hidden window on the UI thread receives notifications; actions are queued for the gpui side,
//! since the window procedure has no gpui `cx`. It is a top-level window: Explorer broadcasts that
//! the taskbar was created again, and a message-only window never gets a broadcast (#2777).
//! Touches only its own window and the notification area, no registry.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use arke_core::wide;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GetCursorPos, GetSystemMetrics, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW,
    LoadImageW, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSGFLT_ALLOW, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetTimer, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CLOSE, WM_LBUTTONUP, WM_RBUTTONUP,
    WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{Owned, PCWSTR, w};

use crate::tray::TrayCommand;

/// Message the notification area uses to report mouse actions
const WM_TRAY: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;
const MENU_TAKEOVER: usize = 3;
const MENU_UPDATE: usize = 4;

/// The menu's words, in the user's language when the menu opens.
pub struct Labels {
    /// Opens a new window.
    pub open: String,
    /// Switches "Open folders in Arke" on or off.
    pub takeover: String,
    /// Quits Arke.
    pub quit: String,
    /// Shows the update that was found; `None` when there is none.
    pub update: Option<String>,
}

static COMMANDS: OnceLock<flume::Sender<TrayCommand>> = OnceLock::new();
/// Gives the menu's words, with the version of the update found (if any); set by [`install`].
static LABELS: OnceLock<fn(Option<&str>) -> Labels> = OnceLock::new();
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The icon is only there for a notification: the setting has it off.
static FOR_NOTICE: AtomicBool = AtomicBool::new(false);
/// Windows doesn't know this copy's name ([`install`]).
static UNNAMED: AtomicBool = AtomicBool::new(false);
/// Takes such an icon away when Windows never said that its notification is gone.
const NOTICE_TIMER: usize = 1;
const NOTICE_AT_MOST_MS: u32 = 60_000;
/// Whether "Open folders in Arke" is on, for the menu's check mark.
static TAKEOVER: AtomicBool = AtomicBool::new(false);
/// Version of an update that was found and isn't installed, for the menu.
static UPDATE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
/// Message Windows broadcasts when the taskbar is recreated (id registered at runtime)
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// Who is told when the taskbar is created again ([`follow_taskbar_restarts`]).
static RESTARTS: parking_lot::Mutex<Option<flume::Sender<()>>> = parking_lot::Mutex::new(None);

/// Sends `tx` a message each time Explorer restarts (the taskbar is created again), or stops doing
/// so with `None`. For what Windows changes at that moment and must be read again then, in place
/// of a timer. Only heard while the icon's window exists.
pub fn follow_taskbar_restarts(tx: Option<flume::Sender<()>>) {
    *RESTARTS.lock() = tx;
}

/// Set up the command receiver (once); `labels` gives the menu's words each time it opens. Show
/// the icon separately with [`set_visible`]. `unnamed`: this copy has no shortcut of the
/// installer's, which tells Windows its name for notifications. Call on the UI thread.
pub fn install(
    labels: fn(Option<&str>) -> Labels,
    unnamed: bool,
) -> Option<flume::Receiver<TrayCommand>> {
    let (tx, rx) = flume::unbounded();
    COMMANDS.set(tx).ok()?;
    UNNAMED.store(unnamed, Ordering::Relaxed);
    // Ignored: only the first install gets here (COMMANDS is set once), and it sets this.
    let _ = LABELS.set(labels);
    Some(rx)
}

/// Show or hide the icon (the setting can turn it off). No-op if already in that state. Call on the
/// UI thread.
pub fn set_visible(visible: bool) -> bool {
    let there = WINDOW.load(Ordering::Relaxed) != 0;
    let shown = there && !FOR_NOTICE.load(Ordering::Relaxed);
    if visible == shown {
        return true;
    }
    if !visible {
        remove();
        return true;
    }
    if there {
        // There for a notification: it stays.
        FOR_NOTICE.store(false, Ordering::Relaxed);
        return true;
    }
    make_window().is_some_and(add_icon)
}

/// Shows a Windows notification, which brings Arke's window back when clicked
/// ([`TrayCommand::Open`]); Windows' own settings say whether it shows and makes a sound. Nothing
/// without the icon's commands ([`install`]). Call on the UI thread, which doesn't wait for the
/// taskbar.
pub fn notify(title: &str, text: &str) {
    if COMMANDS.get().is_none() {
        return;
    }
    let raw = WINDOW.load(Ordering::Relaxed);
    let (hwnd, adds) = if raw == 0 {
        let Some(hwnd) = make_window() else {
            return;
        };
        FOR_NOTICE.store(true, Ordering::Relaxed);
        // SAFETY: a window we just created on this thread; the timer goes with it.
        unsafe { SetTimer(Some(hwnd), NOTICE_TIMER, NOTICE_AT_MOST_MS, None) };
        (hwnd, true)
    } else {
        (HWND(raw as *mut _), false)
    };
    let hwnd = hwnd.0 as isize;
    let (title, text) = (title.to_owned(), text.to_owned());
    crate::spawn_thread("notification", move || {
        let hwnd = HWND(hwnd as *mut _);
        if adds && !add_icon(hwnd) {
            log::warn!("notification: no icon to show it from");
            return;
        }
        let mut data = icon_data(hwnd);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_NONE;
        fill(&mut data.szInfoTitle, &title);
        fill(&mut data.szInfo, &text);
        // SAFETY: data's fields are valid for the call; a window gone since only makes it fail.
        let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) }.as_bool();
        log::info!("notification {}", if shown { "shown" } else { "refused" });
    });
}

/// `text` into a fixed field, NUL-terminated: cut short at a whole character, with an ellipsis, if
/// it is too long.
fn fill(field: &mut [u16], text: &str) {
    let room = field.len() - 1;
    let fits = text.encode_utf16().count() <= room;
    let mut used = 0;
    for c in text.chars() {
        let end = used + c.len_utf16();
        if end > if fits { room } else { room - 1 } {
            break;
        }
        c.encode_utf16(&mut field[used..end]);
        used = end;
    }
    if !fits {
        field[used] = '…' as u16;
        used += 1;
    }
    field[used..].fill(0);
}

/// The hidden window the icon reports to. On the UI thread.
fn make_window() -> Option<HWND> {
    // SAFETY: the module handle of this exe; nothing is passed.
    let module = unsafe { GetModuleHandleW(None) }.ok()?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: module.into(),
        lpszClassName: w!("ArkeTray"),
        ..Default::default()
    };
    // Its result is ignored: registering again (the icon shown a second time) fails harmlessly,
    // and a class that really is missing makes CreateWindowExW fail below.
    // SAFETY: on the UI thread; the class struct is fully initialized and the window procedure is
    // a 'static fn.
    unsafe { RegisterClassW(&raw const class) };
    // SAFETY: the name is a NUL-terminated literal.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED.store(taskbar_created, Ordering::Relaxed);
    // Top-level, for the broadcast above (see the module docs). Never shown, and a tool window, so
    // it stays out of the taskbar and Alt+Tab.
    // SAFETY: on the UI thread, a window of the class registered above.
    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("ArkeTray"),
            w!("Arke"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )
    };
    let hwnd = created.ok()?;
    // Run as administrator, Arke gets no message from Explorer, which isn't, unless it allows it.
    // SAFETY: a window we just created; no struct is asked for.
    let allowed = unsafe { ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None) };
    if let Err(err) = allowed {
        log::debug!("notification area icon: Explorer's restarts may go unheard: {err}");
    }
    if UNNAMED.load(Ordering::Relaxed) {
        // Before the icon is added: that is when Windows looks who its notifications are from.
        crate::windows::app_id::name_notifier(hwnd.0 as isize);
    }
    WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
    Some(hwnd)
}

/// Tells the menu whether "Open folders in Arke" is on (shown as a check mark).
pub fn set_takeover(on: bool) {
    TAKEOVER.store(on, Ordering::Relaxed);
}

/// Tells the menu about an update that was found (`None` once there is none to offer).
pub fn set_update(version: Option<String>) {
    *UPDATE.lock() = version;
}

/// Remove the icon (before quitting or when the setting is turned off). No-op if never added.
pub fn remove() {
    let raw = WINDOW.swap(0, Ordering::Relaxed);
    FOR_NOTICE.store(false, Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    let data = icon_data(hwnd);
    // Ignored: the icon is going away (setting turned off, or Arke quitting); if the shell still
    // has it, it goes once the window does.
    // SAFETY: data describes the icon we added, on a window we created.
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &raw const data) };
    crate::windows::app_id::forget_window(raw);
    // Ignored: nothing to do if it fails; the window ends with the process.
    // SAFETY: a window we created, on the thread that created it.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn add_icon(hwnd: HWND) -> bool {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    // Request the notification area size directly (16px at 100%); LoadIconW returns 32px and system
    // downscaling blurs it.
    // SAFETY: no pointers; it only reads a system metric.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    // SAFETY: the module handle of this exe; nothing is passed.
    let module = unsafe { GetModuleHandleW(None) }.ok();
    // Resource id 1 is the icon arke.rc compiles into the exe; MAKEINTRESOURCE passes the id as
    // a pointer. LoadImageW without LR_SHARED makes a new icon each time (every re-add after an
    // Explorer restart too), so it is owned here; the shell keeps its own copy on NIM_ADD, so
    // it is destroyed once that call returns.
    let loaded = module.and_then(|module| {
        // SAFETY: as above; module is this exe.
        let image = unsafe {
            LoadImageW(
                Some(module.into()),
                PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
        };
        image.ok().map(|h| {
            // SAFETY: a new icon from LoadImageW (not LR_SHARED) that only this function holds;
            // destroyed on drop.
            unsafe { Owned::new(HICON(h.0)) }
        })
    });
    data.hIcon = match &loaded {
        Some(icon) => **icon,
        // LoadIconW returns a shared icon, which must not be destroyed.
        None => module
            .and_then(|module| {
                // SAFETY: as above; module is this exe.
                unsafe { LoadIconW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1))) }
                    .ok()
            })
            .unwrap_or_default(),
    };
    for (slot, unit) in data.szTip.iter_mut().zip("Arke".encode_utf16()) {
        *slot = unit;
    }
    // SAFETY: data's fields are valid for the call.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const data) }.as_bool();
    // The shell has copied the icon (or failed); ours is no longer needed.
    drop(loaded);
    added
}

fn send(command: TrayCommand) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.send(command);
    }
}

/// Context menu: the system popup menu (the convention for tray icons); returns what was chosen.
fn show_menu(hwnd: HWND) {
    let Some(labels) = LABELS.get() else {
        return;
    };
    let labels = labels(UPDATE.lock().as_deref());
    let open = wide(&labels.open);
    let takeover = wide(&labels.takeover);
    let quit = wide(&labels.quit);
    let update: Option<Vec<u16>> = labels.update.as_deref().map(wide);
    // SAFETY: a new popup menu; nothing is passed.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    // SAFETY: the menu was just created and only this function holds it; destroyed on drop.
    let menu = unsafe { Owned::new(menu) };
    // The AppendMenuW results below are ignored: an item that can't be added is missing from the
    // menu, and the rest still works.
    if let Some(update) = &update {
        // SAFETY: the menu is ours; the string outlives the call.
        let _ = unsafe { AppendMenuW(*menu, MF_STRING, MENU_UPDATE, PCWSTR(update.as_ptr())) };
        // SAFETY: the menu is ours.
        let _ = unsafe { AppendMenuW(*menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    }
    // SAFETY: the menu is ours; the string outlives the call.
    let _ = unsafe { AppendMenuW(*menu, MF_STRING, MENU_OPEN, PCWSTR(open.as_ptr())) };
    let checked = if TAKEOVER.load(Ordering::Relaxed) {
        MF_CHECKED
    } else {
        MF_UNCHECKED
    };
    // SAFETY: the menu is ours; the string outlives the call.
    let _ = unsafe {
        AppendMenuW(
            *menu,
            MF_STRING | checked,
            MENU_TAKEOVER,
            PCWSTR(takeover.as_ptr()),
        )
    };
    // SAFETY: the menu is ours.
    let _ = unsafe { AppendMenuW(*menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    // SAFETY: the menu is ours; the string outlives the call.
    let _ = unsafe { AppendMenuW(*menu, MF_STRING, MENU_QUIT, PCWSTR(quit.as_ptr())) };
    let mut at = POINT::default();
    // Ignored: without the cursor position the menu opens at the screen's corner.
    // SAFETY: at is a valid out pointer.
    let _ = unsafe { GetCursorPos(&raw mut at) };
    // SetForegroundWindow makes the menu close on outside clicks. Ignored: when refused, the menu
    // still works, it only stays open until Escape or a choice.
    // SAFETY: a window we created.
    let _ = unsafe { SetForegroundWindow(hwnd) };
    // SAFETY: the menu is ours and the window is ours; the call returns once the menu closes.
    let chosen = unsafe {
        TrackPopupMenu(
            *menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        )
    };
    drop(menu);
    let chosen = chosen.0 as usize;
    match chosen {
        MENU_OPEN => send(TrayCommand::Open),
        MENU_TAKEOVER => send(TrayCommand::ToggleTakeover),
        MENU_QUIT => send(TrayCommand::Quit),
        MENU_UPDATE => send(TrayCommand::Update),
        _ => {}
    }
}

/// The notification is gone, and so is an icon that was only there for it.
fn notice_gone() {
    if FOR_NOTICE.load(Ordering::Relaxed) {
        remove();
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_TRAY {
        // Low 16 bits are the mouse message, or what became of a notification.
        match (lparam.0 as u32) & 0xFFFF {
            WM_LBUTTONUP => send(TrayCommand::Open),
            WM_RBUTTONUP => show_menu(hwnd),
            NIN_BALLOONUSERCLICK => {
                send(TrayCommand::Open);
                notice_gone();
            }
            NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => notice_gone(),
            _ => {}
        }
        return LRESULT(0);
    }
    if message == WM_TIMER && wparam.0 == NOTICE_TIMER {
        notice_gone();
        return LRESULT(0);
    }
    if message != 0 && message == TASKBAR_CREATED.load(Ordering::Relaxed) {
        // Explorer restarted and the icon is gone: add it back. On a thread of its own, as adding
        // it waits for a taskbar that is still starting.
        let raw = hwnd.0 as isize;
        crate::spawn_thread("tray-icon", move || {
            let added = add_icon(HWND(raw as *mut _));
            log::info!(
                "notification area icon {}, the taskbar was created again",
                if added { "added" } else { "not added" }
            );
        });
        if let Some(tx) = RESTARTS.lock().as_ref() {
            // Ignored: a message is already waiting when the queue is full.
            let _ = tx.try_send(());
        }
        return LRESULT(0);
    }
    if message == WM_CLOSE {
        // Sent to every top-level window of a program asked to end (`taskkill`): only [`remove`]
        // takes this one away, or the icon would stay behind without it.
        return LRESULT(0);
    }
    // SAFETY: other messages get default handling.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_PARENT, GWL_EXSTYLE, GetAncestor, GetDesktopWindow, GetWindowLongW, IsWindowVisible,
        WS_EX_TOOLWINDOW,
    };

    use super::{fill, make_window, remove};

    /// #2777: Explorer broadcasts that the taskbar was created again, which only top-level windows
    /// get. The icon's window is one, and nobody sees it: hidden, not on the taskbar, not in
    /// Alt+Tab.
    #[test]
    fn the_icons_window_gets_broadcasts_and_is_never_seen() {
        let window = make_window().expect("the icon's window");
        // SAFETY: a window made above, on this thread.
        let parent = unsafe { GetAncestor(window, GA_PARENT) };
        // SAFETY: plain call, no arguments.
        let desktop = unsafe { GetDesktopWindow() };
        // SAFETY: as above.
        let visible = unsafe { IsWindowVisible(window) }.as_bool();
        // SAFETY: as above.
        let style = unsafe { GetWindowLongW(window, GWL_EXSTYLE) }.cast_unsigned();
        remove();
        assert_eq!(parent, desktop, "top-level, not message-only");
        assert!(!visible);
        assert_ne!(style & WS_EX_TOOLWINDOW.0, 0, "a tool window");
    }

    /// Text fits its field with a NUL after it, or is cut at a whole character.
    #[test]
    fn a_notification_text_is_cut_at_a_whole_character() {
        let field = |text: &str| {
            let mut field = [1u16; 6];
            fill(&mut field, text);
            let end = field.iter().position(|&u| u == 0).expect("NUL-terminated");
            assert!(field[end..].iter().all(|&u| u == 0));
            String::from_utf16(&field[..end]).expect("no half character")
        };
        assert_eq!(field(""), "");
        assert_eq!(field("abcde"), "abcde");
        assert_eq!(field("abcdef"), "abcd…");
        // Two units each: the second would be cut in half.
        assert_eq!(field("abc😀😀"), "abc…");
        assert_eq!(field("ab😀😀"), "ab😀…");
    }
}
