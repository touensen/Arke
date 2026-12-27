// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The shelf as a tab: one whose pane lists what is on the shelf in place of a folder
//! ([`Explorer::show_shelf_items`](crate::explorer::Explorer::show_shelf_items)). A window has one
//! at a time. It comes back with the session, and folders opened from it open beside it.

use gpui::{App, Context, Window};

use super::{Workspace, home};

impl Workspace {
    /// The tab, and the pane of it, that lists the shelf.
    pub(super) fn shelf_tab(&self, cx: &App) -> Option<(usize, usize)> {
        self.tabs.iter().enumerate().find_map(|(ix, tab)| {
            let pane = tab
                .panes
                .iter()
                .position(|pane| pane.view.read(cx).shows_shelf())?;
            Some((ix, pane))
        })
    }

    /// Goes to the tab that lists the shelf. `false` when there is none.
    pub(super) fn go_to_shelf_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((tab, pane)) = self.shelf_tab(cx) else {
            return false;
        };
        self.activate_pane(tab, pane, window, cx);
        true
    }

    /// "Open as a tab": lists the shelf in a new tab, or goes to the one that does already.
    pub(super) fn open_shelf_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.go_to_shelf_tab(window, cx) {
            return;
        }
        let at = self.insert_tab(home(), self.end_of_tabs(), true, window, cx);
        if let Some(tab) = self.tabs.get(at) {
            let view = tab.view().clone();
            view.update(cx, crate::explorer::Explorer::show_shelf_items);
        }
    }
}
