// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Selection checkboxes (Files and folders > Show checkboxes, off by default).
//!
//! Same as Explorer's item checkboxes: a box appears left of the icon on hover or while something
//! is selected. Clicking it toggles that item (like Ctrl+click) and never opens or starts a drag.
//! Details view has a select-all box in the header (all, some, none); grid view puts it top-left.

use gpui::{
    AnyElement, Context, MouseButton, MouseDownEvent, SharedString, Window, div, prelude::*, px,
    svg,
};

use super::Explorer;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;

/// Checkbox state.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    Off,
    /// Header select-all: partially selected
    Some,
    On,
}

/// Draw one checkbox. With `visible` false it keeps its space but stays hidden until hover. Also
/// the boxes of lists elsewhere that pick several items (Settings' busiest folders).
pub(crate) fn check_box(state: Check, visible: bool) -> gpui::Div {
    let on = state != Check::Off;
    div()
        .size(theme::icon())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_4())
        .border_1()
        .when(on, |d| d.bg(theme::signal()).border_color(theme::signal()))
        // The check box's edge; the paper's fill keeps it readable over a selected row.
        .when(!on, |d| {
            d.bg(theme::surface()).border_color(theme::line_strong())
        })
        .when(!visible && !on, gpui::Styled::invisible)
        .children(match state {
            Check::On => Some(
                svg()
                    .path(Icon::Check.path())
                    .size(theme::icon_sm())
                    .text_color(theme::on_signal())
                    .into_any_element(),
            ),
            Check::Some => Some(
                div()
                    .w(crate::theme::scaled_px(8.))
                    .h(px(2.))
                    .rounded(px(1.))
                    .bg(theme::on_signal())
                    .into_any_element(),
            ),
            Check::Off => None,
        })
}

impl Explorer {
    /// Group name for the row (or cell) so the box shows on hover.
    pub(super) fn check_group(ix: usize) -> SharedString {
        SharedString::from(format!("item-{ix}"))
    }

    /// Per-item checkbox. Always visible while something is selected, otherwise only on hover.
    pub(super) fn item_checkbox(
        &self,
        ix: usize,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let picking = if self.search.mode {
            self.search_picked_some()
        } else {
            !self.selection.is_empty()
        };
        let state = if selected { Check::On } else { Check::Off };
        div()
            .id(("item-check", ix))
            .a11y(gpui::Role::CheckBox, rust_i18n::t!("a11y.select_item"))
            .aria_toggled(crate::a11y::toggled(selected))
            .flex_none()
            .p(px(2.))
            .m(px(-2.))
            .cursor_pointer()
            .child(
                check_box(state, picking)
                    .debug_selector(move || format!("item-check-{ix}"))
                    .group_hover(Self::check_group(ix), gpui::Styled::visible),
            )
            // Handle it here so the row never sees it: no select-only, no drag, no open on double
            // click.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.list_focus, cx);
                    this.toggle_checked(ix, cx);
                }),
            )
            .into_any_element()
    }

    fn toggle_checked(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.search.mode {
            self.search_check(ix);
            cx.notify();
        } else if let Some(view) = self.view() {
            self.selection.toggle(&view, ix);
            self.cursor = Some(ix);
            self.press.on_release = None;
            cx.notify();
        }
    }

    /// Header select-all: clears when everything is selected, otherwise selects all.
    pub(super) fn header_checkbox(&self, cx: &mut Context<Self>) -> AnyElement {
        let (total, chosen) = if self.search.mode {
            let hits = self.search.results.as_ref().map_or(0, |r| r.hits.len());
            (hits, self.search_selected_count())
        } else {
            (self.view().map_or(0, |v| v.len()), self.selection.len())
        };
        let state = match chosen {
            0 => Check::Off,
            n if n >= total && total > 0 => Check::On,
            _ => Check::Some,
        };
        div()
            .id("header-check")
            .debug_selector(|| "header-check".to_owned())
            .a11y(gpui::Role::CheckBox, rust_i18n::t!("checks.select_all"))
            .aria_toggled(match state {
                Check::Off => gpui::Toggled::False,
                Check::On => gpui::Toggled::True,
                Check::Some => gpui::Toggled::Mixed,
            })
            .flex_none()
            .cursor_pointer()
            .child(check_box(state, true))
            .tooltip(crate::workspace::tooltip(rust_i18n::t!(
                "checks.select_all"
            )))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window: &mut Window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.list_focus, cx);
                    if this.search.mode {
                        this.search_check_all(state != Check::On);
                        cx.notify();
                    } else if let Some(view) = this.view() {
                        if state == Check::On {
                            this.selection.clear();
                            this.cursor = None;
                        } else {
                            this.selection.select_all(&view);
                            this.drop_hidden_selection();
                        }
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}
