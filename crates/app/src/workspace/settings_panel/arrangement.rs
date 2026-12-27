// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Appearance › Layout: the way back to the layout editor and to the built-in
//! arrangement from a place that can't be hidden. "Edit layout" leaves the page and opens the
//! editor, "Reset layout" puts the whole arrangement back at once with an "Undo" line under the
//! row, and every item hidden from the navigation group, the pane bar and the sidebar is listed
//! with a "Show" button (nothing is listed while nothing is hidden).

use gpui::{AnyElement, ClickEvent, Context, SharedString, Window, div, prelude::*};
use rust_i18n::t;

use super::rows::{set, sub_row, sub_row_with, two_controls, under_title};
use super::{Page, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::components::Button;
use crate::layout::{self, Area, Item};
use crate::theme;

/// The areas whose hidden items are listed, in the order the menus list them.
const AREAS: [Area; 3] = [Area::Nav, Area::PaneBar, Area::Sidebar];

/// The row: its title with the two buttons, then the "Undo" line while a reset can be undone, then
/// the hidden items.
pub(super) fn layout_row(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let panel = p.panel;
    let edit = Button::new("settings-layout-edit", t!("layout.edit").into_owned())
        .in_row()
        .key_stop()
        .track_focus(&panel.layout_edit_focus)
        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::EditLayout)));
    let reset = Button::new(
        "settings-layout-reset",
        t!("settings.layout_reset").into_owned(),
    )
    .in_row()
    .key_stop()
    .disabled(layout::is_all_builtin(p.s))
    .track_focus(&panel.layout_reset_focus)
    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.reset_layout(window, cx)));
    let buttons = two_controls(edit, theme::s_8(), reset);

    let undo = panel.layout_undo.is_some().then(|| undo_line(panel, cx));
    let hidden: Vec<Item> = AREAS
        .iter()
        .flat_map(|area| layout::hidden_items(*area, p.s))
        .collect();
    let heading = (!hidden.is_empty()).then(|| {
        div()
            .pl(under_title())
            .pr(theme::s_16())
            .pb(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(SharedString::from(t!("layout.tray").into_owned()))
    });
    let shown = hidden.into_iter().enumerate().map(|(ix, item)| {
        let show = Button::new(
            ("settings-layout-show", ix),
            t!("settings.layout_show").into_owned(),
        )
        .selector(format!("settings-layout-show-{item:?}"))
        .in_row()
        .key_stop()
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.show_hidden_item(item, window, cx);
        }))
        .into_any_element();
        sub_row(item.name(), show)
    });
    div()
        .flex()
        .flex_col()
        .child(sub_row_with(t!("settings.layout"), None, buttons))
        .children(undo)
        .children(heading)
        .children(shown)
        .into_any_element()
}

/// "Layout reset" with its "Undo".
fn undo_line(panel: &SettingsPanel, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let text = SharedString::from(t!("settings.layout_reset_done").into_owned());
    div()
        .id("settings-layout-undo-note")
        // Read out as it appears.
        .a11y_live(gpui::Role::Status, text.clone())
        .pl(under_title())
        .pr(theme::s_16())
        .pb(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(text),
        )
        .child(
            Button::new("settings-layout-undo", t!("settings.reset_undo").into_owned())
                .key_stop()
                .track_focus(&panel.layout_undo_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.undo_layout(window, cx);
                })),
        )
        .into_any_element()
}

impl SettingsPanel {
    /// "Reset layout": every area, the navigation group's place and the tab strip's go back to
    /// the built-in arrangement at once, and "Undo" takes the keyboard.
    fn reset_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut before = None;
        set(cx, |s| before = Some(layout::reset_all(s)));
        self.layout_undo = before;
        window.focus(&self.layout_undo_focus, cx);
        cx.notify();
    }

    /// "Undo" after "Reset layout": the arrangement goes back to what it was, and the keyboard to
    /// the button that reset it.
    fn undo_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(before) = self.layout_undo.take() else {
            return;
        };
        set(cx, |s| before.restore(s));
        window.focus(&self.layout_reset_focus, cx);
        cx.notify();
    }

    /// "Show" on a hidden item: it is drawn again; its row is gone from the list, so the keyboard
    /// goes to "Edit layout".
    fn show_hidden_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        set(cx, |s| layout::set_hidden(s, item, false));
        window.focus(&self.layout_edit_focus, cx);
        cx.notify();
    }
}
