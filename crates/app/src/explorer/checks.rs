// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Selection checkboxes (Files and folders > Show checkboxes, off by default).
//!
//! Same as Explorer's item checkboxes: a box appears left of the icon on hover or while something
//! is selected. Clicking it toggles that item (like Ctrl+click) and never opens or starts a drag.
//! Details view has a select-all box in the header (all, some, none); grid view puts it top-left.
//! A folder, search results and the Recycle Bin have them alike ([`CheckList`]).

use gpui::{
    AnyElement, Context, Div, MouseButton, MouseDownEvent, Pixels, SharedString, Stateful, Window,
    div, prelude::*, px, svg,
};

use super::{Explorer, TypedList, layout};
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

/// The name of the group a row or tile makes, so its box and wash show while the pointer is on it.
pub(crate) fn item_group(ix: usize) -> SharedString {
    SharedString::from(format!("item-{ix}"))
}

/// A list whose items can be picked with check boxes.
pub(crate) trait CheckList: TypedList {
    /// Whether anything is selected: the boxes of the other items show then.
    fn any_checked(&self) -> bool;

    /// How many items are selected, and how many there are.
    fn checked(&self) -> (usize, usize);

    /// Selects every item, or none.
    fn check_all(&mut self, all: bool, cx: &mut Context<Self>);

    /// The box of the item drawn as `ix`, which `check` selects or takes out of the selection.
    /// Always visible while something is selected, otherwise only on hover. [`in_row`] or
    /// [`on_tile`] puts it in its place, with more room around it to press than the box takes.
    fn item_checkbox(
        &self,
        ix: usize,
        selected: bool,
        check: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let picking = self.any_checked();
        let state = if selected { Check::On } else { Check::Off };
        div()
            .id(("item-check", ix))
            .a11y(gpui::Role::CheckBox, t!("a11y.select_item"))
            .aria_toggled(crate::a11y::toggled(selected))
            .flex_none()
            .cursor_pointer()
            .child(
                check_box(state, picking)
                    .debug_selector(move || format!("item-check-{ix}"))
                    .group_hover(item_group(ix), gpui::Styled::visible),
            )
            // Handle it here so the row never sees it: no select-only, no drag, no open on double
            // click.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window: &mut Window, cx| {
                    cx.stop_propagation();
                    window.focus(this.keyboard(), cx);
                    check(this, cx);
                }),
            )
    }

    /// Header select-all: clears when everything is selected, otherwise selects all.
    fn header_checkbox(&self, cx: &mut Context<Self>) -> AnyElement {
        let (chosen, total) = self.checked();
        let state = match chosen {
            0 => Check::Off,
            n if n >= total && total > 0 => Check::On,
            _ => Check::Some,
        };
        div()
            .id("header-check")
            .debug_selector(|| "header-check".to_owned())
            .a11y(gpui::Role::CheckBox, t!("checks.select_all"))
            .aria_toggled(match state {
                Check::Off => gpui::Toggled::False,
                Check::On => gpui::Toggled::True,
                Check::Some => gpui::Toggled::Mixed,
            })
            .flex_none()
            .cursor_pointer()
            .child(check_box(state, true))
            .tooltip(crate::workspace::tooltip(t!("checks.select_all")))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window: &mut Window, cx| {
                    cx.stop_propagation();
                    window.focus(this.keyboard(), cx);
                    this.check_all(state != Check::On, cx);
                }),
            )
            .into_any_element()
    }
}

/// An item's box, the first thing in its row, which takes presses over the row's whole height, from
/// the row's start to half way to what comes after it (#2739). The box stays where it is.
pub(crate) fn in_row(check: Stateful<Div>) -> Stateful<Div> {
    press_room(check, layout::row_pad_l(), layout::col_gap() / 2.)
}

/// `el`, in the middle of a full-height row, taking presses over the row's height and `left` and
/// `right` of it. What it holds, and what is beside it, stays where it is.
pub(super) fn press_room(el: Stateful<Div>, left: Pixels, right: Pixels) -> Stateful<Div> {
    el.h_full()
        .flex()
        .items_center()
        .pl(left)
        .ml(-left)
        .pr(right)
        .mr(-right)
}

/// An item's box in its tile's top-left corner, which takes presses up to that corner.
pub(crate) fn on_tile(check: Stateful<Div>) -> Stateful<Div> {
    check.absolute().top_0().left_0().p(theme::s_6())
}

impl CheckList for Explorer {
    fn any_checked(&self) -> bool {
        if self.search.mode {
            self.search_picked_some()
        } else {
            !self.selection.is_empty()
        }
    }

    fn checked(&self) -> (usize, usize) {
        if self.search.mode {
            let hits = self.search.results.as_ref().map_or(0, |r| r.hits.len());
            (self.search_selected_count(), hits)
        } else {
            (self.selection.len(), self.view().map_or(0, |v| v.len()))
        }
    }

    fn check_all(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.search.mode {
            self.search_check_all(all);
            cx.notify();
        } else if let Some(view) = self.view() {
            if all {
                self.selection.select_all(&view);
                self.drop_hidden_selection();
            } else {
                self.selection.clear();
                self.cursor = None;
            }
            cx.notify();
        }
    }
}

impl Explorer {
    /// The box of the item at `ix`, when check boxes are on.
    pub(super) fn check_of(
        &self,
        ix: usize,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.display.show_checkboxes.then(|| {
            let check = move |this: &mut Self, cx: &mut Context<Self>| this.toggle_checked(ix, cx);
            self.item_checkbox(ix, selected, check, cx)
        })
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
}
