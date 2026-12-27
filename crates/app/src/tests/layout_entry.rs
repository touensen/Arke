// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The layout editor and the reset within reach of places that can't be hidden: Settings ›
//! Appearance › Layout (Edit layout, Reset layout with Undo, and the hidden items each with a Show
//! button), and "Edit layout…" on the right click of the sidebar's empty space, the tab strip's
//! empty room and the whole pane bar (`workspace/settings_panel/arrangement.rs`,
//! `workspace/arrange.rs`).

use std::sync::Arc;

use gpui::{Bounds, Modifiers, Pixels, px, size};

use super::*;
use crate::layout::{self, Snapshot};
use crate::settings::{
    NavPlace, Settings, SettingsStore, SidebarSection, TabLayout, TabStripPlace,
};

const HERE: &str = r"C:\w\sub";

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    settle(cx);
}

fn current(cx: &mut VisualTestContext) -> Settings {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.clone())
}

fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let id: &'static str = selector.to_owned().leak();
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    let id: &'static str = selector.to_owned().leak();
    cx.debug_bounds(id).is_some()
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::none());
    settle(cx);
}

/// A window on [`HERE`], tall enough for the longest Settings page, the editor's tip seen.
fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("f0.txt", 1), dir("sub")]);
    fs.insert_many(HERE, 2);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), HERE);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(HERE));
    cx.simulate_resize(size(px(1600.), px(2400.)));
    change(cx, |st| st.layout_tip_seen = true);
    (ws, cx)
}

/// Settings, on its Appearance page.
fn open_appearance(cx: &mut VisualTestContext) {
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.appearance"));
    settle(cx);
}

/// A window whose layout was changed everywhere: the navigation group in the pane bar, Cut and
/// Refresh and the Network section hidden.
fn change_everywhere(cx: &mut VisualTestContext) {
    change(cx, |st| {
        crate::layout::put_nav_at(st, NavPlace::PaneBar);
        st.nav_hidden = vec!["refresh".to_owned()];
        st.pane_bar_hidden = vec!["cut".to_owned()];
        st.hidden_sections = vec![SidebarSection::Network];
    });
}

/// "Edit layout" in Settings leaves the page, so a folder's panes and bars are drawn, and opens the
/// editor over them, its handles on the window's own places; Esc closes it again.
#[gpui::test]
fn the_settings_row_opens_the_editor_over_a_folder(cx: &mut TestAppContext) {
    let (_ws, cx) = open(cx);
    open_appearance(cx);
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));
    assert!(!drawn(cx, "layout-editor"));

    click(cx, "settings-layout-edit");
    assert_eq!(shown_page(cx), None, "the page is left");
    assert!(drawn(cx, "layout-editor"), "the editor is open");
    assert!(drawn(cx, "pane-row"), "over a folder's pane bar");
    assert!(
        drawn(cx, "layout-piece-network"),
        "with its handles over the sidebar"
    );

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!drawn(cx, "layout-editor"));
}

/// "Reset layout" puts the whole arrangement back at once and offers Undo on the page, which
/// brings it all back; with nothing changed the button does nothing.
#[gpui::test]
fn reset_layout_resets_everything_and_undo_restores(cx: &mut TestAppContext) {
    let (_ws, cx) = open(cx);
    open_appearance(cx);
    assert!(layout::is_all_builtin(&current(cx)));
    click(cx, "settings-layout-reset");
    assert!(!drawn(cx, "settings-layout-undo"), "nothing to reset");

    change_everywhere(cx);
    let before = Snapshot::of(&current(cx));
    assert!(!layout::is_all_builtin(&current(cx)));
    click(cx, "settings-layout-reset");
    assert!(layout::is_all_builtin(&current(cx)), "all of it is reset");
    assert!(drawn(cx, "settings-layout-undo"), "Undo is offered");

    click(cx, "settings-layout-undo");
    assert_eq!(Snapshot::of(&current(cx)), before, "Undo brings it back");
    assert!(!drawn(cx, "settings-layout-undo"));
    assert_eq!(
        crate::layout::nav_item_place(crate::layout::Item::Back, &current(cx)),
        NavPlace::PaneBar
    );
}

/// What is hidden is listed under the row, each item with its Show button, and nothing is listed
/// while nothing is hidden; Show draws the item again and takes it off the list.
#[gpui::test]
fn a_hidden_item_listed_in_settings_shows_again(cx: &mut TestAppContext) {
    let (_ws, cx) = open(cx);
    open_appearance(cx);
    for item in ["Refresh", "Cut", "Network"] {
        assert!(
            !drawn(cx, &format!("settings-layout-show-{item}")),
            "{item} is shown, so not listed"
        );
    }

    change_everywhere(cx);
    for item in ["Refresh", "Cut", "Network"] {
        assert!(
            drawn(cx, &format!("settings-layout-show-{item}")),
            "{item} is listed"
        );
    }
    assert!(!drawn(cx, "settings-layout-show-Copy"));

    click(cx, "settings-layout-show-Cut");
    assert!(current(cx).pane_bar_hidden.is_empty(), "Cut is shown again");
    assert!(!drawn(cx, "settings-layout-show-Cut"), "and off the list");
    assert!(drawn(cx, "settings-layout-show-Refresh"));
    assert_eq!(current(cx).nav_hidden, ["refresh"]);
    assert_eq!(current(cx).hidden_sections, [SidebarSection::Network]);
}

/// Right click on the sidebar's empty space (below the tabs, which is the vertical tab strip's
/// empty room), on the horizontal strip's own row after its tabs, and on the pane bar's Up button
/// offers "Edit layout…", which opens the editor.
#[gpui::test]
fn edit_layout_is_in_the_right_click_of_places_that_cant_be_hidden(cx: &mut TestAppContext) {
    let (_ws, cx) = open(cx);
    let edit = t!("layout.edit_menu").into_owned();
    let try_menu = |cx: &mut VisualTestContext, selector: &str| {
        side_menus::right_click(cx, selector);
        let rows = side_menus::labels(cx).unwrap_or_else(|| panic!("{selector} opens a menu"));
        assert!(rows.contains(&edit), "{selector}: {rows:?}");
        side_menus::pick(cx, &edit);
        settle(cx);
        assert!(drawn(cx, "layout-editor"), "{selector}: the editor opens");
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!drawn(cx, "layout-editor"));
    };

    // Below the tabs in the sidebar.
    try_menu(cx, "tab-list-end");
    // Up, in the pane bar (the path box keeps its own menu).
    try_menu(cx, "up");

    // The strip's own row, after the tabs: the window menu stays and "Edit layout…" ends it.
    change(cx, |st| {
        st.tab_layout = TabLayout::Horizontal;
        st.tab_strip_place = TabStripPlace::OwnRow;
    });
    side_menus::right_click(cx, "strip-drag");
    let rows = side_menus::labels(cx).expect("the strip's empty room opens a menu");
    assert!(
        rows.contains(&t!("window.minimize").into_owned()),
        "{rows:?}"
    );
    assert_eq!(rows.last(), Some(&edit));
    side_menus::pick(cx, &edit);
    settle(cx);
    assert!(drawn(cx, "layout-editor"));
}
