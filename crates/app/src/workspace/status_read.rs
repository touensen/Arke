// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Read status line" (#2206): the active pane's status row, read out by the screen reader on
//! request. NVDA+End finds the status bar by the pixel at the window's bottom-left corner
//! (`render_status_line`), and with the taskbar set to hide itself a maximized window's last
//! pixels belong to the taskbar, so no element there can be reached. A command has no such
//! limit: it is in the palette and can be given a key in Settings.
//!
//! The line is spoken through an invisible live status inside the window
//! ([`A11yExt::a11y_announce_each`]), a new turn every time so the same text is read again. With
//! no screen reader attached nothing happens.

use gpui::{AnyElement, Context, Window, div, prelude::*};
use rust_i18n::t;

use super::{ReadStatusLine, Workspace};
use crate::a11y::A11yExt as _;

/// What the last "Read status line" said, and how many times it was run.
#[derive(Default)]
pub(super) struct StatusSaid {
    turn: usize,
    text: Option<String>,
}

impl StatusSaid {
    pub(super) fn say(&mut self, text: String) {
        self.turn += 1;
        self.text = Some(text);
    }

    /// The element the line is read from: none until the command was run.
    pub(super) fn element(&self) -> Option<AnyElement> {
        let text = self.text.clone()?;
        Some(
            div()
                .id("window-said")
                // For the line to be in the tree (`a11y_announce_each`).
                .role(gpui::Role::Group)
                .absolute()
                .size_0()
                .a11y_announce_each(self.turn, move || Some(text))
                .into_any_element(),
        )
    }
}

impl Workspace {
    /// "Open folders in Arke" from the palette or a key (#2491): the icon's menu shows a check, so
    /// here a notice says which it is now. A portable copy never opens folders, and says why.
    pub(super) fn toggle_takeover(
        &mut self,
        _: &super::ToggleTakeover,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = if crate::paths::is_portable() {
            t!("settings.portable").into_owned()
        } else {
            let state = if crate::tray::toggle_takeover(cx) {
                t!("onboarding.on")
            } else {
                t!("onboarding.off")
            };
            t!("takeover.now", state = state).into_owned()
        };
        self.say(text, cx);
    }

    /// The active pane's status line, as it is in the window's status bar. A page (Home, Settings,
    /// the Recycle Bin) has no list to count, and the pane under it is not what is shown, so it
    /// says there is nothing to read; so does a folder that has no status.
    pub(super) fn read_status_line(
        &mut self,
        _: &ReadStatusLine,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::a11y::active() {
            return;
        }
        let line = if self.page_focus(cx).is_some() {
            None
        } else {
            self.active_view().read(cx).status_line(cx)
        };
        self.status_said
            .say(line.unwrap_or_else(|| t!("status.nothing_to_read").into_owned()));
        cx.notify();
    }
}
