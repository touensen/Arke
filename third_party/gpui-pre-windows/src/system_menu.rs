//! Arke: the style flags of an ordinary window, and the system menu of one made without
//! `WS_SYSMENU`.
//!
//! A window that draws its own title bar has no `WS_SYSMENU`: with it, a tool that extends the
//! window frame into the client area makes DWM draw the standard caption buttons over the app's
//! own. Without the style Windows shows no system menu either (Alt+Space, a right click on the
//! title bar, Shift+right click on the taskbar button), and `GetSystemMenu` returns nothing for
//! the window, so the menu is built here and its choice is posted back as the `WM_SYSCOMMAND` the
//! system's own menu would have sent. The style is never added, not even while the menu is up:
//! the menu is a modal loop, and for as long as it ran DWM could draw the buttons.

use windows::{
    Win32::{
        Foundation::{HWND, POINT},
        UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, CreateWindowExW, DestroyWindow, GetMenuStringW,
            GetSystemMenu, HMENU, MF_BYCOMMAND, MF_ENABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
            SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, SetMenuDefaultItem,
            TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenu,
            WINDOW_STYLE, WS_CAPTION, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
            WS_OVERLAPPED, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
        },
    },
    core::{Owned, PCWSTR, w},
};

/// The message the taskbar sends a window to show its system menu (Shift+right click on its
/// button); undocumented, `DefWindowProc` answers it with the menu at the position in `lparam`.
pub(crate) const WM_POPUPSYSTEMMENU: u32 = 0x0313;

/// Whether a window of this kind is made with `WS_SYSMENU`: a dialog and a window with the
/// system's title bar keep it; one that draws its own title bar goes without.
pub(crate) const fn keeps_system_menu(is_dialog: bool, hide_title_bar: bool) -> bool {
    is_dialog || !hide_title_bar
}

/// The style of a window that is not a popup: its frame and the buttons it may have.
/// `hide_title_bar`: the app draws the title bar itself.
pub(crate) fn normal_window_style(
    is_dialog: bool,
    hide_title_bar: bool,
    resizable: bool,
    minimizable: bool,
) -> WINDOW_STYLE {
    let mut style = WINDOW_STYLE(0);
    if keeps_system_menu(is_dialog, hide_title_bar) {
        style |= WS_SYSMENU;
    }
    if resizable {
        style |= WS_THICKFRAME | WS_MAXIMIZEBOX;
    }
    if minimizable {
        style |= WS_MINIMIZEBOX;
    }
    if is_dialog {
        style |= WS_POPUP | WS_CAPTION;
    }
    style
}

/// What the system menu's items depend on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MenuState {
    pub(crate) maximized: bool,
    pub(crate) minimized: bool,
    pub(crate) movable: bool,
    pub(crate) resizable: bool,
    pub(crate) minimizable: bool,
}

/// The items of the system menu, in its order (a separator goes before the last).
const MENU_COMMANDS: [u32; 6] = [
    SC_RESTORE,
    SC_MOVE,
    SC_SIZE,
    SC_MINIMIZE,
    SC_MAXIMIZE,
    SC_CLOSE,
];

/// Which items of the system menu are enabled, as Windows' own menu has them: Restore only for a
/// maximized or minimized window, Move and Size only for one that is neither, Minimize unless it
/// is minimized already, Maximize unless it is maximized, and Close always.
pub(crate) fn enabled_commands(state: MenuState) -> [(u32, bool); 6] {
    // A window minimized from maximized still has the maximized style; it is minimized.
    let maximized = state.maximized && !state.minimized;
    let normal = !maximized && !state.minimized;
    [
        (SC_RESTORE, maximized || state.minimized),
        (SC_MOVE, state.movable && normal),
        (SC_SIZE, state.resizable && normal),
        (SC_MINIMIZE, state.minimizable && !state.minimized),
        (SC_MAXIMIZE, state.resizable && !maximized),
        (SC_CLOSE, true),
    ]
}

