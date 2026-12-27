// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Moving in an open menu: the arrow keys and access keys, hovering and clicking the rows that
//! open submenus, and closing it.

use std::time::Duration;

use gpui::{App, Context, KeyDownEvent, Keystroke, Subscription, Window};

use super::access::{AccessHit, access_hit, shift_hit};
use super::{
    MenuConfirm, MenuDismiss, MenuDown, MenuEnd, MenuEntry, MenuHome, MenuLeft, MenuRight, MenuUp,
};
use crate::explorer::Explorer;

/// Hover delay before a submenu opens or switches, so moving diagonally into a submenu doesn't
/// close it. The sort flyout's submenus wait as long (`explorer/sortopts.rs`).
pub(in crate::explorer) const SUBMENU_DELAY: Duration = Duration::from_millis(180);

/// How far (physical pixels) the pointer may drift from where a menu opened and still count as
/// resting there.
const SPAWN_SLACK: i32 = 2;

/// Whether a key pressed while a menu has the keyboard is one the menu has a use for; `typing`:
/// its tag box has it. Everything else is nobody's until the menu closes.
fn menu_uses(key: &Keystroke, typing: bool) -> bool {
    let mods = key.modifiers;
    // The system's own: closing the window, and its window menu.
    if key.is_modifier_key() || (mods.alt && matches!(key.key.as_str(), "f4" | "space")) {
        return true;
    }
    let function_key = (key.key.strip_prefix('f')).is_some_and(|n| n.parse::<u8>().is_ok());
    if typing {
        // What a text box takes: typing (AltGr's too, which is Ctrl+Alt) and its editing keys.
        let edits = matches!(
            key.key.as_str(),
            "a" | "c"
                | "v"
                | "x"
                | "y"
                | "z"
                | "left"
                | "right"
                | "home"
                | "end"
                | "backspace"
                | "delete"
                | "insert"
                | "space"
        );
        let alt_gr = mods.control && mods.alt && key.key_char.is_some();
        return !mods.platform
            && !function_key
            && !matches!(key.key.as_str(), "back" | "forward")
            && (alt_gr || (!mods.alt && (!mods.control || edits)));
    }
    if mods.control || mods.alt || mods.platform || mods.function {
        return false;
    }
    // An access key, with or without Shift (`menu_key`), or one of the menu's own (`bind_keys`).
    key.key.chars().count() == 1
        || (!mods.shift
            && matches!(
                key.key.as_str(),
                "up" | "down" | "home" | "end" | "left" | "right" | "enter" | "escape"
            ))
}

