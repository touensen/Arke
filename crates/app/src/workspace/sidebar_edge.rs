// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The sidebar's dividers: its right edge, dragged to resize it, to collapse it to its column of
//! icons and open it again (#772), or double-clicked back to the default width, and the places'
//! height the line above the tabs was dragged to.

use gpui::{Context, MouseDownEvent, MouseMoveEvent, Pixels, Window, div, prelude::*, px};

use super::Workspace;
use crate::settings::SettingsStore;
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

impl Workspace {
    /// Saves the sidebar width the drag ended on (if one was under way).
    pub(crate) fn finish_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.dividers.sidebar) {
            log::debug!(target: "arke::splitter", "sidebar-edge: no drag under way");
            return;
        }
        let width = theme::sidebar_base();
        log::debug!(target: "arke::splitter", "sidebar-edge: drag ended, width {width} saved");
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_width = width, cx));
        cx.notify();
    }

    /// Saves the places' height the drag of the line above the tabs ended on (at 100% scale), as
    /// tall as they were drawn: a drag past what the tabs leave stops where they stopped. A press
    /// that didn't move saves nothing.
    pub(crate) fn finish_split_drag(&mut self, cx: &mut Context<Self>) {
        let Some((_, from, to)) = self.sidebar.update(cx, |s, _| s.places_divider.take()) else {
            return;
        };
        if from == to {
            cx.notify();
            return;
        }
        let drawn = f32::from(self.sidebar.read(cx).split_area_height(cx));
        let base = drawn * 100. / theme::scale_pct() as f32;
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_split = base, cx));
        cx.notify();
    }

    /// Double-click on the sidebar edge: back to the default width.
    pub(crate) fn reset_sidebar_width(cx: &mut Context<Self>) {
        theme::set_sidebar_base(0.);
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_width = 0., cx));
        cx.notify();
    }

    /// Drag handle on the sidebar's right edge: the full sidebar's, or the column of icons' it
    /// collapses to (#772), which is dragged open; not while the full sidebar is open over the
    /// column.
    pub(super) fn render_sidebar_edge(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        // No room for the full one: nothing to drag open.
        if theme::sidebar_squeezed() {
            return None;
        }
        let collapsed = theme::sidebar_collapsed();
        if collapsed && !self.dividers.sidebar && self.sidebar.read(cx).peek.covers() {
            return None;
        }
        let at = if collapsed {
            theme::rail_w()
        } else {
            theme::sidebar_full_width()
        };
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(at - px(4.))
            .w(px(8.));
        let line = div().h_full().w(px(2.)).mx_auto();
        Some(
            Splitter::new("sidebar-edge", gpui::CursorStyle::ResizeColumn)
                .dragging(self.dividers.sidebar)
                .on_start(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.dividers.sidebar = true;
                    this.dividers.sidebar_from = theme::sidebar_base();
                    log::debug!(target: "arke::splitter", "sidebar-edge: dragging");
                    cx.notify();
                }))
                .on_double_click(cx.listener(|_, _: &MouseDownEvent, _, cx| {
                    Self::reset_sidebar_width(cx);
                }))
                .on_drag(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                    this.drag_sidebar_edge(e.position.x, window, cx);
                }))
                .on_end(cx.listener(|this, _: &DragEnd, _, cx| this.finish_sidebar_drag(cx)))
                .render(hit, line)
                .into_any_element(),
        )
    }

    /// The sidebar's edge dragged to `x`: the sidebar takes that width, within its limits. Past
    /// halfway down to the column of icons it collapses to the column, keeping the width it had
    /// when the drag began; the column's edge dragged past the same point expands it again, as
    /// wide as the pointer is (#772). The settings page's categories turn to icons the same way,
    /// with the window's width.
    fn drag_sidebar_edge(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_is_rail();
        let base = f32::from(x) * 100. / theme::scale_pct() as f32;
        let collapse = base < theme::SIDEBAR_COLLAPSE_BELOW;
        if collapse != theme::sidebar_collapsed() {
            log::debug!(
                target: "arke::splitter",
                "sidebar-edge: {} at {base}",
                if collapse { "collapses" } else { "expands" }
            );
            if collapse {
                theme::set_sidebar_base(self.dividers.sidebar_from);
            }
            self.collapse_sidebar(collapse, false, window, cx);
            if !collapse {
                // The setting just changed applies the saved width again: give it the pointer's,
                // which the drag's end saves anyway.
                theme::set_sidebar_base(base);
                let width = theme::sidebar_base();
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.sidebar_width = width, cx);
                });
            }
        }
        if !collapse && theme::set_sidebar_base(base) {
            cx.notify();
        }
    }
}