/// Shows the menu at `at` (screen pixels, its top left corner) for `hwnd` and returns the command
/// chosen, if any: one of `MENU_COMMANDS`. Returns when the menu is closed. The menu is
/// built from the texts of the system's own, with Close as the default item.
pub(crate) fn track(hwnd: HWND, at: POINT, state: MenuState) -> Option<u32> {
    let labels = labels();
    // SAFETY: a new popup menu; nothing is passed.
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    // SAFETY: the menu was just made and only this function holds it; destroyed on drop.
    let menu = unsafe { Owned::new(menu) };
    // The results of `AppendMenuW` are ignored: an item that can't be added is missing and the
    // rest still works.
    for ((command, enabled), label) in enabled_commands(state).into_iter().zip(&labels) {
        if command == SC_CLOSE {
            // SAFETY: the menu is ours.
            let _ = unsafe { AppendMenuW(*menu, MF_SEPARATOR, 0, PCWSTR::null()) };
        }
        let flags = MF_STRING | if enabled { MF_ENABLED } else { MF_GRAYED };
        // SAFETY: the menu is ours; the string ends in a NUL and outlives the call.
        let _ = unsafe { AppendMenuW(*menu, flags, command as usize, PCWSTR(label.as_ptr())) };
    }
    // Ignored: without a default item Close is just not in bold.
    // SAFETY: the menu is ours; the item is searched by its command.
    let _ = unsafe { SetMenuDefaultItem(*menu, SC_CLOSE, 0) };
    // SAFETY: the menu and the window are alive; the call returns once the menu closes.
    let chosen = unsafe {
        TrackPopupMenu(
            *menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        )
    };
    drop(menu);
    u32::try_from(chosen.0).ok().filter(|&command| command != 0)
}

