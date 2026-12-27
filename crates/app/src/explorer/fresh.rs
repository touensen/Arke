// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a pane remembers of how it was last drawn, forgotten on request (tests only, see
//! `fresh_redraw.rs`): the next draw makes it again from the list.

use gpui::Context;

use super::Explorer;

impl Explorer {
    /// Forgets the layouts and totals worked out for the list on show: the sections and the grouped
    /// grid, the cell width of the List view, the flattened tree and the selection's totals. What a
    /// frame measures of itself (`measured`, `laid`) and the photo wall's places stay: they are
    /// state, not copies of the list.
    pub(crate) fn forget_drawn(&mut self, cx: &mut Context<Self>) {
        self.sections.forget_layouts();
        self.list_flow.forget_width();
        self.tree.forget_flat();
        self.sel_totals.forget();
        cx.notify();
    }
}