impl Explorer {
    /// Holds the keyboard for the menu being shown, as long as what this returns is kept: like a
    /// Windows menu, while it has the keyboard no shortcut reaches the list, the pane or the
    /// window (F2 renamed under an open menu, #2428). Taken before a key is dispatched, so it
    /// covers every binding, the user's own too.
    pub(super) fn hold_menu_keys(cx: &mut Context<Self>) -> Subscription {
        let this = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            let held = this.upgrade().is_some_and(|this| {
                this.read(cx)
                    .menu_keeps_from_others(&event.keystroke, window, cx)
            });
            if held {
                cx.stop_propagation();
            }
        })
    }

    fn menu_keeps_from_others(&self, key: &Keystroke, window: &Window, cx: &App) -> bool {
        let Some(menu) = self.context_menu.open.as_ref() else {
            return false;
        };
        let typing = self.menu_tags_typing(window, cx);
        (typing || menu.focus.is_focused(window)) && !menu_uses(key, typing)
    }

    /// Up and Down: the next row that can be picked, round the ends.
    ///
    /// The icon row (#795) is entered past the end of the rows it is drawn at (#671): at the
    /// bottom, Down from the last row enters it, and Up from the first row comes round to the
    /// last row, "More options"; at the top, it is mirrored: Up from the first row enters it, and
    /// Down from the last row comes round to the first. Either way Down from the icon row goes
    /// to the first row and Up from it to the last, so from it the keys reach the rows they
    /// reached before it could be reached.
    fn move_highlight(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let on_top = menu.icon_row_on_top(menu.open.len());
        let entries = menu.level(menu.open.len());
        let rows: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.selectable())
            .map(|(ix, _)| ix)
            .collect();
        // The icon row and its first button that can be pressed.
        let icons = entries.iter().enumerate().find_map(|(ix, e)| match e {
            MenuEntry::Actions(items) => items.iter().position(|i| i.enabled).map(|ax| (ix, ax)),
            _ => None,
        });
        let on_icons = icons.is_some_and(|(ix, _)| menu.highlighted == Some(ix));
        let pos = menu
            .highlighted
            .and_then(|h| rows.iter().position(|&ix| ix == h));
        let next = match (on_icons, pos, forward) {
            // From the icon row: Down to the first row, Up to the last.
            (true, _, true) => rows.first().map(|&ix| (ix, None)),
            (true, _, false) => rows.last().map(|&ix| (ix, None)),
            // Down from the last row with the icon row below: into it, if there is one.
            (false, Some(p), true) if !on_top && p + 1 == rows.len() => icons
                .map(|(ix, ax)| (ix, Some(ax)))
                .or_else(|| rows.first().map(|&ix| (ix, None))),
            // Up from the first row with the icon row above: into it, if there is one.
            (false, Some(0), false) if on_top => icons
                .map(|(ix, ax)| (ix, Some(ax)))
                .or_else(|| rows.last().map(|&ix| (ix, None))),
            (false, Some(p), true) => Some((rows[(p + 1) % rows.len()], None)),
            (false, Some(p), false) => Some((rows[(p + rows.len() - 1) % rows.len()], None)),
            (false, None, true) => rows.first().map(|&ix| (ix, None)),
            (false, None, false) => rows.last().map(|&ix| (ix, None)),
        }
        .or_else(|| icons.map(|(ix, ax)| (ix, Some(ax))));
        let Some((ix, action)) = next else {
            return;
        };
        menu.highlight_by_key(ix);
        menu.action = action.unwrap_or(0);
        cx.notify();
    }

    /// Left and Right on the icon row: the button beside, not past its ends. `false` when the
    /// highlight isn't on the icon row.
    fn step_action(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return false;
        };
        let Some(MenuEntry::Actions(items)) = menu
            .highlighted
            .and_then(|h| menu.level(menu.open.len()).get(h))
        else {
            return false;
        };
        let enabled = |ax: &usize| items.get(*ax).is_some_and(|i| i.enabled);
        let next = if forward {
            (menu.action + 1..items.len()).find(enabled)
        } else {
            (0..menu.action).rev().find(enabled)
        };
        if let Some(ax) = next {
            menu.action = ax;
            menu.cues.pressed();
            cx.notify();
        }
        true
    }

    /// Home and End: the first or last row that can be picked, as in a Windows menu.
    fn highlight_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let entries = menu.level(menu.open.len());
        let found = if last {
            entries.iter().rposition(MenuEntry::selectable)
        } else {
            entries.iter().position(MenuEntry::selectable)
        };
        let Some(ix) = found else {
            return;
        };
        menu.highlight_by_key(ix);
        cx.notify();
    }

    pub(super) fn menu_up(&mut self, _: &MenuUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_highlight(false, cx);
    }

    pub(super) fn menu_down(&mut self, _: &MenuDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_highlight(true, cx);
    }

    pub(super) fn menu_home(&mut self, _: &MenuHome, _: &mut Window, cx: &mut Context<Self>) {
        self.highlight_edge(false, cx);
    }

    pub(super) fn menu_end(&mut self, _: &MenuEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.highlight_edge(true, cx);
    }

    /// A letter or digit: picks the row with that access key (`access_hit`), as Windows does.
    /// Shift counts as the letter; Ctrl and Alt make it a shortcut of something else.
    pub(super) fn menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let mods = keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        if self.menu_tags_typing(window, cx) {
            return;
        }
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        // Any key shows the underlines.
        menu.cues.pressed();
        cx.notify();
        let mut chars = keystroke.key_char.as_deref().unwrap_or_default().chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return;
        };
        if !typed.is_alphanumeric() {
            return;
        }
        cx.stop_propagation();
        let hit = shift_hit(
            access_hit(menu.level(menu.open.len()), menu.highlighted, typed),
            mods.shift,
        );
        match hit {
            AccessHit::Nothing => {}
            AccessHit::Run(command) => self.run_menu_command(command, window, cx),
            AccessHit::Open(ix) => {
                menu.highlighted = Some(ix);
                menu.scroll_row_into_view(menu.open.len(), ix);
                self.enter_submenu(cx);
            }
            AccessHit::Move(ix) => menu.highlight_by_key(ix),
        }
    }

    /// Right: opens the highlighted submenu and selects its first item; on the icon row, the
    /// next button.
    pub(super) fn menu_right(&mut self, _: &MenuRight, _: &mut Window, cx: &mut Context<Self>) {
        if !self.step_action(true, cx) {
            self.enter_submenu(cx);
        }
    }

    /// Left: closes the innermost submenu and returns to the row that opened it; on the icon row,
    /// the button before.
    pub(super) fn menu_left(&mut self, _: &MenuLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.step_action(false, cx) || self.leave_side_menu(window, cx) {
            return;
        }
        if let Some(menu) = self.context_menu.open.as_mut()
            && let Some(ix) = menu.open.pop()
        {
            menu.highlighted = Some(ix);
            menu.hover_task = None;
            cx.notify();
        }
    }

    /// A screen reader opened or closed the submenu of row `ix` in menu `level` (#322): opens it
    /// as Right does from that row, or closes it and goes back to the row.
    pub(super) fn a11y_toggle_submenu(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let was_open = menu.open.get(level) == Some(&ix);
        menu.open.truncate(level);
        menu.highlighted = Some(ix);
        menu.hover_task = None;
        if was_open {
            cx.notify();
        } else {
            self.enter_submenu(cx);
        }
    }

    fn enter_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return false;
        };
        let Some(ix) = menu.highlighted else {
            return false;
        };
        let first = match menu.level(menu.open.len()).get(ix) {
            Some(MenuEntry::Submenu {
                enabled: true,
                children,
                ..
            }) => children.iter().position(MenuEntry::selectable),
            _ => return false,
        };
        let level = menu.open.len();
        menu.open.push(ix);
        menu.highlighted = first;
        menu.hover_task = None;
        menu.keyboard = true;
        menu.cues.pressed();
        self.ensure_shell_menu();
        self.fill_lazy_submenu(level, ix);
        cx.notify();
        true
    }

    /// Enter: opens the highlighted submenu or runs the highlighted row. On one that can't be
    /// picked (greyed while the highlight was on it) nothing happens and the menu stays, as a
    /// click on it does; with no row highlighted the menu closes.
    pub(super) fn menu_confirm(
        &mut self,
        _: &MenuConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.enter_submenu(cx) {
            return;
        }
        let command = self.context_menu.open.as_ref().and_then(|m| {
            match m.level(m.open.len()).get(m.highlighted?)? {
                MenuEntry::Item(i) if i.enabled => Some(i.command),
                MenuEntry::Actions(_) => m.highlighted_action(),
                _ => None,
            }
        });
        let on_row = (self.context_menu.open.as_ref()).is_some_and(|m| m.highlighted.is_some());
        match command {
            Some(command) => self.run_menu_command(command, window, cx),
            None if on_row => {}
            None => self.close_menu(window, cx),
        }
    }

    /// Esc: closes the open submenu first, otherwise the whole menu.
    pub(super) fn menu_dismiss(
        &mut self,
        _: &MenuDismiss,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .context_menu
            .open
            .as_ref()
            .is_some_and(|m| !m.open.is_empty())
        {
            self.menu_left(&MenuLeft, window, cx);
            return;
        }
        log::info!("menu closes: Esc");
        self.close_menu(window, cx);
    }

    /// Dismiss the menu (Escape, clicking outside): it fades out. Running a command closes it
    /// instantly instead (`run_menu_command`).
    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_shell_menu();
        // A drop whose menu closed without an answer is cancelled.
        self.pending_drop = None;
        if let Some(mut menu) = self.context_menu.open.take() {
            menu.hover_task = None;
            menu.watch.clear();
            self.give_back_keys(&menu, window, cx);
            crate::motion::Leaving::start(self, menu, |this| &mut this.context_menu.closing, cx);
            cx.notify();
        }
    }

    /// Menu closed without a choice: release the background Windows menus too (fire and forget).
    pub(super) fn release_shell_menu(&mut self) {
        for session in self.take_shell_menus_but(None) {
            self.services.shell.release_shell_menu(session);
        }
    }

    /// Takes the menu's Windows menus (whole and single extensions) out of it, to be released,
    /// except session `keep`, which is about to run a command.
    pub(super) fn take_shell_menus_but(&mut self, keep: Option<u64>) -> Vec<u64> {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return Vec::new();
        };
        let mut sessions: Vec<u64> = menu.parts.drain(..).map(|(s, _)| s).collect();
        if menu.shell_session.is_some_and(|s| Some(s) != keep) {
            sessions.extend(menu.shell_session.take());
        }
        sessions.retain(|s| Some(*s) != keep);
        sessions
    }

    /// The pointer is at `screen` (physical pixels) over a row. `true` once it has moved from the
    /// spot the menu opened at, which hovering a row needs (`ContextMenu::pointer_moved`).
    pub(super) fn pointer_has_moved(&mut self, screen: (i32, i32)) -> bool {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return false;
        };
        if !menu.pointer_moved {
            menu.pointer_moved = (screen.0 - menu.at.0).abs() > SPAWN_SLACK
                || (screen.1 - menu.at.1).abs() > SPAWN_SLACK;
        }
        menu.pointer_moved
    }

    /// Hovering row `ix` at `level`: after a short delay, open its submenu (or close another one).
    pub(super) fn hover_row(
        &mut self,
        level: usize,
        ix: usize,
        submenu: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        if let Some(side) = &menu.side {
            side.entered.set(true);
        }
        let want: Vec<usize> = menu
            .open
            .iter()
            .take(level)
            .copied()
            .chain(submenu.then_some(ix))
            .collect();
        if menu.open == want {
            menu.hover_task = None;
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUBMENU_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(menu) = this.context_menu.open.as_mut() {
                    menu.open = want;
                    menu.highlighted = None;
                    menu.keyboard = false;
                    this.ensure_shell_menu();
                    // A submenu filled only when opened is asked for now, as it opens, not for
                    // every row the pointer passes over on its way: each fill holds up the
                    // Windows menu for a while.
                    if submenu {
                        this.fill_lazy_submenu(level, ix);
                    }
                    cx.notify();
                }
            });
        });
        menu.hover_task = Some(task);
    }

    /// Clicking a submenu row opens it immediately.
    pub(super) fn click_submenu(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.open.truncate(level);
            menu.open.push(ix);
            menu.highlighted = None;
            menu.hover_task = None;
            menu.keyboard = false;
            self.ensure_shell_menu();
            self.fill_lazy_submenu(level, ix);
            cx.notify();
        }
    }
}
