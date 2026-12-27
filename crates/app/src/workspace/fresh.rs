// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Forgetting what the panes remember of how they were drawn (tests only, `fresh_redraw.rs`).

use gpui::Context;

use super::Workspace;

impl Workspace {
    /// Every pane of every tab forgets its remembered layouts, the tabs not on show too.
    pub(crate) fn forget_drawn(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            for pane in &tab.panes {
                pane.view
                    .update(cx, super::super::explorer::Explorer::forget_drawn);
            }
        }
        cx.notify();
    }
}
