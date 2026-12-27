// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The tab, sidebar, Home and history menus as the user meets them: opened with a right click on
//! what they belong to, then read and chosen from in the window they open in (`popup.rs`), as a
//! screen reader does.

use gpui::{AccessibleAction, AnyWindowHandle, Modifiers, MouseButton, VisualTestContext};

use super::screen::{self, Node, Screen};

/// Right-clicks what is drawn as `selector` (its `debug_selector`), which opens its menu.
pub(super) fn right_click(cx: &mut VisualTestContext, selector: &str) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let id: &'static str = selector.to_owned().leak();
    let at = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} should be drawn"))
        .center();
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

/// Opens tab `ix`'s menu with a right click on the tab.
pub(super) fn open_tab_menu(cx: &mut VisualTestContext, ix: usize) {
    right_click(cx, &format!("tab-{ix}"));
}

/// The window of the open menu, or of the submenu open beside it, with a screen reader connected
/// to it; `None` when no menu is open.
fn menu_window(cx: &mut VisualTestContext) -> Option<VisualTestContext> {
    let (mut submenus, mut menus): (Vec<_>, Vec<_>) = menu_windows(cx)
        .into_iter()
        .map(|mut menu| (!is_first_level(&mut menu), menu))
        .partition(|(submenu, _)| *submenu);
    submenus.pop().or_else(|| menus.pop()).map(|(_, menu)| menu)
}

/// Whether `menu` is the window of a menu's first level: the window's small menus', or the menu of
/// a place, which the file list's menu draws.
fn is_first_level(menu: &mut VisualTestContext) -> bool {
    menu.debug_bounds("sidebar-menu-item-0").is_some()
        || menu.debug_bounds("context-menu-0").is_some()
}

/// The menu a submenu may be open beside.
fn first_level(cx: &mut VisualTestContext) -> Option<VisualTestContext> {
    menu_windows(cx)
        .into_iter()
        .find_map(|mut menu| is_first_level(&mut menu).then_some(menu))
}

/// The labels of the rows of the menu a submenu may be open beside, in order.
pub(super) fn first_level_labels(cx: &mut VisualTestContext) -> Option<Vec<String>> {
    let mut menu = first_level(cx)?;
    let screen = Screen::read(&mut menu);
    let rows = rows(&screen).into_iter();
    Some(
        rows.filter(|n| n.role() == "MenuItem")
            .map(|n| n.label().to_owned())
            .collect(),
    )
}

/// The windows of the open menu and its submenus.
fn menu_windows(cx: &mut VisualTestContext) -> Vec<VisualTestContext> {
    // The menu's rows are named while the window it belongs to builds its tree too.
    screen::connect(cx);
    // A menu that closed takes its window with it once that draws again.
    cx.update(|_, cx| {
        for popup in crate::popup::open_popups(cx) {
            let _ = popup.update(cx, |_, window, _| window.refresh());
        }
    });
    cx.run_until_parked();
    let popups: Vec<AnyWindowHandle> = cx.update(|_, cx| {
        crate::popup::open_popups(cx)
            .into_iter()
            .map(Into::into)
            .collect()
    });
    popups
        .into_iter()
        .filter_map(|popup| {
            let mut menu = VisualTestContext::from_window(popup, &cx.cx);
            screen::connect(&mut menu);
            let is_menu = Screen::read(&mut menu).with_role("Menu").next().is_some();
            is_menu.then_some(menu)
        })
        .collect()
}

/// The rows and lines of the menu in `screen`, in order.
fn rows(screen: &Screen) -> Vec<Node<'_>> {
    screen.with_role("Menu").next().map_or_default(|panel| {
        panel
            .children()
            .into_iter()
            .filter(|n| matches!(n.role(), "MenuItem" | "Splitter"))
            .collect()
    })
}

/// The open menu as it is drawn: each row's label with the key shown on its right in brackets,
/// and `-` for a line between two groups of rows. `None` when no menu is open.
pub(super) fn drawn(cx: &mut VisualTestContext) -> Option<Vec<String>> {
    let mut menu = menu_window(cx)?;
    let screen = Screen::read(&mut menu);
    let drawn: Vec<String> = rows(&screen)
        .into_iter()
        .map(|n| {
            if n.role() == "Splitter" {
                return "-".to_owned();
            }
            match n.json()["aria"]["keyboard_shortcut"].as_str() {
                Some(key) => format!("{} [{key}]", n.label()),
                None => n.label().to_owned(),
            }
        })
        .collect();
    Some(drawn)
}

/// The labels of the open menu's rows, in order; `None` when no menu is open.
pub(super) fn labels(cx: &mut VisualTestContext) -> Option<Vec<String>> {
    let mut menu = menu_window(cx)?;
    let screen = Screen::read(&mut menu);
    let labels: Vec<String> = rows(&screen)
        .into_iter()
        .filter(|n| n.role() == "MenuItem")
        .map(|n| n.label().to_owned())
        .collect();
    Some(labels)
}

/// Chooses the row labelled `label` in the open menu, as a click on it does.
pub(super) fn pick(cx: &mut VisualTestContext, label: &str) {
    let mut menu = menu_window(cx).unwrap_or_else(|| panic!("no menu open to pick {label:?}"));
    screen::click(&mut menu, label);
    cx.run_until_parked();
}

/// Chooses row `ix` of the open menu (lines not counted), as a click on it does.
pub(super) fn pick_row(cx: &mut VisualTestContext, ix: usize) {
    let mut menu = menu_window(cx).unwrap_or_else(|| panic!("no menu open to pick row {ix}"));
    let id = {
        let screen = Screen::read(&mut menu);
        let items: Vec<Node<'_>> = rows(&screen)
            .into_iter()
            .filter(|n| n.role() == "MenuItem")
            .collect();
        items
            .get(ix)
            .unwrap_or_else(|| panic!("the menu has no row {ix}"))
            .id()
    };
    menu.simulate_a11y_action(id, AccessibleAction::Click);
    cx.run_until_parked();
}

/// Moves the pointer over row `ix` of the open menu, not of its submenu (lines not counted), then
/// lets `wait` pass.
pub(super) fn hover_row(cx: &mut VisualTestContext, ix: usize, wait: std::time::Duration) {
    let mut menu = first_level(cx).unwrap_or_else(|| panic!("no menu open to hover row {ix}"));
    let id: &'static str = format!("sidebar-menu-item-{ix}").leak();
    let at = menu
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("the menu has no row {ix} drawn"))
        .center();
    menu.simulate_mouse_move(at, None, Modifiers::none());
    cx.executor().advance_clock(wait);
    cx.run_until_parked();
}

/// Opens tab `ix`'s menu and reads its labels.
pub(super) fn tab_menu_labels(cx: &mut VisualTestContext, ix: usize) -> Vec<String> {
    open_tab_menu(cx, ix);
    labels(cx).expect("the tab's menu opens")
}

/// Opens tab `ix`'s menu and reads it as drawn ([`drawn`]).
pub(super) fn tab_menu_drawn(cx: &mut VisualTestContext, ix: usize) -> Vec<String> {
    open_tab_menu(cx, ix);
    drawn(cx).expect("the tab's menu opens")
}

/// Chooses the row labelled `label` in tab `ix`'s menu.
pub(super) fn run_tab_menu(cx: &mut VisualTestContext, ix: usize, label: &str) {
    open_tab_menu(cx, ix);
    pick(cx, label);
}