/// The texts of the items, NUL-terminated, in the language of the system with their access keys
/// (`Mi&nimize`) and the shortcut of Close.
fn labels() -> [Vec<u16>; 6] {
    system_labels().unwrap_or_else(|| {
        [
            "&Restore",
            "&Move",
            "&Size",
            "Mi&nimize",
            "Ma&ximize",
            "&Close\tAlt+F4",
        ]
        .map(wide)
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Reads them from the system menu of a window made only for that: it has `WS_SYSMENU` and is
/// never shown, so DWM never sees it.
fn system_labels() -> Option<[Vec<u16>; 6]> {
    let style = WS_OVERLAPPED
        | WS_CAPTION
        | WS_SYSMENU
        | WS_THICKFRAME
        | WS_MINIMIZEBOX
        | WS_MAXIMIZEBOX;
    // SAFETY: a window of a system class, made hidden (no `WS_VISIBLE`) and destroyed below.
    let helper = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            style,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .ok()?;
    // SAFETY: the window is ours; its menu is a copy that goes with it.
    let menu = unsafe { GetSystemMenu(helper, false) };
    let texts = MENU_COMMANDS.map(|command| item_text(menu, command));
    // SAFETY: made above, on this thread. Ignored: it would be left hidden.
    let _ = unsafe { DestroyWindow(helper) };
    let [restore, move_, size, minimize, maximize, close] = texts;
    Some([restore?, move_?, size?, minimize?, maximize?, close?])
}

/// The text of the item of `menu` with this command.
fn item_text(menu: HMENU, command: u32) -> Option<Vec<u16>> {
    let mut buffer = [0u16; 128];
    // SAFETY: the buffer is valid for its length, which is what the call is told.
    let length = unsafe { GetMenuStringW(menu, command, Some(&mut buffer), MF_BYCOMMAND) };
    let length = usize::try_from(length).ok().filter(|&length| length > 0)?;
    let mut text = buffer[..length].to_vec();
    text.push(0);
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::{MenuState, enabled_commands, keeps_system_menu, normal_window_style};
    use windows::Win32::UI::WindowsAndMessaging::{
        SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, WINDOW_STYLE,
        WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
    };

    fn has(style: WINDOW_STYLE, flag: WINDOW_STYLE) -> bool {
        style.0 & flag.0 == flag.0
    }

    #[test]
    fn a_window_that_draws_its_own_title_bar_has_no_system_menu_style() {
        // With the style, tools that extend the frame into the client area make DWM draw the
        // standard caption buttons over the app's own.
        let style = normal_window_style(false, true, true, true);
        assert!(
            !has(style, WS_SYSMENU),
            "a window with its own title bar must not be made with WS_SYSMENU"
        );
    }

    #[test]
    fn a_system_title_bar_and_a_dialog_keep_the_system_menu_style() {
        assert!(has(normal_window_style(false, false, true, true), WS_SYSMENU));
        assert!(has(normal_window_style(true, true, true, true), WS_SYSMENU));
        assert!(has(normal_window_style(true, false, false, false), WS_SYSMENU));
        assert!(keeps_system_menu(true, true));
        assert!(!keeps_system_menu(false, true));
    }

    #[test]
    fn the_rest_of_the_frame_does_not_depend_on_the_system_menu_style() {
        let both = normal_window_style(false, true, true, true);
        assert!(has(both, WS_THICKFRAME) && has(both, WS_MAXIMIZEBOX) && has(both, WS_MINIMIZEBOX));
        assert!(!has(both, WS_CAPTION) && !has(both, WS_POPUP));

        let neither = normal_window_style(false, true, false, false);
        assert!(!has(neither, WS_THICKFRAME) && !has(neither, WS_MAXIMIZEBOX));
        assert!(!has(neither, WS_MINIMIZEBOX));

        let dialog = normal_window_style(true, true, false, false);
        assert!(has(dialog, WS_POPUP) && has(dialog, WS_CAPTION));
    }

    /// A window that can do everything, in the given state.
    fn window(maximized: bool, minimized: bool) -> MenuState {
        MenuState {
            maximized,
            minimized,
            movable: true,
            resizable: true,
            minimizable: true,
        }
    }

    fn enabled(state: MenuState) -> Vec<u32> {
        enabled_commands(state)
            .into_iter()
            .filter_map(|(command, on)| on.then_some(command))
            .collect()
    }

    #[test]
    fn the_system_menu_follows_the_state_of_the_window() {
        // Restored: everything but Restore.
        let restored = [SC_MOVE, SC_SIZE, SC_MINIMIZE, SC_MAXIMIZE, SC_CLOSE];
        assert_eq!(enabled(window(false, false)), restored);
        // Maximized: Restore, Minimize and Close.
        let maximized = [SC_RESTORE, SC_MINIMIZE, SC_CLOSE];
        assert_eq!(enabled(window(true, false)), maximized);
        // Minimized, also one that was maximized: Restore, Maximize and Close.
        let minimized = [SC_RESTORE, SC_MAXIMIZE, SC_CLOSE];
        assert_eq!(enabled(window(false, true)), minimized);
        assert_eq!(enabled(window(true, true)), minimized);
    }

    #[test]
    fn the_system_menu_leaves_out_what_the_window_cannot_do() {
        let mut state = window(false, false);
        state.resizable = false;
        assert_eq!(enabled(state), [SC_MOVE, SC_MINIMIZE, SC_CLOSE]);

        let mut state = window(false, false);
        state.minimizable = false;
        assert_eq!(enabled(state), [SC_MOVE, SC_SIZE, SC_MAXIMIZE, SC_CLOSE]);

        let mut state = window(false, false);
        state.movable = false;
        assert_eq!(
            enabled(state),
            [SC_SIZE, SC_MINIMIZE, SC_MAXIMIZE, SC_CLOSE]
        );
    }

    #[test]
    fn the_system_menu_lists_its_items_in_the_systems_order() {
        let order: Vec<u32> = enabled_commands(window(false, false))
            .into_iter()
            .map(|(command, _)| command)
            .collect();
        assert_eq!(
            order,
            [SC_RESTORE, SC_MOVE, SC_SIZE, SC_MINIMIZE, SC_MAXIMIZE, SC_CLOSE]
        );
    }
}
