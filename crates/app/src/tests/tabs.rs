// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for tabs and dual pane: tab cycling, pinned tabs, saved workspaces, synchronized
//! browsing and folder compare (`workspace.rs`, `workspace/saved.rs`, `explorer/compare.rs`).

use arke_core::compare::Mark;
use std::sync::Arc;

// `settle` here: a few frames, so the workspace has noticed a page that closed.
use super::kit::{change, folders, open_tabs, p, refresh as settle};
use super::*;
use crate::saved_workspaces::WorkspaceStore;
use crate::workspace::{CompareFolders, SelectDifferences, ToggleSyncBrowsing};

fn active(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    ws.update(cx, |ws, _| ws.active)
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

/// Splits the active tab and sends the right pane to `right`; returns both panes.
pub(super) fn split_to(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    right: &str,
) -> (Entity<Explorer>, Entity<Explorer>) {
    let left = ws.update(cx, |ws, _| ws.active_view().clone());
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right_view = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    // The new side opens where the left one is: let it get there first. On a busy machine its
    // listing thread was still running when the navigation below replaced it, so that folder
    // never made it into the right side's history.
    wait_until(cx, &right_view, "the new side's first folder", |v| {
        v.model.as_ref().is_some_and(|m| m.complete)
    });
    right_view.update(cx, |e, cx| e.navigate(p(right), NavKind::New, cx));
    wait_until(cx, &right_view, right, loaded(right));
    cx.run_until_parked();
    (left, right_view)
}

/// The space between two tabs in the sidebar belongs to the tab above it: a click goes to that
/// tab, a middle click closes it, a right click opens its menu (#2414).
#[gpui::test]
fn the_space_between_two_sidebar_tabs_is_the_upper_ones(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    cx.run_until_parked();
    let active = |cx: &mut VisualTestContext| ws.update(cx, |ws, _| ws.active);
    let between = |cx: &mut VisualTestContext| {
        let upper = cx.debug_bounds("tab-0").expect("the first tab");
        let lower = cx.debug_bounds("tab-1").expect("the second tab");
        assert!(upper.bottom() < lower.top(), "{upper:?} {lower:?}");
        gpui::point(
            upper.center().x,
            upper.bottom() + (lower.top() - upper.bottom()) / 2.,
        )
    };
    assert_eq!(active(cx), 2);
    let at = between(cx);
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(active(cx), 0, "a click goes to the tab above");

    cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    cx.run_until_parked();
    let menu = side_menus::labels(cx).expect("the menu opens");
    let close = t!("sidebar.close_tab").into_owned();
    assert!(menu.contains(&close), "the tab's own menu: {menu:?}");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let at = between(cx);
    cx.simulate_mouse_down(at, gpui::MouseButton::Middle, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2, "closed");
    assert_eq!(
        ws.update(cx, |ws, cx| ws
            .active_view()
            .read(cx)
            .current_path()
            .map(Path::to_path_buf)),
        Some(p(r"C:\b")),
        "the one above it was closed, the next took its place"
    );
}

#[gpui::test]
fn ctrl_tab_and_ctrl_shift_tab_cycle_in_tab_order_and_wrap(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 0);

    // Back from the first tab wraps to the last, like a browser.
    cx.simulate_keystrokes("ctrl-shift-tab");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 2);
    cx.simulate_keystrokes("ctrl-shift-tab");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 1);
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 2);
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    assert_eq!(
        active(&ws, cx),
        0,
        "forward from the last wraps to the first"
    );
    cx.simulate_keystrokes("ctrl-pageup");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 2);
    cx.simulate_keystrokes("ctrl-pagedown");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 0);

    // Order is the tab list's, also after a reorder.
    drag_tab_up(cx, 2, 0);
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.active, 1, "the active tab moved one down");
        assert_eq!(tab_paths(ws, cx)[0], Some(p(r"C:\c")));
    });
    cx.simulate_keystrokes("ctrl-shift-tab");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx)[ws.active], Some(p(r"C:\c")));
    });
}

#[gpui::test]
fn pinned_tabs_stay_first_and_survive_bulk_closes(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c", r"C:\d"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);

    // Pinning c moves it to the top.
    ws.update(cx, |ws, cx| ws.toggle_pin(2, cx));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(pinned_tabs(ws, cx), [true, false, false]);
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\c")), Some(p(r"C:\a")), Some(p(r"C:\b"))]
        );
        assert_eq!(ws.active, 0, "the active tab is still c");
    });

    // A new tab asked for at the very top goes below the pinned one; drags can't cross either.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(p(r"C:\d"), 0, false, window, cx);
    });
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx)[1], Some(p(r"C:\d")));
    });
    drag_tab_up(cx, 3, 0);
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx)[1],
            Some(p(r"C:\b")),
            "stops below the pin"
        );
    });
    // A pinned tab dragged below the group is unpinned there instead of staying on top
    // (`dragging_a_tab_onto_the_pin_zone_pins_it`), so no drag can move it down while pinned.

    // Close other tabs keeps the pinned tab too; close all keeps only the pinned tab.
    ws.update_in(cx, |ws, window, cx| ws.close_other_tabs(2, window, cx));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\c")), Some(p(r"C:\d"))]);
    });
    ws.update_in(cx, Workspace::close_all_tabs);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\c"))]);
        assert!(ws.session_snapshot(cx).tabs[0].pinned);
    });

    // Reopening a closed pinned tab brings it back pinned.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(p(r"C:\a"), 1, true, window, cx);
        ws.toggle_pin(1, cx);
        ws.close_tab(1, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(pinned_tabs(ws, cx), [true, true]);
        assert_eq!(tab_paths(ws, cx)[1], Some(p(r"C:\a")));
        // Unpinning moves it just below the pinned group.
        ws.toggle_pin(0, cx);
        assert_eq!(pinned_tabs(ws, cx), [true, false]);
        assert_eq!(tab_paths(ws, cx)[1], Some(p(r"C:\c")));
    });
}

/// Presses on tab `ix` and moves a little so the tab drag starts; returns where it was pressed.
fn start_tab_drag(cx: &mut VisualTestContext, ix: usize) -> gpui::Point<gpui::Pixels> {
    use gpui::{Modifiers, MouseButton, point, px};
    let start = cx
        .debug_bounds(format!("tab-{ix}").leak())
        .expect("the tab should be drawn")
        .center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(12.), px(1.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    start
}

/// Moves the dragged tab to `to` and releases it there.
fn drop_tab_at(cx: &mut VisualTestContext, to: gpui::Point<gpui::Pixels>) {
    use gpui::{Modifiers, MouseButton};
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// Drags tab `from` up over the top edge of tab `onto` (past its midline, so it takes that
/// place) and lets go there: the only way to reorder tabs, there is no key or menu for it.
fn drag_tab_up(cx: &mut VisualTestContext, from: usize, onto: usize) {
    start_tab_drag(cx, from);
    let target = cx
        .debug_bounds(format!("tab-{onto}").leak())
        .expect("the tab should be drawn");
    drop_tab_at(
        cx,
        gpui::point(target.center().x, target.top() + gpui::px(4.)),
    );
}

#[gpui::test]
fn dragging_a_tab_onto_the_pin_zone_pins_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("tab-pin-drop").is_none(),
        "no pin zone without a drag"
    );

    // Dragging c: the Tabs heading becomes the pin zone, and the tabs stay where they were;
    // dropping there pins c at the top.
    let header = cx.debug_bounds("tabs-header").expect("the Tabs heading");
    let tab_a = cx.debug_bounds("tab-0").expect("tab a");
    start_tab_drag(cx, 2);
    let zone = cx
        .debug_bounds("tab-pin-drop")
        .expect("dragging an unpinned tab should show the pin zone");
    assert!(
        zone.top() >= header.top() - gpui::px(0.5)
            && zone.bottom() <= header.bottom() + gpui::px(0.5),
        "the zone takes the heading's place: {zone:?} in {header:?}"
    );
    assert_eq!(cx.debug_bounds("tab-0"), Some(tab_a), "the tabs don't move");
    drop_tab_at(cx, zone.center());
    ws.update(cx, |ws, cx| {
        assert_eq!(pinned_tabs(ws, cx), [true, false, false]);
        assert_eq!(tab_paths(ws, cx)[0], Some(p(r"C:\c")));
    });
    assert!(
        cx.debug_bounds("tab-pin-drop").is_none(),
        "the zone goes away after the drop"
    );

    // A pinned tab gets no pin zone; dragged onto the tab below the pinned group, it is unpinned
    // there.
    start_tab_drag(cx, 0);
    assert!(
        cx.debug_bounds("tab-pin-drop").is_none(),
        "a pinned tab can't be pinned again"
    );
    let below = cx.debug_bounds("tab-1").expect("tab a should be drawn");
    let lower_half = gpui::point(below.center().x, below.bottom() - gpui::px(4.));
    drop_tab_at(cx, lower_half);
    ws.update(cx, |ws, cx| {
        assert_eq!(pinned_tabs(ws, cx), [false, false, false]);
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\a")), Some(p(r"C:\c")), Some(p(r"C:\b"))]
        );
    });
}

/// #301: New tab is a "+" in the Tabs heading, so the tabs start right under the heading, in the
/// row New tab took; the "+" opens Ctrl+T's "go to" as the row did.
#[gpui::test]
fn new_tab_sits_in_the_tabs_heading(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    let header = cx.debug_bounds("tabs-header").expect("the Tabs heading");
    let plus = cx.debug_bounds("new-tab").expect("the New tab button");
    assert!(
        plus.top() >= header.top() - gpui::px(0.5)
            && plus.bottom() <= header.bottom() + gpui::px(0.5),
        "{plus:?} in {header:?}"
    );
    let tab = cx.debug_bounds("tab-0").expect("the tab");
    assert!(
        tab.top() - header.bottom() < crate::theme::h_row_side(),
        "no row between the heading and the tabs: {tab:?} under {header:?}"
    );

    assert!(ws.update(cx, |ws, _| ws.palette.open.is_none()));
    cx.simulate_mouse_down(plus.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(plus.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(
        ws.update(cx, |ws, _| ws.palette.open.is_some()),
        "the + opens the go-to box"
    );
}

#[gpui::test]
fn horizontal_tabs_pin_by_drag_too(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.tab_layout = crate::settings::TabLayout::Horizontal,
                cx,
            );
        });
    });
    cx.run_until_parked();

    start_tab_drag(cx, 1);
    let zone = cx
        .debug_bounds("tab-pin-drop")
        .expect("the pin zone shows under the tab strip");
    drop_tab_at(cx, zone.center());
    ws.update(cx, |ws, cx| {
        assert_eq!(pinned_tabs(ws, cx), [true, false]);
        assert_eq!(tab_paths(ws, cx)[0], Some(p(r"C:\b")));
    });
}

/// Whether each tab browses in sync with its other side, as the session saves them.
fn synced_tabs(ws: &Workspace, cx: &App) -> Vec<bool> {
    ws.session_snapshot(cx)
        .tabs
        .iter()
        .map(|t| t.synced)
        .collect()
}

/// Whether the card a workspace is made or changed on is open, as a screen reader finds it.
pub(super) fn workspace_card_shown(cx: &mut VisualTestContext) -> bool {
    screen::connect(cx);
    let titles = [
        t!("workspaces.save_these"),
        t!("workspaces.rename"),
        t!("sidebar.change_icon"),
    ];
    screen::Screen::read(cx)
        .with_role("Dialog")
        .any(|n| titles.iter().any(|title| n.label() == title))
}

/// Opens the card for a new workspace, as the sidebar's "+" does.
pub(super) fn open_workspace_card(cx: &mut VisualTestContext) {
    let ws = cx.update(|window, _| window.root::<Workspace>().flatten());
    ws.expect("a window of Arke's")
        .update_in(cx, Workspace::toggle_new_workspace);
    cx.run_until_parked();
    assert!(workspace_card_shown(cx), "the card opens");
}

/// Saves the open tabs as the workspace `name`, on its card.
pub(super) fn save_workspace(cx: &mut VisualTestContext, name: &str) {
    open_workspace_card(cx);
    save_workspace_as(cx, name);
}

/// Picks `label` in the menu of the workspace `name`.
pub(super) fn pick_for_workspace(cx: &mut VisualTestContext, name: &str, label: &str) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let icon = [format!("foot-workspace {name}"), format!("rail {name}")]
        .into_iter()
        .find(|icon| cx.debug_bounds(icon.clone().leak()).is_some());
    super::side_menus::right_click(cx, &icon.expect("its icon"));
    super::side_menus::pick(cx, label);
    cx.run_until_parked();
}

/// The problem the card reads out about the name typed, if any.
pub(super) fn workspaces_error(cx: &mut VisualTestContext) -> Option<String> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .with_role("Alert")
        .map(|n| n.label().to_owned())
        .next()
}

/// Types `name` over what the focused name box of the card holds (the suggested name, or the one
/// being changed) and presses Enter.
pub(super) fn save_workspace_as(cx: &mut VisualTestContext, name: &str) {
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(name);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

/// The saved workspace `name` keeps the tabs it was saved with, whatever is open.
pub(super) fn keep_as_saved(cx: &mut VisualTestContext, name: &str) {
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(|w| w.change(name, |saved| saved.auto = false), cx);
        });
    });
    cx.run_until_parked();
}

/// The saved workspace the window shows, as a screen reader hears it with the tabs ("Tabs,
/// Work"); `None` when it shows none.
fn shown_workspace(cx: &mut VisualTestContext) -> Option<String> {
    screen::connect(cx);
    let tabs = t!("sidebar.tabs");
    let screen = screen::Screen::read(cx);
    let list = screen
        .with_role("TabList")
        .find(|l| l.label().starts_with(&*tabs))?;
    list.label()
        .strip_prefix(&*tabs)?
        .strip_prefix(", ")
        .map(str::to_owned)
}

/// #2051: the button of a workspace being renamed finishes the rename, and never saves the open
/// tabs as another workspace.
#[gpui::test]
fn the_button_finishes_a_rename_in_progress(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one")]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\t"));
    let names = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            WorkspaceStore::global(cx)
                .read(cx)
                .workspaces()
                .list()
                .iter()
                .map(|w| w.name.clone())
                .collect::<Vec<_>>()
        })
    };
    save_workspace(cx, "Work");
    assert_eq!(names(cx), ["Work"]);

    pick_for_workspace(cx, "Work", &t!("workspaces.rename"));
    // Its name is selected.
    cx.simulate_input("Office");
    screen::connect(cx);
    super::network::press(cx, &t!("layout.done"));
    assert_eq!(names(cx), ["Office"], "renamed, and no second workspace");
    assert!(!workspace_card_shown(cx), "done with");
}

#[gpui::test]
fn saved_workspaces_save_open_and_show_in_ctrl_t(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    fs.insert_many(r"C:\x", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\t"));
    open_tabs(&ws, cx, &[r"C:\t\one"]);
    split_to(&ws, cx, r"C:\t\two");
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));

    save_workspace(cx, "  ");
    assert!(workspace_card_shown(cx), "not without a name");
    save_workspace_as(cx, "Work");
    assert!(!workspace_card_shown(cx), "saving closes the card");
    let saved = cx.update(|_, cx| {
        WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get("work")
            .cloned()
    });
    let saved = saved.expect("saved");
    assert_eq!(saved.tabs.len(), 2);
    assert!(saved.tabs[0].pinned);
    assert_eq!(saved.tabs[1].panes, [p(r"C:\t\one"), p(r"C:\t\two")]);
    keep_as_saved(cx, "Work");

    // Somewhere else entirely, then open it again: the pinned tab isn't doubled.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(p(r"C:\x"), 2, true, window, cx);
        ws.close_tab(1, window, cx);
    });
    cx.run_until_parked();
    ws.update_in(cx, |ws, window, cx| {
        ws.open_saved_workspace("Work", window, cx);
    });
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            all_pane_paths(ws, cx),
            [vec![p(r"C:\t")], vec![p(r"C:\t\one"), p(r"C:\t\two")]]
        );
        assert_eq!(pinned_tabs(ws, cx), [true, false]);
        assert_eq!(ws.active, 1, "the tab that was active when saved");
    });
    // The replaced tab comes back with Ctrl+Shift+T.
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert!(all_pane_paths(ws, cx).contains(&vec![p(r"C:\x")]));
    });

    // Ctrl+T lists it by name.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let palette = ws.update(cx, |ws, _| ws.palette.open.as_ref().map(|(p, _)| p.clone()));
    let palette = palette.expect("palette open");
    cx.simulate_input("Work");
    cx.run_until_parked();
    let labels = palette.update(cx, |p, _| p.row_labels());
    assert_eq!(
        labels.first().map(String::as_str),
        Some("Work"),
        "{labels:?}"
    );
}

/// The saved workspace a window shows is named beside the tabs (#269): once the tabs are saved
/// as one or one is opened, following a rename, and gone once its tabs are closed or it is
/// deleted.
#[gpui::test]
fn the_tabs_show_the_workspace_name(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\w", 1);
    fs.insert_many(r"C:\x", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\w"));
    let shown = shown_workspace;
    assert_eq!(shown(cx), None);
    assert!(cx.debug_bounds("tabs-workspace").is_none());

    save_workspace(cx, "Work");
    assert_eq!(shown(cx).as_deref(), Some("Work"), "saved as Work");
    assert!(cx.debug_bounds("tabs-workspace").is_some(), "drawn");

    // Renamed: the name follows.
    pick_for_workspace(cx, "Work", &t!("workspaces.rename"));
    save_workspace_as(cx, "Office");
    assert_eq!(shown(cx).as_deref(), Some("Office"));

    // One that doesn't remember its tabs, its tab closed: the window no longer shows it.
    keep_as_saved(cx, "Office");
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(p(r"C:\x"), 1, true, window, cx);
        ws.close_tab(0, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown(cx), None, "its tabs are closed");

    // Opened again, then deleted.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_saved_workspace("Office", window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown(cx).as_deref(), Some("Office"), "opened");
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| s.update(|w| w.take("office"), cx));
    });
    cx.run_until_parked();
    assert_eq!(shown(cx), None, "deleted");
    assert!(cx.debug_bounds("tabs-workspace").is_none());
}

/// Deleting a saved workspace can be undone: the toast that says so has Undo, which puts the
/// workspace back in its place.
#[gpui::test]
fn a_deleted_workspace_comes_back_with_undo(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\w", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\w"));
    for name in ["One", "Two", "Three"] {
        save_workspace(cx, name);
    }
    let names = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            WorkspaceStore::global(cx)
                .read(cx)
                .workspaces()
                .list()
                .iter()
                .map(|w| w.name.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(names(cx), ["One", "Two", "Three"]);

    pick_for_workspace(cx, "Two", &t!("workspaces.delete_this"));
    assert_eq!(names(cx), ["One", "Three"]);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let undo = cx
        .debug_bounds("toast-notice-action-0")
        .expect("the toast offers Undo")
        .center();
    cx.simulate_click(undo, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(names(cx), ["One", "Two", "Three"], "back in its place");
}

/// The workspace name comes back with the last session (#269): only on the tabs that came from
/// it, and the next snapshot carries it again.
#[gpui::test]
fn the_workspace_name_comes_back_with_the_session(cx: &mut TestAppContext) {
    use crate::settings::{Session, SessionTab, SessionWorkspace};
    let fs = folders(&[r"C:\p", r"C:\q", r"C:\r"]);
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    let tab = |path: &str| SessionTab {
        panes: vec![p(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned: false,
        name: None,
        synced: false,
        home: false,
        page: None,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    };
    cx.update(|cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(
                |w| {
                    let _ = w.save("Work", vec![tab(r"C:\p"), tab(r"C:\r")], 0);
                    // One that keeps up has every tab of the window.
                    w.change("Work", |saved| saved.auto = false);
                },
                cx,
            );
        });
    });
    let session = Session {
        tabs: vec![tab(r"C:\p"), tab(r"C:\q"), tab(r"C:\r")],
        active: 0,
        workspace: Some(SessionWorkspace {
            name: "Work".to_owned(),
            tabs: vec![0, 2],
            other: serde_json::Map::new(),
        }),
        split: None,
        other: serde_json::Map::new(),
    };
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            p(r"C:\p"),
            false,
            Some(session),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(shown_workspace(cx).as_deref(), Some("Work"));
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.tab_views().count(), 3);
        assert_eq!(
            ws.session_snapshot(cx).workspace,
            Some(SessionWorkspace {
                name: "Work".to_owned(),
                tabs: vec![0, 2],
                other: serde_json::Map::new(),
            }),
            "saved again with the same tabs"
        );
    });
    // Its two tabs closed: the other tab doesn't keep the name.
    ws.update_in(cx, |ws, window, cx| {
        ws.close_tab(2, window, cx);
        ws.close_tab(0, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown_workspace(cx), None);
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.session_snapshot(cx).workspace, None);
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn synchronized_browsing_repeats_moves_in_the_other_pane(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\l", vec![dir("sub"), dir("only")]);
    fs.insert_many(r"C:\l\sub", 1);
    fs.insert_many(r"C:\l\only", 1);
    fs.insert_dir(r"C:\r", vec![dir("SUB")]);
    fs.insert_many(r"C:\r\SUB", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\l");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\l"));
    let (left, right) = split_to(&ws, cx, r"C:\r");
    cx.dispatch_action(ToggleSyncBrowsing);
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, cx| synced_tabs(ws, cx)), [true]);
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 1);

    // Into a subfolder on the right: the left follows (names match in any case).
    right.update(cx, |e, cx| e.navigate(p(r"C:\r\SUB"), NavKind::New, cx));
    wait_until(cx, &right, "right sub", loaded(r"C:\r\SUB"));
    wait_until(cx, &left, "left follows down", loaded(r"C:\l\sub"));

    // Up on the right: the left goes up too.
    right.update(cx, |e, cx| e.navigate(p(r"C:\r"), NavKind::New, cx));
    wait_until(cx, &right, "right up", loaded(r"C:\r"));
    wait_until(cx, &left, "left follows up", loaded(r"C:\l"));

    // From the left into a folder the right doesn't have: the right stays put.
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    left.update(cx, |e, cx| e.navigate(p(r"C:\l\only"), NavKind::New, cx));
    wait_until(cx, &left, "left only", loaded(r"C:\l\only"));
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(
        right.update(cx, |e, _| e.current_path().map(Path::to_path_buf)),
        Some(p(r"C:\r"))
    );

    // Off: moves no longer repeat, and the flag is saved with the session.
    assert!(ws.update(cx, |ws, cx| ws.session_snapshot(cx).tabs[0].synced));
    cx.dispatch_action(ToggleSyncBrowsing);
    left.update(cx, |e, cx| e.navigate(p(r"C:\l"), NavKind::New, cx));
    wait_until(cx, &left, "left up", loaded(r"C:\l"));
    cx.run_until_parked();
    assert_eq!(
        right.update(cx, |e, _| e.current_path().map(Path::to_path_buf)),
        Some(p(r"C:\r"))
    );
}

#[gpui::test]
fn compare_folders_marks_and_selects_the_differences(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![
            file("same.txt", 1),
            file("changed.txt", 1),
            file("left.txt", 1),
            dir("sub"),
        ],
    );
    fs.insert_dir(
        r"C:\b",
        vec![
            file("same.txt", 1),
            file("Changed.txt", 2),
            file("right.txt", 1),
        ],
    );
    fs.insert_many(r"C:\a\sub", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    let (left, right) = split_to(&ws, cx, r"C:\b");

    cx.dispatch_action(CompareFolders);
    cx.update(|window, _| window.refresh());
    wait_until(cx, &left, "left marks", |e| e.compare.is_some());
    wait_until(cx, &right, "right marks", |e| e.compare.is_some());
    let marks = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        view.update(cx, |e, _| {
            let mut m: Vec<(String, Mark)> = e
                .compare
                .as_ref()
                .map_or_default(|m| m.iter().map(|(k, v)| (k.to_string(), *v)).collect());
            m.sort_by(|a, b| a.0.cmp(&b.0));
            m
        })
    };
    assert_eq!(
        marks(&left, cx),
        [
            ("changed.txt".to_owned(), Mark::Differs),
            ("left.txt".to_owned(), Mark::Unique),
            ("sub".to_owned(), Mark::Unique),
        ]
    );
    assert_eq!(
        marks(&right, cx),
        [
            ("Changed.txt".to_owned(), Mark::Differs),
            ("right.txt".to_owned(), Mark::Unique),
        ]
    );

    cx.dispatch_action(SelectDifferences);
    cx.run_until_parked();
    assert_eq!(
        left.update(cx, |e, _| sorted(selected_names(e))),
        ["changed.txt", "left.txt", "sub"]
    );
    assert_eq!(
        right.update(cx, |e, _| sorted(selected_names(e))),
        ["Changed.txt", "right.txt"]
    );

    // Going into a folder ends the comparison on both sides.
    left.update(cx, |e, cx| e.navigate(p(r"C:\a\sub"), NavKind::New, cx));
    wait_until(cx, &left, "sub", loaded(r"C:\a\sub"));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(left.update(cx, |e, _| e.compare.is_none()));
    assert!(right.update(cx, |e, _| e.compare.is_none()));
    assert!(!left.update(cx, |e, _| e.pane.comparing));
}

/// Alt+C and Alt+M select what arrived in the other pane (like a paste), Shift+Tab switches sides
/// like Tab, and the sync and compare toggles are drawn once, in the right pane.
#[gpui::test]
fn copies_to_the_other_pane_select_what_arrived(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\l", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\r", vec![file("z.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    {
        // Copies and moves land in the fake file system, as the real ones would.
        let fs = Arc::clone(&fs);
        *shell.on_op.lock() = Some(Box::new(move |op| {
            let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = op else {
                return;
            };
            let names: Vec<&str> = sources
                .iter()
                .map(|p| p.file_name().unwrap().to_str().unwrap())
                .collect();
            for name in &names {
                fs.add_file(dest, name, 1);
            }
            fs.emit_changed(dest, &names);
        }));
    }
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\l");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\l"));
    let (left, right) = split_to(&ws, cx, r"C:\r");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(
        [&left, &right].map(|v| v.update(cx, |e, _| e.pane.pair_toggles)),
        [false, true]
    );

    // Shift+Tab from the right goes to the left (Tab is covered elsewhere).
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 1);
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);

    left.update(cx, |e, cx| e.select_index(1, cx));
    assert_eq!(left.update(cx, |e, _| selected_names(e)), ["b.txt"]);
    cx.simulate_keystrokes("alt-c");
    wait_until(cx, &right, "the copy is selected on the right", |e| {
        selected_names(e) == ["b.txt"]
    });
    assert_eq!(
        ws.update(cx, |ws, _| ws.active_pane()),
        0,
        "the left side stays active"
    );
    assert_eq!(left.update(cx, |e, _| selected_names(e)), ["b.txt"]);
}

/// The item menu offers "Copy to/Move to other pane" (Alt+C / Alt+M) only in a split tab, and
/// they copy like the shortcuts do.
#[gpui::test]
fn item_menu_copies_to_the_other_pane_only_when_split(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\l", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\r", vec![file("z.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    {
        let fs = Arc::clone(&fs);
        *shell.on_op.lock() = Some(Box::new(move |op| {
            let FileOp::Copy { sources, dest } = op else {
                return;
            };
            let names: Vec<&str> = sources
                .iter()
                .map(|p| p.file_name().unwrap().to_str().unwrap())
                .collect();
            for name in &names {
                fs.add_file(dest, name, 1);
            }
            fs.emit_changed(dest, &names);
        }));
    }
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\l");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\l"));
    let copy = t!("menu.copy_to_other_pane").into_owned();
    let mv = t!("menu.move_to_other_pane").into_owned();

    right_click(&first, cx, Some(1));
    let labels = menu_labels(&first, cx).expect("a menu opens");
    assert!(
        !labels.contains(&copy) && !labels.contains(&mv),
        "one pane: nothing to copy to, {labels:?}"
    );

    let (left, right) = split_to(&ws, cx, r"C:\r");
    right_click(&left, cx, Some(1));
    let labels = menu_labels(&left, cx).expect("a menu opens");
    let at = labels.iter().position(|l| *l == copy).expect("copy item");
    assert_eq!(labels.get(at + 1), Some(&mv), "move right under copy");
    let shortcuts = left.update(cx, |e, _| {
        let menu = e.context_menu.open.as_ref().expect("still open");
        [menu.shortcut_of(&copy), menu.shortcut_of(&mv)]
    });
    assert_eq!(shortcuts, [Some("Alt+C"), Some("Alt+M")]);

    run_command(&left, cx, MenuCommand::CopyToPeer);
    wait_until(cx, &right, "the copy is selected on the right", |e| {
        selected_names(e) == ["b.txt"]
    });
    assert!(
        matches!(shell.ops.lock().as_slice(), [FileOp::Copy { dest, .. }] if dest == Path::new(r"C:\r")),
        "copied into the other pane's folder"
    );
}

/// Unsplitting from the right side keeps the right side and closes the left one; splitting and
/// unsplitting again and again leaves one tab (#796). Ctrl+Shift+T brings the closed side back
/// as the tab before, in its on-screen order.
#[gpui::test]
fn unsplitting_from_the_right_keeps_the_left_side_first(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\l", 1);
    fs.insert_many(r"C:\r", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\l");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\l"));
    let (_, right) = split_to(&ws, cx, r"C:\r");
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.pane_views().len(), 1);
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\r"))],
            "the clicked side stays"
        );
    });
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\l")), Some(p(r"C:\r"))],
            "the left side comes back before"
        );
    });
    // Split and unsplit over and over, from either side: the tabs stay as they are.
    for _ in 0..3 {
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
        cx.run_until_parked();
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
        cx.run_until_parked();
    }
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.pane_views().len(), 1);
        assert_eq!(tab_paths(ws, cx).len(), 2, "no tabs pile up");
    });
}

/// The item the preview shows.
fn previewing(v: &Explorer, cx: &App) -> Option<String> {
    v.preview.read(cx).shown().map(|p| p.entry.name.to_string())
}

/// A split tab has one preview, at its right end, showing the active side's item: switching
/// sides switches it over, and the side left behind drops its own copy. Unsplit, the pane draws
/// its own preview again.
#[gpui::test]
fn split_tab_shares_one_preview_that_follows_the_active_side(cx: &mut TestAppContext) {
    use gpui::px;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("left.txt", 4)]);
    fs.set_content(Path::new(r"C:\a\left.txt"), b"left".to_vec());
    fs.insert_dir(r"C:\b", vec![file("right.txt", 5)]);
    fs.set_content(Path::new(r"C:\b\right.txt"), b"right".to_vec());
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    cx.simulate_resize(gpui::size(px(1700.), px(900.)));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.preview_pane = true, cx));
    });
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    assert!(first.update(cx, |v, _| v.fit_for_test().0), "own preview");
    assert!(
        ws.update(cx, |ws, _| ws.shared_preview_for_test())
            .is_none()
    );

    let (left, right) = split_to(&ws, cx, r"C:\b");
    let shared = ws
        .update(cx, |ws, _| ws.shared_preview_for_test())
        .expect("the split tab has a shared preview");
    for view in [&left, &right] {
        assert!(
            !view.update(cx, |v, _| v.fit_for_test().0),
            "no side draws its own preview"
        );
    }
    // The panes share what the preview leaves; the right one's top bar runs on above it.
    let (left_paper, left_bar) = left.update(cx, |v, _| v.widths_for_test());
    let (right_paper, right_bar) = right.update(cx, |v, _| v.widths_for_test());
    assert_eq!(left_paper, left_bar);
    assert_eq!(right_bar - right_paper, shared.reserve());
    let content = px(1700.) - crate::theme::sidebar_full_width();
    assert!(
        (f32::from(left_paper + right_paper + shared.reserve()) - f32::from(content)).abs() < 0.5,
        "{left_paper:?} + {right_paper:?} + {shared:?} fill {content:?}"
    );

    // The split opened on the right: its selection is previewed.
    right.update(cx, |e, cx| e.select_index(0, cx));
    wait_until_app(cx, &right, "right previewed", |v, cx| {
        previewing(v, cx).as_deref() == Some("right.txt")
    });
    assert!(right.update(cx, |v, _| v.pane.preview_host.is_some()));
    assert!(left.update(cx, |v, _| v.pane.preview_host.is_none()));

    // Over to the left side: the preview follows it, the right side lets go of its item.
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);
    left.update(cx, |e, cx| e.select_index(0, cx));
    wait_until_app(cx, &left, "left previewed", |v, cx| {
        previewing(v, cx).as_deref() == Some("left.txt")
    });
    assert!(left.update(cx, |v, _| v.pane.preview_host.is_some()));
    assert!(right.update(cx, |v, _| v.pane.preview_host.is_none()));
    assert_eq!(right.update(cx, |v, cx| previewing(v, cx)), None);

    // And back by clicking into the right side.
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    wait_until_app(cx, &right, "right previewed again", |v, cx| {
        previewing(v, cx).as_deref() == Some("right.txt")
    });
    assert_eq!(left.update(cx, |v, cx| previewing(v, cx)), None);

    // Unsplit: the kept pane draws its own preview again.
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    assert!(
        ws.update(cx, |ws, _| ws.shared_preview_for_test())
            .is_none()
    );
    assert!(
        right.update(cx, |v, _| v.fit_for_test().0),
        "own preview again"
    );
    assert_eq!(
        right.update(cx, |v, cx| previewing(v, cx)).as_deref(),
        Some("right.txt")
    );
}

/// Ctrl+W in split view closes only the active side: the other one stays as the tab's pane and
/// takes focus. Pressed again, it closes the tab. Ctrl+Shift+T brings the closed side back.
#[gpui::test]
fn ctrl_w_closes_the_active_side_then_the_tab(cx: &mut TestAppContext) {
    use gpui::Focusable as _;
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\c");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\c"));
    open_tabs(&ws, cx, &[r"C:\a"]);
    let (_, right) = split_to(&ws, cx, r"C:\b");
    // Make the left side the active one.
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);

    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            ws.pane_views(),
            std::slice::from_ref(&right),
            "the right side stays"
        );
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\c")), Some(p(r"C:\b"))]);
        assert_eq!(ws.active, 1);
    });
    assert!(
        cx.update(|window, cx| right.read(cx).focus_handle(cx).is_focused(window)),
        "the side left takes focus"
    );

    // Not split any more: Ctrl+W closes the tab.
    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\c"))]);
    });

    // Reopening brings back the tab, then the closed side as a tab of its own.
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\c")), Some(p(r"C:\a")), Some(p(r"C:\b"))]
        );
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_from_another_app_opens_as_a_tab_and_reuses_one_showing_it(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\dl", 3);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));

    let one: Arc<str> = "file_000001.txt".into();
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(
            Target::Folder(p(r"C:\dl")),
            vec![Arc::clone(&one)],
            window,
            cx,
        );
    });
    let dl = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &dl, "dl", loaded(r"C:\dl"));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);
    assert_eq!(active(&ws, cx), 1);
    assert_eq!(
        dl.update(cx, |e, _| selected_names(e)),
        vec!["file_000001.txt"]
    );

    // Again for the same folder (other case, trailing backslash) while on the first tab: the tab
    // already showing it comes back with the new item selected, no third tab.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    let two: Arc<str> = "file_000002.txt".into();
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(
            Target::Folder(p(r"c:\DL\")),
            vec![Arc::clone(&two)],
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);
    assert_eq!(active(&ws, cx), 1);
    assert_eq!(
        dl.update(cx, |e, _| selected_names(e)),
        vec!["file_000002.txt"]
    );
    // The folder was already listed: the item also gets the cursor (focus), not just the selection.
    let at_cursor = dl.update(cx, |e, _| {
        e.cursor.and_then(|ix| {
            e.view()
                .and_then(|v| v.get(ix).map(|entry| entry.name.to_string()))
        })
    });
    assert_eq!(at_cursor.as_deref(), Some("file_000002.txt"));
}

/// #1891: a folder shortcut handed over again comes to the tab that already shows where it leads,
/// instead of opening one more tab each time.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_shortcut_from_another_app_reuses_the_tab_on_its_target(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\target", 2);
    fs.insert_dir(
        r"C:\link",
        vec![file("desktop.ini", 64), file("target.lnk", 128)],
    );
    fs.set_content(
        r"C:\link\desktop.ini",
        b"[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\nFlags=2\r\n"
            .to_vec(),
    );
    let shell = Arc::new(FakeShell::default());
    shell
        .shortcuts
        .lock()
        .push((p(r"C:\link\target.lnk"), p(r"C:\target"), true));
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));

    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(Target::Folder(p(r"C:\link")), Vec::new(), window, cx);
    });
    let opened = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &opened, "the shortcut's target", loaded(r"C:\target"));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);

    // Again, from the first tab: the tab on the target comes forward, no third tab.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(Target::Folder(p(r"C:\link")), Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);
    assert_eq!(active(&ws, cx), 1);
}

/// #1891: every way another program (or the API) opens a folder takes the one-tab-per-folder
/// setting into account: the tab already showing it comes forward with the setting on, a new one
/// opens with it off.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn opening_from_outside_follows_one_tab_per_folder(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\b", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));

    // On: the tab on b comes forward, from another app and from the API.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(Target::Folder(p(r"C:\b")), Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 1));
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    ws.update_in(cx, |ws, window, cx| {
        ws.api_open(p(r"C:\b"), true, Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 1));

    // Off: each asks for a tab of its own.
    change(cx, |s| s.one_tab_per_folder = false);
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(Target::Folder(p(r"C:\b")), Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 3);
    ws.update_in(cx, |ws, window, cx| {
        ws.api_open(p(r"C:\b"), true, Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 4);
}

/// #875: a shortcut to a folder opens the folder it leads to in a new tab from a middle click and
/// from the menu's "Open in new tab", as a double click opens it in the pane.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_shortcut_opens_its_target_in_a_new_tab(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("go.lnk", 1)]);
    fs.insert_many(r"C:\target", 2);
    let shell = Arc::new(FakeShell::default());
    shell
        .shortcuts
        .lock()
        .push((p(r"C:\a\go.lnk"), p(r"C:\target"), true));
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    let wait_for_tabs = |cx: &mut VisualTestContext, count: usize| {
        wait(cx, &format!("{count} tabs"), |cx| {
            tab_count(&ws, cx) == count
        });
    };

    // The menu: the row is there, and the target opens behind this tab.
    first.update(cx, |v, _| {
        v.selection.select_names(["go.lnk"].map(Arc::<str>::from));
    });
    right_click(&first, cx, Some(0));
    let labels = menu_labels(&first, cx).expect("the menu is open");
    assert!(
        labels.contains(&t!("menu.open_in_new_tab").into_owned()),
        "{labels:?}"
    );
    run_command(&first, cx, MenuCommand::OpenInNewTab);
    wait_for_tabs(cx, 2);
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\a")), Some(p(r"C:\target"))]);
    });
    assert_eq!(active(&ws, cx), 0);

    // Middle click, with one tab per folder off so a second tab on the target shows it.
    change(cx, |s| s.one_tab_per_folder = false);
    let (bounds, row) = first.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let at = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
    wait_for_tabs(cx, 3);
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [
                Some(p(r"C:\a")),
                Some(p(r"C:\target")),
                Some(p(r"C:\target"))
            ]
        );
    });
}

#[gpui::test]
fn closing_the_last_tab_closes_the_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));

    // Like File Explorer and browsers, not via Home first (#98).
    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| cx.windows().len()), 0);
}

#[gpui::test]
fn mouse_back_and_forward_work_anywhere_in_the_window(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseUpEvent, NavigationDirection, point, px};
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    for path in [r"C:\b", r"C:\c"] {
        view.update(cx, |e, cx| e.navigate(p(path), NavKind::New, cx));
        wait_until(cx, &view, path, loaded(path));
    }
    cx.run_until_parked();
    let press = |cx: &mut VisualTestContext, direction, position| {
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Navigate(direction),
            position,
            modifiers: Modifiers::none(),
            click_count: 1,
        });
        cx.run_until_parked();
    };
    let at = |cx: &mut VisualTestContext| {
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf))
    };

    // Over the list: the pane handles it.
    let list = view.update(cx, |e, _| e.list_bounds_for_test());
    let over_list = point(list.left() + px(40.), list.top() + px(10.));
    press(cx, NavigationDirection::Back, over_list);
    wait_until(cx, &view, "back to b", loaded(r"C:\b"));
    assert_eq!(at(cx), Some(p(r"C:\b")));

    // Left of the list (the sidebar), outside any pane: still the active tab.
    let beside = point(px(8.), list.top() + px(10.));
    assert!(beside.x < list.left(), "the test point is outside the list");
    press(cx, NavigationDirection::Back, beside);
    wait_until(cx, &view, "back to a", loaded(r"C:\a"));
    assert_eq!(at(cx), Some(p(r"C:\a")));
    press(cx, NavigationDirection::Forward, beside);
    wait_until(cx, &view, "forward to b", loaded(r"C:\b"));
    assert_eq!(at(cx), Some(p(r"C:\b")));
}

/// #497: like File Explorer and browsers, the mouse back/forward buttons act on release. A press
/// alone does nothing (held for any time), the release goes back once, and a release that went
/// to another window (the press guard's cancel) doesn't.
#[gpui::test]
fn mouse_back_and_forward_act_on_release(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, NavigationDirection};
    use gpui::{point, px};
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    for path in [r"C:\b", r"C:\c"] {
        view.update(cx, |e, cx| e.navigate(p(path), NavKind::New, cx));
        wait_until(cx, &view, path, loaded(path));
    }
    cx.run_until_parked();
    let at = |cx: &mut VisualTestContext| {
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf))
    };
    let list = view.update(cx, |e, _| e.list_bounds_for_test());
    let over_list = point(list.left() + px(40.), list.top() + px(10.));
    let beside = point(px(8.), list.top() + px(10.));
    let down = |cx: &mut VisualTestContext, direction, position| {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Navigate(direction),
            position,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        cx.run_until_parked();
    };
    let up = |cx: &mut VisualTestContext, direction, position, click_count| {
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Navigate(direction),
            position,
            modifiers: Modifiers::none(),
            click_count,
        });
        cx.run_until_parked();
    };

    // A pane: the press alone does nothing, the release goes back once.
    down(cx, NavigationDirection::Back, over_list);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(at(cx), Some(p(r"C:\c")), "a press alone doesn't navigate");
    up(cx, NavigationDirection::Back, over_list, 1);
    wait_until(cx, &view, "back to b", loaded(r"C:\b"));
    assert_eq!(at(cx), Some(p(r"C:\b")), "the release goes back, once");

    // Beside the list (the sidebar): the same.
    down(cx, NavigationDirection::Back, beside);
    assert_eq!(at(cx), Some(p(r"C:\b")), "a press alone doesn't navigate");
    up(cx, NavigationDirection::Back, beside, 1);
    wait_until(cx, &view, "back to a", loaded(r"C:\a"));
    assert_eq!(at(cx), Some(p(r"C:\a")), "the release goes back, once");
    down(cx, NavigationDirection::Forward, beside);
    assert_eq!(at(cx), Some(p(r"C:\a")), "a press alone doesn't navigate");
    up(cx, NavigationDirection::Forward, beside, 1);
    wait_until(cx, &view, "forward to b", loaded(r"C:\b"));
    assert_eq!(at(cx), Some(p(r"C:\b")), "the release goes forward, once");

    // A release that went to another window is a cancel (no click), not a navigation.
    let nowhere = point(px(-100_000.), px(-100_000.));
    up(cx, NavigationDirection::Back, nowhere, 0);
    up(cx, NavigationDirection::Forward, nowhere, 0);
    assert_eq!(
        at(cx),
        Some(p(r"C:\b")),
        "a cancelled press doesn't navigate"
    );
}

/// #70: a two-finger swipe on a touchpad (sideways wheel messages in fractions of a notch) goes
/// back or forward once per swipe; a mouse wheel tilted sideways (whole notches) and a short swipe
/// don't, and neither does a swipe with the setting off.
#[gpui::test]
fn touchpad_swipes_go_back_and_forward(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    view.update(cx, |e, cx| e.navigate(p(r"C:\b"), NavKind::New, cx));
    wait_until(cx, &view, "b", loaded(r"C:\b"));
    let at = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        view.update(cx, |e, _| e.display_path().map(Path::to_path_buf))
    };
    // A swipe is a burst of messages; bursts are kept apart by waiting out the gap.
    let swipe = |cx: &mut VisualTestContext, lines: f32, count: usize| {
        for _ in 0..count {
            cx.simulate_event(ScrollEvent {
                position: point(px(400.), px(300.)),
                delta: ScrollDelta::Lines(point(lines, 0.)),
                ..ScrollEvent::default()
            });
        }
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(300));
    };
    swipe(cx, 0.75, 4);
    assert_eq!(at(cx), Some(p(r"C:\b")), "a short swipe doesn't count");
    swipe(cx, 0.75, 12);
    assert_eq!(
        at(cx),
        Some(p(r"C:\a")),
        "fingers right: back, one step only"
    );
    swipe(cx, -0.75, 12);
    assert_eq!(at(cx), Some(p(r"C:\b")), "fingers left: forward");
    swipe(cx, 3., 4);
    assert_eq!(
        at(cx),
        Some(p(r"C:\b")),
        "a tilted mouse wheel sends whole notches"
    );

    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, _| s.settings.swipe_nav = false);
    });
    swipe(cx, 0.75, 12);
    assert_eq!(at(cx), Some(p(r"C:\b")), "the setting is off");
}

/// #1635: a precision touchpad's swipe comes through Direct Manipulation as pixels, between a
/// start and an end: fingers right go back, left go forward, once per gesture. A short one
/// doesn't count, nor one mostly down the list that drifts sideways.
#[gpui::test]
fn precision_touchpad_swipes_go_back_and_forward(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, TouchPhase, point, px};
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    view.update(cx, |e, cx| e.navigate(p(r"C:\b"), NavKind::New, cx));
    wait_until(cx, &view, "b", loaded(r"C:\b"));
    let at = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        view.update(cx, |e, _| e.display_path().map(Path::to_path_buf))
    };
    // One gesture: a start, `count` steps of (x, y) pixels, an end, as the ARM test machine's
    // touchpad sends them (steps of 30 to 70 px).
    let gesture = |cx: &mut VisualTestContext, x: f32, y: f32, count: usize| {
        let event = |delta: (f32, f32), touch_phase| ScrollEvent {
            position: point(px(400.), px(300.)),
            delta: ScrollDelta::Pixels(point(px(delta.0), px(delta.1))),
            touch_phase,
            ..ScrollEvent::default()
        };
        cx.simulate_event(event((x, y), TouchPhase::Started));
        for _ in 1..count {
            cx.simulate_event(event((x, y), TouchPhase::Moved));
        }
        cx.simulate_event(event((0., 0.), TouchPhase::Ended));
        cx.run_until_parked();
    };
    gesture(cx, 30., 0., 2);
    assert_eq!(at(cx), Some(p(r"C:\b")), "a short swipe doesn't count");
    gesture(cx, 45., 2., 8);
    assert_eq!(
        at(cx),
        Some(p(r"C:\a")),
        "fingers right: back, one step only"
    );
    gesture(cx, -45., -2., 8);
    assert_eq!(at(cx), Some(p(r"C:\b")), "fingers left: forward");
    gesture(cx, 20., 60., 10);
    assert_eq!(
        at(cx),
        Some(p(r"C:\b")),
        "scrolling down the list while drifting sideways"
    );
}

/// Home where the tab starts, as when Arke takes File Explorer's Home over: nothing comes
/// before it in the history.
fn start_on_home(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    ws.update_in(cx, |ws, window, cx| {
        ws.show_taken_over(arke_core::takeover::Target::Home, Vec::new(), window, cx);
    });
}

/// Opens `path` from its card on Home, as a screen reader's click on the card does. The folder
/// becomes the one favorite first, so Home has a card for it.
fn open_from_home(cx: &mut VisualTestContext, path: &Path) {
    let folder = path.to_path_buf();
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.favorites = Some(vec![folder]), cx);
        });
    });
    cx.run_until_parked();
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    press_as(cx, "Button", &name);
}

/// #70: a folder opened from Home goes back to Home, like a browser. Home where the tab started
/// is as far back as it goes; Home opened over a folder goes back to that folder.
#[gpui::test]
fn back_from_a_folder_opened_from_home_returns_to_home(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseUpEvent, NavigationDirection, point, px};
    let fs = FakeFs::new();
    for dir in [r"C:\Users\me", r"C:\Users\me\Desktop", r"C:\work"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\Users\me");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "profile", loaded(r"C:\Users\me"));
    let page = shown_page;
    let at = |cx: &mut VisualTestContext| {
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf))
    };
    let back = |cx: &mut VisualTestContext| {
        // Over the sidebar, as with Home showing there is no list to press over.
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Navigate(NavigationDirection::Back),
            position: point(px(8.), px(300.)),
            modifiers: Modifiers::none(),
            click_count: 1,
        });
        cx.run_until_parked();
    };
    let home = t!("home.title").into_owned();

    // The reporter's steps: Home at startup, Desktop from Home, then back twice.
    start_on_home(&ws, cx);
    open_from_home(cx, &p(r"C:\Users\me\Desktop"));
    wait_until(cx, &view, "desktop", loaded(r"C:\Users\me\Desktop"));
    assert_eq!(page(cx), None);
    back(cx);
    assert_eq!(
        page(cx).as_deref(),
        Some(home.as_str()),
        "back from Desktop shows Home"
    );
    back(cx);
    assert_eq!(
        page(cx).as_deref(),
        Some(home.as_str()),
        "Home is where the tab started"
    );

    // Home opened over a folder: back from the folder opened from it shows Home, and back
    // again closes Home on the folder it was opened from.
    open_from_home(cx, &p(r"C:\work"));
    wait_until(cx, &view, "work", loaded(r"C:\work"));
    open_home(cx, false);
    open_from_home(cx, &p(r"C:\Users\me\Desktop"));
    wait_until(cx, &view, "desktop again", loaded(r"C:\Users\me\Desktop"));
    back(cx);
    assert_eq!(page(cx).as_deref(), Some(home.as_str()));
    back(cx);
    wait_until(cx, &view, "work", loaded(r"C:\work"));
    assert_eq!(
        page(cx),
        None,
        "back from Home shows the folder it was opened from"
    );
    assert_eq!(at(cx), Some(p(r"C:\work")));
}

/// Mouse Back or Forward over the sidebar, where no list takes it.
fn mouse_step(cx: &mut VisualTestContext, back: bool) {
    use gpui::{Modifiers, MouseButton, MouseUpEvent, NavigationDirection, point, px};
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Navigate(if back {
            NavigationDirection::Back
        } else {
            NavigationDirection::Forward
        }),
        position: point(px(8.), px(300.)),
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    cx.run_until_parked();
}

/// #490: Home is a step of the history like a folder, in both directions: folder, Home, Desktop
/// goes back to Home, then the folder, and forward to Home before Desktop.
#[gpui::test]
fn back_and_forward_step_through_home(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\t499", r"C:\Users\me\Desktop"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t499");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t499", loaded(r"C:\t499"));
    let page = shown_page;
    let at = |cx: &mut VisualTestContext| {
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf))
    };
    let home = t!("home.title").into_owned();

    open_home(cx, false);
    open_from_home(cx, &p(r"C:\Users\me\Desktop"));
    wait_until(cx, &view, "desktop", loaded(r"C:\Users\me\Desktop"));
    assert_eq!(page(cx), None);

    mouse_step(cx, true);
    assert_eq!(page(cx).as_deref(), Some(home.as_str()), "back to Home");
    mouse_step(cx, true);
    wait_until(cx, &view, "t499 again", loaded(r"C:\t499"));
    assert_eq!(page(cx), None, "back from Home to t499");
    assert_eq!(at(cx), Some(p(r"C:\t499")));
    assert!(
        !view.update(cx, |e, _| e.can_go(true)),
        "nothing before t499"
    );

    mouse_step(cx, false);
    assert_eq!(page(cx).as_deref(), Some(home.as_str()), "forward to Home");
    mouse_step(cx, false);
    wait_until(cx, &view, "desktop again", loaded(r"C:\Users\me\Desktop"));
    assert_eq!(page(cx), None, "forward from Home to Desktop");
    assert!(!view.update(cx, |e, _| e.can_go(false)));
}

/// #490: so is the Recycle Bin. A path typed in the path bar while it shows leaves it, and Back and
/// Forward go through it.
#[gpui::test]
fn back_and_forward_step_through_the_recycle_bin(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\t499", r"C:\t010\rc2"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t499");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t499", loaded(r"C:\t499"));
    let page = shown_page;
    let at = |cx: &mut VisualTestContext| {
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf))
    };
    let bin = t!("recycle.title").into_owned();

    open_recycle(cx);
    assert_eq!(page(cx).as_deref(), Some(bin.as_str()));
    go(&view, cx, r"C:\t010\rc2");
    assert_eq!(page(cx), None, "the path bar left the Recycle Bin");

    mouse_step(cx, true);
    assert_eq!(page(cx).as_deref(), Some(bin.as_str()), "back to the bin");
    mouse_step(cx, true);
    wait_until(cx, &view, "t499 again", loaded(r"C:\t499"));
    assert_eq!(page(cx), None);
    assert_eq!(at(cx), Some(p(r"C:\t499")));

    mouse_step(cx, false);
    assert_eq!(
        page(cx).as_deref(),
        Some(bin.as_str()),
        "forward to the bin"
    );
    mouse_step(cx, false);
    wait_until(cx, &view, "rc2", loaded(r"C:\t010\rc2"));
    assert_eq!(page(cx), None);
}

/// #490: the history menu lists Home and the Recycle Bin, and a jump to one (or past one) lands
/// in the same place as stepping there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn history_menu_jumps_to_and_over_pages(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\t", r"C:\me\Desktop", r"C:\x", r"C:\y"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t", loaded(r"C:\t"));
    let home = t!("home.title").into_owned();
    open_home(cx, false);
    open_from_home(cx, &p(r"C:\me\Desktop"));
    wait_until(cx, &view, "desktop", loaded(r"C:\me\Desktop"));
    go(&view, cx, r"C:\x");
    go(&view, cx, r"C:\y");
    assert_eq!(
        open_history_menu(&ws, &view, cx, true),
        Some(vec!["x".into(), "Desktop".into(), home.clone(), "t".into()])
    );
    // Jump to Home: the folders passed over wait on the forward side.
    pick_menu_row(cx, 2);
    assert_eq!(shown_page(cx), Some(home.clone()));
    assert_eq!(
        open_history_menu(&ws, &view, cx, false),
        Some(vec!["Desktop".into(), "x".into(), "y".into()])
    );
    // On to the folder under it, then back past Home to t.
    pick_menu_row(cx, 0);
    wait_until(cx, &view, "desktop again", loaded(r"C:\me\Desktop"));
    assert_eq!(shown_page(cx), None);
    assert_eq!(
        open_history_menu(&ws, &view, cx, true),
        Some(vec![home.clone(), "t".into()])
    );
    pick_menu_row(cx, 1);
    wait_until(cx, &view, "t again", loaded(r"C:\t"));
    assert_eq!(
        open_history_menu(&ws, &view, cx, false),
        Some(vec![home, "Desktop".into(), "x".into(), "y".into()])
    );
}

/// Alt+Left or Alt+Right, as typed.
fn key_step(cx: &mut VisualTestContext, back: bool) {
    cx.simulate_keystrokes(if back { "alt-left" } else { "alt-right" });
    cx.run_until_parked();
}

/// A click on the Back or Forward button of the toolbar.
fn click_nav_button(cx: &mut VisualTestContext, back: bool) {
    use gpui::Modifiers;
    let id = if back { "back" } else { "forward" };
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// #490, with the keyboard: Alt+Left and Alt+Right go through Home both ways, also once the page
/// gave way to the folder under it (the list has the keys again).
#[gpui::test]
fn alt_left_and_right_step_through_home(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\t499", r"C:\Users\me\Desktop"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t499");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t499", loaded(r"C:\t499"));
    let page = shown_page;
    let home = t!("home.title").into_owned();
    open_home(cx, false);
    open_from_home(cx, &p(r"C:\Users\me\Desktop"));
    wait_until(cx, &view, "desktop", loaded(r"C:\Users\me\Desktop"));

    key_step(cx, true);
    assert_eq!(page(cx).as_deref(), Some(home.as_str()), "back to Home");
    key_step(cx, true);
    wait_until(cx, &view, "t499 again", loaded(r"C:\t499"));
    assert_eq!(page(cx), None);
    {
        use gpui::Focusable;
        let list = view.read_with(cx, Explorer::focus_handle);
        assert!(
            cx.update(|window, _| list.is_focused(window)),
            "the list has the keyboard again after the page gave way"
        );
    }
    key_step(cx, false);
    assert_eq!(page(cx).as_deref(), Some(home.as_str()), "forward to Home");
    key_step(cx, false);
    wait_until(cx, &view, "desktop again", loaded(r"C:\Users\me\Desktop"));
    assert_eq!(page(cx), None);
}

/// #490, with the keyboard, through the Recycle Bin.
#[gpui::test]
fn alt_left_and_right_step_through_the_recycle_bin(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\t499", r"C:\t010\rc2"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t499");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t499", loaded(r"C:\t499"));
    let page = shown_page;
    let bin = t!("recycle.title").into_owned();
    open_recycle(cx);
    go(&view, cx, r"C:\t010\rc2");

    key_step(cx, true);
    assert_eq!(page(cx).as_deref(), Some(bin.as_str()), "back to the bin");
    key_step(cx, true);
    wait_until(cx, &view, "t499 again", loaded(r"C:\t499"));
    assert_eq!(page(cx), None);
    key_step(cx, false);
    assert_eq!(
        page(cx).as_deref(),
        Some(bin.as_str()),
        "forward to the bin"
    );
    key_step(cx, false);
    wait_until(cx, &view, "rc2", loaded(r"C:\t010\rc2"));
    assert_eq!(page(cx), None);
}

/// #490, with the toolbar buttons: the same steps as the mouse and the keys.
#[gpui::test]
fn toolbar_back_and_forward_step_through_home(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\t499", r"C:\Users\me\Desktop"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t499");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t499", loaded(r"C:\t499"));
    let page = shown_page;
    let home = t!("home.title").into_owned();
    open_home(cx, false);
    open_from_home(cx, &p(r"C:\Users\me\Desktop"));
    wait_until(cx, &view, "desktop", loaded(r"C:\Users\me\Desktop"));

    click_nav_button(cx, true);
    assert_eq!(page(cx).as_deref(), Some(home.as_str()), "back to Home");
    click_nav_button(cx, true);
    wait_until(cx, &view, "t499 again", loaded(r"C:\t499"));
    assert_eq!(page(cx), None);
    click_nav_button(cx, false);
    assert_eq!(page(cx).as_deref(), Some(home.as_str()), "forward to Home");
    click_nav_button(cx, false);
    wait_until(cx, &view, "desktop again", loaded(r"C:\Users\me\Desktop"));
    assert_eq!(page(cx), None);
}

/// #490: closing Home (its button, Esc, Settings) over the folder it was opened from is a step
/// back: Forward opens it again, and Back from there is the folder.
#[gpui::test]
fn closing_a_page_onto_the_folder_it_came_from_is_back(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    go(&view, cx, r"C:\b");
    let home = t!("home.title").into_owned();
    let page = shown_page;

    open_home(cx, false);
    // Home's Back button: with the folder behind it, a step back.
    click_nav_button(cx, true);
    settle(cx);
    assert_eq!(page(cx), None);
    assert!(
        view.update(cx, |e, _| e.can_go(true)),
        "a is still behind b"
    );
    assert!(view.update(cx, |e, _| e.can_go(false)), "Home is ahead");

    click_nav_button(cx, false);
    assert_eq!(
        page(cx).as_deref(),
        Some(home.as_str()),
        "forward reopens Home"
    );
    mouse_step(cx, true);
    assert_eq!(page(cx), None);
    assert_eq!(
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf)),
        Some(p(r"C:\b"))
    );
}

/// #490: Back or Forward on a pane that isn't the active one, onto a page, makes it the active
/// pane and shows the page there.
#[gpui::test]
fn back_to_a_page_from_the_other_side_of_a_split_shows_it_there(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    let (left, right) = split_to(&ws, cx, r"C:\b");
    let active = |cx: &mut VisualTestContext| ws.update(cx, |ws, _| ws.active_view().entity_id());

    // Home over the left side, then a folder from it: the left side's history has Home.
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    open_home(cx, false);
    open_from_home(cx, &p(r"C:\c"));
    wait_until(cx, &left, "c", loaded(r"C:\c"));
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    assert_eq!(active(cx), right.entity_id());

    cx.update(|window, cx| {
        left.update(cx, |e, cx| e.go_back(&crate::explorer::GoBack, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(active(cx), left.entity_id(), "the left side came forward");
    // The split tab is named after both sides ("Home | b"): the left one shows Home.
    let names = tab_names(cx);
    assert_eq!(
        names.first().and_then(|n| n.split(" | ").next()),
        Some(&*t!("home.title")),
        "{names:?}"
    );
}

/// Home opened in one side of a split tab takes only that side: the folder in the other side is
/// still drawn beside it (#1031). It used to cover the whole tab.
#[gpui::test]
fn home_in_a_split_tab_takes_only_its_side(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    cx.simulate_resize(gpui::size(gpui::px(1700.), gpui::px(900.)));
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    let (left, right) = split_to(&ws, cx, r"C:\b");
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();

    open_home(cx, false);
    cx.run_until_parked();
    // The split tab is named after both sides ("Home | b"): the left one shows Home.
    let names = tab_names(cx);
    assert_eq!(
        names.first().and_then(|n| n.split(" | ").next()),
        Some(&*t!("home.title")),
        "{names:?}"
    );
    let list = cx
        .debug_bounds("file-list")
        .expect("the right side's folder is drawn");
    assert!(
        list.origin.x > gpui::px(850.),
        "the folder drawn is the right side's: {list:?}"
    );

    // Home from the other side opens there too: the Home the left side shows is in this tab
    // already, so going to it did nothing (#1031).
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    open_home(cx, false);
    cx.run_until_parked();
    let home = t!("home.title").into_owned();
    assert_eq!(
        tab_names(cx).first().cloned(),
        Some(format!("{home} | {home}")),
        "both sides show Home"
    );
}

/// #490: Home where the tab starts has nothing before it, so Back stops there.
#[gpui::test]
fn back_stops_at_home_where_the_tab_starts(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\t", r"C:\me\Desktop"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t", loaded(r"C:\t"));
    start_on_home(&ws, cx);
    assert!(!view.update(cx, |e, _| e.can_go(true)));
    mouse_step(cx, true);
    assert_eq!(shown_page(cx), Some(t!("home.title").into_owned()));
    assert_eq!(
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf)),
        Some(p(r"C:\t"))
    );
}

/// Tab A goes a → b; a new tab B opens at c and goes to d. Returns the two list views.
fn two_tabs_with_history(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (Entity<Explorer>, Entity<Explorer>) {
    let a = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &a, "a", loaded(r"C:\a"));
    a.update(cx, |e, cx| e.navigate(p(r"C:\b"), NavKind::New, cx));
    wait_until(cx, &a, "b", loaded(r"C:\b"));
    open_tabs(ws, cx, &[r"C:\c"]);
    let b = ws.update(cx, |ws, _| ws.active_view().clone());
    b.update(cx, |e, cx| e.navigate(p(r"C:\d"), NavKind::New, cx));
    wait_until(cx, &b, "d", loaded(r"C:\d"));
    cx.run_until_parked();
    (a, b)
}

fn four_folders() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c", r"C:\d"] {
        fs.insert_many(dir, 1);
    }
    fs
}

#[gpui::test]
fn back_crosses_tabs_in_the_order_you_went_and_forward_retraces_it(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, four_folders(), r"C:\a");
    let (a, b) = two_tabs_with_history(&ws, cx);
    let step = |cx: &mut VisualTestContext, keys: &str| {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    };

    step(cx, "alt-left");
    wait_until(cx, &b, "B back to c", loaded(r"C:\c"));
    assert_eq!(active(&ws, cx), 1, "still in tab B");
    // B is at its first folder: back returns to tab A as it was left.
    step(cx, "alt-left");
    assert_eq!(active(&ws, cx), 0);
    assert_eq!(
        a.update(cx, |e, _| e.current_path().map(Path::to_path_buf)),
        Some(p(r"C:\b"))
    );
    step(cx, "alt-left");
    wait_until(cx, &a, "A back to a", loaded(r"C:\a"));

    step(cx, "alt-right");
    wait_until(cx, &a, "A forward to b", loaded(r"C:\b"));
    step(cx, "alt-right");
    assert_eq!(active(&ws, cx), 1, "forward goes back into tab B");
    step(cx, "alt-right");
    wait_until(cx, &b, "B forward to d", loaded(r"C:\d"));
}

#[gpui::test]
fn within_the_current_tab_back_stays_in_the_tab(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, four_folders(), r"C:\a");
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.nav_scope = crate::settings::NavScope::WithinTab, cx);
        });
    });
    let (_, b) = two_tabs_with_history(&ws, cx);
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &b, "B back to c", loaded(r"C:\c"));
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 1, "nothing left in this tab: stays");
    assert_eq!(
        b.update(cx, |e, _| e.current_path().map(Path::to_path_buf)),
        Some(p(r"C:\c"))
    );
}

/// Folder keys on Home (#77): Home yields to the folder under it, in the same tab, and the key
/// acts there.
#[gpui::test]
fn folder_keys_work_on_home(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    fs.insert_many(r"C:\t\sub", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t\sub");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t\sub"));
    let home = Some(t!("home.title").into_owned());
    let open_home = |cx: &mut VisualTestContext| {
        super::open_home(cx, false);
        assert_eq!(shown_page(cx), home);
    };

    open_home(cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None);
    assert_eq!(
        ws.update(cx, |ws, _| ws.tab_views().count()),
        1,
        "the tab stays"
    );
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
    assert!(super::search::in_search_box(cx));

    // Nothing is above Home, so Up stays there, as its button is off (#878).
    cx.simulate_keystrokes("escape");
    open_home(cx);
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    assert_eq!(shown_page(cx), home);
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None);

    // The other pages over a tab do the same. Settings opens in a tab of its own: Ctrl+K closes
    // that tab and searches from the folder tab it was opened from.
    cx.simulate_keystrokes("escape");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    assert!(shown_page(cx).is_some());
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None);
    assert_eq!(
        ws.update(cx, |ws, _| ws.tab_views().count()),
        1,
        "no stray tab"
    );
    let shown = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_eq!(shown.entity_id(), view.entity_id());
    shown.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
}

/// Enter on a folder found from the search box opens it with the cursor in the list, as a click
/// does, not in the search box with its options open (#76).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_on_a_found_folder_moves_to_the_list(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("needle"), file("other.txt", 1)]);
    fs.insert_many(r"C:\t\needle", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("needle");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "open", loaded(r"C:\t\needle"));
    assert!(!super::search::in_search_box(cx));
}

/// #98: Home (or Settings) over a folder is where the user is, so the sidebar doesn't also mark
/// the folder under it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_page_over_a_folder_does_not_mark_the_folder_in_the_sidebar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\Users\me\Downloads", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\Users\me\Downloads");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "downloads", loaded(r"C:\Users\me\Downloads"));
    // Downloads is a favorite tile, the sidebar row that marks it.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.favorites = Some(vec![p(r"C:\Users\me\Downloads")]),
                cx,
            );
        });
    });
    screen::connect(cx);
    // The rows the sidebar marks as the current folder ("selected" for a screen reader).
    let here = |cx: &mut VisualTestContext| -> Vec<String> {
        screen::Screen::read(cx)
            .with_role("TreeItem")
            .filter(|n| n.selected() == Some(true))
            .map(|n| n.label().to_owned())
            .collect()
    };
    let downloads = vec!["Downloads".to_owned()];
    let none: Vec<String> = Vec::new();
    assert_eq!(here(cx), downloads);

    open_home(cx, false);
    assert_eq!(here(cx), none, "Home covers Downloads");
    cx.dispatch_action(crate::workspace::OpenSettings);
    assert_eq!(here(cx), none, "Settings covers Downloads");
    close_settings(cx);
    let home = t!("home.title").into_owned();
    assert_eq!(shown_page(cx), Some(home));
    assert_eq!(here(cx), none, "back on Home");
    // Back from Home: the folder it was opened over.
    click_nav_button(cx, true);
    assert_eq!(shown_page(cx), None);
    assert_eq!(
        here(cx),
        downloads,
        "the folder is marked again once nothing covers it"
    );

    // Clicking the folder under a page in the sidebar shows it: the page gives way, the tab
    // stays.
    for settings in [false, true] {
        if settings {
            cx.dispatch_action(crate::workspace::OpenSettings);
        } else {
            open_home(cx, false);
        }
        assert!(shown_page(cx).is_some());
        let tabs = tab_names(cx);
        click_drawn(cx, "tile Downloads");
        wait_until(
            cx,
            &view,
            "downloads again",
            loaded(r"C:\Users\me\Downloads"),
        );
        assert_eq!(shown_page(cx), None);
        assert_eq!(here(cx), downloads);
        assert_eq!(tab_names(cx).len(), tabs.len(), "the tab stays");
    }
}

/// A page that opened its own tab (Settings) closes back to the tab it was opened from, not to
/// whichever tab is next to it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn closing_a_page_tab_returns_to_the_tab_it_came_from(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));

    // Settings opens at the end, after b.
    cx.dispatch_action(crate::workspace::OpenSettings);
    assert_eq!(active(&ws, cx), 2);
    close_settings(cx);
    assert_eq!(active(&ws, cx), 0, "back on a, not b");
    assert_eq!(tab_names(cx).len(), 2);

    // The tab it came from was closed meanwhile: the next tab shows, as before.
    cx.dispatch_action(crate::workspace::OpenSettings);
    ws.update_in(cx, |ws, window, cx| ws.close_tab(0, window, cx));
    let settings_tab = active(&ws, cx);
    close_settings(cx);
    assert_eq!(tab_names(cx), ["b"]);
    assert_eq!(active(&ws, cx), 0, "settings was tab {settings_tab}");
}

/// #116: a window opened with no path after the settings were already read (a resident Arke, or
/// the read finishing before the window listens for it) still goes where Startup says, without
/// waiting for some later settings change to notice.
#[gpui::test]
fn a_new_window_follows_startup_when_settings_are_already_read(cx: &mut TestAppContext) {
    use crate::settings::{SettingsStore, StartLocation};
    let fs = FakeFs::new();
    for dir in [r"C:\Users\me", r"C:\last", r"C:\mine"] {
        fs.insert_many(dir, 1);
    }
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(crate::commands::bind_defaults);
    let home = t!("home.title").into_owned();
    for (start, expect_page, expect_folder) in [
        (StartLocation::HomePage, Some(home.clone()), r"C:\Users\me"),
        (StartLocation::LastFolder, None, r"C:\last"),
        // A folder of the user's choice (#1841).
        (StartLocation::Folder, None, r"C:\mine"),
        // Last tabs, with other windows open: Home, not the tabs again or the profile (#178).
        (StartLocation::LastSession, Some(home), r"C:\Users\me"),
    ] {
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |s, cx| {
                s.settings.start_location = start;
                s.settings.start_folder = Some(p(r"C:\mine"));
                s.last_session_folder = Some(p(r"C:\last"));
                s.mark_loaded(cx);
            });
        });
        let services = Services {
            fs: Arc::clone(&fs) as Arc<dyn arke_core::fs::Fs>,
            shell: Arc::new(FakeShell::default()),
            remotes: crate::remote_shell::test_remotes(),
        };
        let (ws, vcx) = cx.add_window_view(move |window, cx| {
            Workspace::new(
                services,
                p(r"C:\Users\me"),
                true,
                None,
                None,
                Instant::now(),
                window,
                cx,
            )
        });
        vcx.run_until_parked();
        let view = ws.update(vcx, |ws, _| ws.active_view().clone());
        wait_until(vcx, &view, expect_folder, loaded(expect_folder));
        assert_eq!(shown_page(vcx), expect_page, "{start:?}");
    }
}

/// Ctrl+B collapses the sidebar to a column of icons and back (#91); the setting keeps it.
#[gpui::test]
fn ctrl_b_collapses_the_sidebar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    assert!(cx.debug_bounds("sidebar-rail").is_none());

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(settings(cx).sidebar_collapsed);
    assert_eq!(crate::theme::sidebar_width(), crate::theme::rail_w());
    assert!(
        cx.debug_bounds("sidebar-rail").is_some(),
        "the column of icons shows"
    );

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(!settings(cx).sidebar_collapsed);
    assert_eq!(
        crate::theme::sidebar_width(),
        crate::theme::sidebar_full_width()
    );
    assert!(cx.debug_bounds("sidebar-rail").is_none());
}

/// Ctrl+B gives the sidebar's column its new width at once, so the panes are laid out once, at
/// their new size, and nothing waits on the motion. Collapsing, the full sidebar goes at once,
/// leaving no ghost over the column and the content (#1046); expanding, it slides out from the
/// column, already drawn where it takes clicks.
#[gpui::test]
fn ctrl_b_slides_the_sidebar(cx: &mut TestAppContext) {
    crate::motion::force_for_test(true);
    let fs = FakeFs::new();
    fs.insert_many(r"C:", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:"));
    let width = |cx: &mut VisualTestContext| cx.debug_bounds("sidebar-column").unwrap().size.width;
    let expanded =
        |cx: &mut VisualTestContext| ws.update(cx, |ws, cx| ws.sidebar().read(cx).expand_serial());

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(settings(cx).sidebar_collapsed);
    assert_eq!(width(cx), crate::theme::rail_w(), "the new width at once");
    assert!(cx.debug_bounds("sidebar-rail").is_some());
    assert!(
        cx.debug_bounds("sidebar-leaving").is_none(),
        "gone at once, no ghost over the content"
    );

    let before = expanded(cx);
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(!settings(cx).sidebar_collapsed);
    assert_eq!(
        width(cx),
        crate::theme::sidebar_full_width(),
        "the new width at once"
    );
    assert!(cx.debug_bounds("sidebar-rail").is_none());
    assert!(
        cx.debug_bounds("sidebar-edge").is_some(),
        "resizable right away"
    );
    assert_ne!(expanded(cx), before, "expanding slides it out");
    crate::motion::force_for_test(false);
}

/// #122: collapsed, the column also has the pinned folders, the Recycle Bin, the Shelf and the
/// drives (as their letters).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_collapsed_sidebar_has_pins_and_drives(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\work", 1);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(crate::shell::Place {
        label: "Local Disk (C:)".into(),
        path: p(r"C:\"),
        kind: crate::shell::PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    change(cx, |st| {
        st.pinned = vec![p(r"C:\work")];
        st.recycle_pinned = true;
        st.sidebar_collapsed = true;
    });
    // debug_bounds takes static names.
    let wanted: Vec<&'static str> = [
        "rail work".to_owned(),
        format!("rail {}", t!("recycle.title")),
        format!("rail {}", t!("shelf.title")),
        "rail Local Disk (C:)".to_owned(),
    ]
    .into_iter()
    .map(|s| &*Box::leak(s.into_boxed_str()))
    .collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    while wanted.iter().any(|s| cx.debug_bounds(s).is_none()) {
        assert!(Instant::now() < deadline, "missing in the rail");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    // The pinned folder opens here.
    let at = cx.debug_bounds("rail work").unwrap().center();
    cx.simulate_click(at, gpui::Modifiers::none());
    wait_until(cx, &view, "work", loaded(r"C:\work"));

    // #323: the hidden sections leave the column too. Home takes its button, Favorites the
    // tiles and the pinned folders (#463), This PC the drives; the Shelf and the Recycle Bin,
    // sections of their own (#1026), stay.
    let [_, bin, kept_shelf, letter] = wanted[..] else {
        unreachable!()
    };
    let home: &'static str = Box::leak(format!("rail {}", t!("home.title")).into_boxed_str());
    change(cx, |st| {
        st.favorites = Some(vec![p(r"C:\a")]);
        st.pinned = vec![p(r"C:\kept")];
    });
    let pin = "rail kept";
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let tile = "rail a";
    assert!(cx.debug_bounds(home).is_some(), "home in the rail");
    assert!(cx.debug_bounds(tile).is_some(), "the tile in the rail");
    change(cx, |st| {
        use crate::settings::SidebarSection as S;
        st.hidden_sections = vec![S::Home, S::Favorites, S::ThisPc];
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    for gone in [home, tile, pin, letter] {
        assert!(cx.debug_bounds(gone).is_none(), "{gone} is hidden");
    }
    assert!(cx.debug_bounds(kept_shelf).is_some(), "the Shelf stays");
    assert!(cx.debug_bounds(bin).is_some(), "the Recycle Bin stays");

    change(cx, |st| {
        st.hidden_sections = vec![crate::settings::SidebarSection::Home];
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds(home).is_none());
    for shown in [tile, pin, bin, letter, kept_shelf] {
        assert!(cx.debug_bounds(shown).is_some(), "{shown} is back");
    }
}

/// #122: resting the pointer on the collapsed column opens the full sidebar over the content; it
/// closes once the pointer moves past it, and a pass straight across opens nothing. Kept to the
/// window's left edge (#1154), resting on the buttons opens nothing; that isn't what turning it on
/// gives (#1533).
#[gpui::test]
fn the_collapsed_sidebar_opens_while_the_pointer_rests_on_it(cx: &mut TestAppContext) {
    use crate::settings::PeekAt;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    // Off unless turned on.
    change(cx, |st| st.sidebar_collapsed = true);
    assert!(!settings(cx).sidebar_peek, "off by default");
    change(cx, |st| st.sidebar_peek = true);
    let peek =
        |cx: &mut VisualTestContext| ws.update(cx, |ws, cx| ws.sidebar().read(cx).peek_open());
    let rail = cx.debug_bounds("sidebar-rail").unwrap().center();
    // The window's left edge, at the column's middle.
    let edge = gpui::point(gpui::px(2.), rail.y);
    let content = gpui::point(crate::theme::sidebar_full_width() + gpui::px(200.), rail.y);
    let none = gpui::Modifiers::none();

    // On, as a settings file from before says it too: anywhere on the column.
    assert_eq!(settings(cx).peek_at(), PeekAt::Column);
    cx.simulate_mouse_move(rail, None, none);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(peek(cx), "rested on the buttons");
    cx.simulate_mouse_move(content, None, none);
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert!(!peek(cx));

    // Only at the edge: resting on the buttons, on the way to one, opens nothing (#1154).
    change(cx, |st| st.set_peek_at(PeekAt::Edge));
    cx.simulate_mouse_move(rail, None, none);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(!peek(cx), "rested on the buttons, not at the edge");
    // Off the edge again before the moment is up: nothing either.
    cx.simulate_mouse_move(edge, None, none);
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.simulate_mouse_move(rail, None, none);
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(!peek(cx), "left the edge for the buttons");

    // Crossing the edge without resting opens nothing.
    cx.simulate_mouse_move(edge, None, none);
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.simulate_mouse_move(content, None, none);
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(!peek(cx));

    // Moving along it keeps it from opening: the rest starts over with each move.
    cx.simulate_mouse_move(edge, None, none);
    for step in 1..=4 {
        cx.executor().advance_clock(Duration::from_millis(150));
        let nudge = gpui::point(gpui::px(0.), gpui::px(step as f32));
        cx.simulate_mouse_move(edge + nudge, None, none);
    }
    cx.run_until_parked();
    assert!(!peek(cx), "never still long enough");
    // A click is a pick, not a rest.
    cx.simulate_mouse_down(edge, gpui::MouseButton::Left, none);
    cx.simulate_mouse_up(edge, gpui::MouseButton::Left, none);
    cx.executor().advance_clock(Duration::from_millis(700));
    cx.run_until_parked();
    assert!(!peek(cx), "clicked, not rested");

    // Resting at the edge, still, opens it over the content.
    cx.simulate_mouse_move(edge + gpui::point(gpui::px(0.), gpui::px(8.)), None, none);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(peek(cx));
    assert!(cx.debug_bounds("sidebar-peek").is_some());
    assert!(settings(cx).sidebar_collapsed, "only shown, not expanded");

    // Moving within it keeps it; leaving closes it.
    cx.simulate_mouse_move(
        gpui::point(crate::theme::sidebar_full_width() - gpui::px(20.), rail.y),
        None,
        none,
    );
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert!(peek(cx));
    // Out and straight back over it: stays open.
    cx.simulate_mouse_move(content, None, none);
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.simulate_mouse_move(
        gpui::point(crate::theme::sidebar_full_width() - gpui::px(20.), rail.y),
        None,
        none,
    );
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert!(peek(cx), "came back before it closed");
    cx.simulate_mouse_move(content, None, none);
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert!(!peek(cx));
    assert!(cx.debug_bounds("sidebar-peek").is_none());

    // Off: resting does nothing. Turned on again from the column's menu, it is where it was.
    change(cx, |st| st.set_peek_at(PeekAt::Off));
    let mut again = settings(cx);
    again.sidebar_peek = true;
    assert_eq!(again.peek_at(), PeekAt::Edge);
    cx.simulate_mouse_move(edge, None, none);
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert!(!peek(cx));
}

/// #841: the pointer leaving the window (to the left, with no move over the content) closes the
/// sidebar opened over the collapsed one, after the same moment as moving past its edge; coming
/// back in before then keeps it.
#[gpui::test]
fn the_open_collapsed_sidebar_closes_when_the_pointer_leaves_the_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    change(cx, |st| {
        st.sidebar_collapsed = true;
        st.sidebar_peek = true;
    });
    let peek =
        |cx: &mut VisualTestContext| ws.update(cx, |ws, cx| ws.sidebar().read(cx).peek_open());
    let rail = cx.debug_bounds("sidebar-rail").unwrap().center();
    let none = gpui::Modifiers::none();
    let leave = |cx: &mut VisualTestContext| {
        cx.simulate_event(gpui::MouseExitEvent {
            position: gpui::point(gpui::px(0.), rail.y),
            ..Default::default()
        });
    };

    cx.simulate_mouse_move(rail, None, none);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(peek(cx));

    // Out to the left, and back in before it closed: stays.
    leave(cx);
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.simulate_mouse_move(rail, None, none);
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert!(peek(cx), "came back before it closed");

    // Out and gone: it closes.
    leave(cx);
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert!(!peek(cx), "the pointer left the window");
    assert!(cx.debug_bounds("sidebar-peek").is_none());
}

/// A tab in the background keeps following its folder (its watcher sleeps until a change instead
/// of polling): switching back shows what changed meanwhile, without a relist.
#[gpui::test]
fn background_tab_is_current_when_switched_back(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 2);
    fs.insert_many(r"C:\b", 1);
    let (ws, cx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    assert_eq!(active(&ws, cx), 1);
    let a = Path::new(r"C:\a");
    wait_watcher(&fs, a);
    let reads = fs.read_dir_calls();
    fs.add_file(a, "while-away.txt", 1);
    fs.remove(a, "file_000000.txt");
    fs.emit_changed(a, &["while-away.txt", "file_000000.txt"]);
    wait_until(cx, &first, "background tab updated", |v| {
        names(v) == ["file_000001.txt", "while-away.txt"]
    });
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 0);
    assert_eq!(
        first.update(cx, |v, _| names(v)),
        ["file_000001.txt", "while-away.txt"]
    );
    assert_eq!(fs.read_dir_calls(), reads, "no relist needed");
}

/// A sidebar with eight drives and `tabs` tabs, in a window `height` tall.
fn sidebar_with_tabs(
    cx: &mut TestAppContext,
    tabs: usize,
    height: f32,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let paths: Vec<String> = (0..tabs).map(|i| format!(r"C:\t{i}")).collect();
    for path in &paths {
        fs.insert_many(path, 1);
    }
    let shell = Arc::new(FakeShell::default());
    shell
        .extra_places
        .lock()
        .extend((b'D'..=b'K').map(|letter| crate::shell::Place {
            label: format!("Disk ({}:)", letter as char),
            path: PathBuf::from(format!(r"{}:\", letter as char)),
            kind: crate::shell::PlaceKind::Drive {
                remote: false,
                space: None,
            },
        }));
    let (ws, cx) = setup_workspace_with(cx, fs, shell, &paths[0]);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&paths[0]));
    let rest: Vec<&str> = paths[1..].iter().map(String::as_str).collect();
    open_tabs(&ws, cx, &rest);
    // The first tab active, so the list starts at the top (the active tab is scrolled to).
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(height)));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    (ws, cx)
}

/// Shown in the vertical tab list: tab `ix` is drawn and its bottom inside the list.
fn tab_shown(cx: &mut VisualTestContext, ix: usize) -> bool {
    let id: &'static str = Box::leak(format!("tab-{ix}").into_boxed_str());
    let list = cx.debug_bounds("sidebar-tabs-frame").unwrap();
    cx.debug_bounds(id)
        .is_some_and(|b| b.top() >= list.top() && b.bottom() <= list.bottom() + gpui::px(1.))
}

/// Many tabs don't squeeze the places (This PC, drives) above them: the tab list gives way
/// first and scrolls.
#[gpui::test]
fn many_tabs_leave_the_places_alone(cx: &mut TestAppContext) {
    let (ws, cx) = sidebar_with_tabs(cx, 20, 1000.);
    // Less than a pixel: rounding, not squeezed.
    assert!(ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_overflow()) < gpui::px(1.));
    assert!(tab_shown(cx, 0) && tab_shown(cx, 2), "the first tabs show");
    assert!(!tab_shown(cx, 19), "the rest scroll");
}

/// A short window: the tabs give way first, down to a stack of them with the active one on top
/// (#318), so the places keep as much of their room as they can.
#[gpui::test]
fn a_short_window_stacks_the_tabs_before_the_places_shrink(cx: &mut TestAppContext) {
    let (ws, cx) = sidebar_with_tabs(cx, 20, 520.);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("tab-stack").is_some(),
        "the tabs are stacked"
    );
    let active = ws.update(cx, |ws, _| ws.active);
    let card: &'static str = Box::leak(format!("tab-{active}").into_boxed_str());
    assert!(cx.debug_bounds(card).is_some(), "the active tab is on top");
    let stack = cx.debug_bounds("tab-stack").unwrap().size.height;
    let three = (crate::theme::h_row_side() + crate::theme::s_2()) * 3.;
    assert!(
        stack < three,
        "less room than the three tabs once kept: {stack:?} < {three:?}"
    );
}

/// Few tabs: nothing scrolls and nothing is cut.
#[gpui::test]
fn few_tabs_and_room_to_spare_scroll_nothing(cx: &mut TestAppContext) {
    let (ws, cx) = sidebar_with_tabs(cx, 3, 1000.);
    // Less than a pixel: rounding, not squeezed.
    assert!(ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_overflow()) < gpui::px(1.));
    for ix in 0..3 {
        assert!(tab_shown(cx, ix), "tab {ix} shows");
    }
}

/// #1631: while the tabs scroll, the empty strip under them takes no room, so it doesn't cut the
/// last row; with room to spare it keeps its least height as before.
#[gpui::test]
fn the_strip_under_the_tabs_is_there_only_while_they_all_fit(cx: &mut TestAppContext) {
    let (_ws, cx) = sidebar_with_tabs(cx, 20, 1000.);
    let list = cx.debug_bounds("sidebar-tabs-frame").unwrap();
    let end = cx.debug_bounds("tab-list-end").unwrap();
    assert!(!tab_shown(cx, 19), "the tabs scroll");
    assert!(end.size.height < gpui::px(0.5), "no strip: {end:?}");
    // Only the sidebar's own gap between its parts is left between them.
    let gap = end.top() - list.bottom();
    assert!(
        gap >= gpui::px(0.) && gap < crate::theme::s_2() + gpui::px(0.5),
        "the list reaches the bottom: {list:?} then {end:?}"
    );
}

/// #1631: few tabs, room to spare: the strip stays, at least as tall as it always was.
#[gpui::test]
fn the_strip_under_few_tabs_keeps_its_least_height(cx: &mut TestAppContext) {
    let (_ws, cx) = sidebar_with_tabs(cx, 3, 1000.);
    let end = cx.debug_bounds("tab-list-end").unwrap();
    assert!(
        end.size.height >= crate::theme::s_32() - gpui::px(0.5),
        "{end:?}"
    );
}

/// A folder whose name alone is wider than the path bar (a narrow, not maximized window):
/// the name truncates inside the bar instead of running over the title bar next to it, with
/// tabs on the left or on top.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_very_long_folder_name_stays_inside_the_path_bar(cx: &mut TestAppContext) {
    let long = format!(
        r"C:\top1\{}",
        // Wide characters too (written escaped: no UI text in source).
        "[ABC-41][2015] Vol.41 \u{5929}\u{4f7f}\u{3068}\u{60aa}\u{9b54} a very long folder name "
            .repeat(4)
    );
    let fs = FakeFs::new();
    fs.insert_many(&long, 1);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), &long);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&long));
    for horizontal in [false, true] {
        if horizontal {
            cx.update(|_, cx| {
                crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(
                        |st| st.tab_layout = crate::settings::TabLayout::Horizontal,
                        cx,
                    );
                });
            });
        }
        cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(600.)));
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        let bar = cx.debug_bounds("path-bar").expect("path bar drawn");
        let current = cx.debug_bounds("crumb-2").expect("current folder drawn");
        assert!(
            current.right() <= bar.right() + gpui::px(0.5),
            "horizontal tabs {horizontal}: current folder ends at {:?}, past the bar at {:?}",
            current.right(),
            bar.right()
        );
        assert!(
            bar.right() <= gpui::px(900.),
            "horizontal tabs {horizontal}: the bar stays in the window"
        );
    }
}

/// Opens the back (or forward) button's menu with a right click on the button, and reads its
/// folders: the rows that move the navigation group, under them (R-6), are left out, and a menu
/// with no folder reads as none. The buttons list the active pane's history: `view` must be that
/// pane.
fn open_history_menu(
    ws: &Entity<Workspace>,
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    back: bool,
) -> Option<Vec<String>> {
    let active = ws.update(cx, |ws, _| ws.active_view().entity_id());
    assert_eq!(
        view.entity_id(),
        active,
        "the buttons' menu is the active pane's"
    );
    let button = if back { "back" } else { "forward" };
    side_menus::right_click(cx, button);
    // A menu still open from before may take the press to close.
    if ws.update(cx, |ws, _| ws.menu_labels()).is_none() {
        side_menus::right_click(cx, button);
    }
    let moves = [
        t!("layout.to_pane_bar"),
        t!("layout.to_sidebar"),
        t!("layout.hide_item", name = t!("layout.back")),
        t!("layout.hide_item", name = t!("layout.forward")),
    ];
    let folders: Vec<String> = ws
        .update(cx, |ws, _| ws.menu_labels())?
        .into_iter()
        .filter(|label| !moves.iter().any(|m| m == label))
        .collect();
    (!folders.is_empty()).then_some(folders)
}

/// R-6 (#707): the back and forward buttons' menu ends with moving the navigation group, apart
/// from the folders, even with no folder to list; picked, the group goes to the panes' bars.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_history_menu_moves_the_navigation_group(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in ["a", "b"] {
        fs.insert_many(format!(r"C:\{dir}"), 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    let to_pane = t!("layout.to_pane_bar").into_owned();
    side_menus::right_click(cx, "forward");
    assert_eq!(
        side_menus::drawn(cx),
        Some(vec![
            to_pane.clone(),
            "-".to_owned(),
            t!("layout.hide_item", name = t!("layout.forward")).into_owned()
        ]),
        "nothing ahead: only the move and Hide (#948)"
    );
    view.update(cx, |e, cx| e.navigate(p(r"C:\b"), NavKind::New, cx));
    wait_until(cx, &view, "b", loaded(r"C:\b"));
    side_menus::right_click(cx, "back");
    if ws.update(cx, |ws, _| ws.menu_labels()).is_none() {
        side_menus::right_click(cx, "back");
    }
    let rows = side_menus::drawn(cx).unwrap_or_default();
    assert_eq!(rows[..3], ["a".to_owned(), "-".to_owned(), to_pane.clone()]);
    side_menus::pick(cx, &to_pane);
    let place = cx.update(|_, cx| {
        crate::layout::nav_item_place(
            crate::layout::Item::Back,
            &crate::settings::SettingsStore::global(cx).read(cx).settings,
        )
    });
    assert_eq!(place, crate::settings::NavPlace::PaneBar);
}

fn pick_menu_row(cx: &mut VisualTestContext, ix: usize) {
    side_menus::pick_row(cx, ix);
}

/// #152: right click on Back lists the folders behind, nearest first; choosing one goes there at
/// once and Forward then lists the ones passed over, like repeated Back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn history_menu_jumps_back_and_keeps_forward_consistent(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in ["a", "b", "c", "d", "e"] {
        fs.insert_many(format!(r"C:\{dir}"), 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    for dir in ["b", "c", "d", "e"] {
        let path = format!(r"C:\{dir}");
        view.update(cx, |e, cx| e.navigate(p(&path), NavKind::New, cx));
        wait_until(cx, &view, &path, loaded(&path));
    }
    let at = |cx: &mut VisualTestContext| {
        view.update(cx, |e, _| e.current_path().map(Path::to_path_buf))
    };

    assert_eq!(
        open_history_menu(&ws, &view, cx, true),
        Some(vec!["d".into(), "c".into(), "b".into(), "a".into()])
    );
    assert_eq!(open_history_menu(&ws, &view, cx, false), None);

    // Third entry: b, in one step.
    assert_eq!(
        open_history_menu(&ws, &view, cx, true).map(|m| m[2].clone()),
        Some("b".into())
    );
    pick_menu_row(cx, 2);
    wait_until(cx, &view, "b", loaded(r"C:\b"));
    assert_eq!(at(cx), Some(p(r"C:\b")));
    assert_eq!(
        ws.update(cx, |ws, _| ws.menu_labels()),
        None,
        "choosing closes the menu"
    );
    assert_eq!(
        open_history_menu(&ws, &view, cx, true),
        Some(vec!["a".into()])
    );
    assert_eq!(
        open_history_menu(&ws, &view, cx, false),
        Some(vec!["c".into(), "d".into(), "e".into()]),
        "the folders passed over wait on the forward side"
    );

    // Back and Forward carry on from there (the timeline agrees).
    ws.update_in(cx, |ws, window, cx| ws.go_in_history(true, window, cx));
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    ws.update_in(cx, |ws, window, cx| ws.go_in_history(false, window, cx));
    wait_until(cx, &view, "b again", loaded(r"C:\b"));
    ws.update_in(cx, |ws, window, cx| ws.go_in_history(false, window, cx));
    wait_until(cx, &view, "c", loaded(r"C:\c"));

    // Forward menu: jump to the last entry.
    assert_eq!(
        open_history_menu(&ws, &view, cx, false),
        Some(vec!["d".into(), "e".into()])
    );
    pick_menu_row(cx, 1);
    wait_until(cx, &view, "e", loaded(r"C:\e"));
    assert_eq!(
        open_history_menu(&ws, &view, cx, true),
        Some(vec!["d".into(), "c".into(), "b".into(), "a".into()])
    );
    assert_eq!(open_history_menu(&ws, &view, cx, false), None);
    ws.update_in(cx, |ws, window, cx| ws.go_in_history(true, window, cx));
    wait_until(cx, &view, "d", loaded(r"C:\d"));
}

/// #152: nothing to list, no menu; and a long history lists only the nearest 15.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn history_menu_is_empty_without_history_and_capped(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for n in 0..20 {
        fs.insert_many(format!(r"C:\d{n}"), 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\d0");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "d0", loaded(r"C:\d0"));
    assert_eq!(open_history_menu(&ws, &view, cx, true), None);
    assert_eq!(open_history_menu(&ws, &view, cx, false), None);
    // The menu still opens, with moving the navigation group alone (R-6): closed again.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    for n in 1..20 {
        let path = format!(r"C:\d{n}");
        view.update(cx, |e, cx| e.navigate(p(&path), NavKind::New, cx));
        wait_until(cx, &view, &path, loaded(&path));
    }
    let hidden = |cx: &mut VisualTestContext| {
        ws.update_in(cx, |_, window, _| crate::workspace::tooltips_hidden(window))
    };
    assert!(!hidden(cx));
    let menu = open_history_menu(&ws, &view, cx, true).expect("a menu");
    assert_eq!(menu.len(), 15);
    assert_eq!(menu[0], "d18");
    assert_eq!(menu[14], "d4");
    // The button's tooltip doesn't show over the menu its right click opened.
    assert!(hidden(cx));
}

// --- Tab behaviors: pinned tabs keep their folder, one tab per folder, Ctrl+T (#90) ---

fn tab_count(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    ws.update(cx, |ws, _| ws.tab_views().count())
}

/// Makes `paths` the favorite tiles, so the sidebar has a tile to click for each.
fn favorite_tiles(cx: &mut VisualTestContext, paths: &[&str]) {
    let paths: Vec<PathBuf> = paths.iter().map(|path| p(path)).collect();
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(move |st| st.favorites = Some(paths), cx);
        });
    });
    cx.run_until_parked();
}

/// A click on the favorite tile named `name` (see [`favorite_tiles`]).
fn click_tile(cx: &mut VisualTestContext, name: &str, modifiers: gpui::Modifiers) {
    click_drawn_with(cx, format!("tile {name}").leak(), modifiers);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_tab_opens_other_folders_in_a_new_tab(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("sub")]);
    fs.insert_many(r"C:\p\sub", 2);
    fs.insert_many(r"C:\other", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\other");
    let pinned = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &pinned, "load", loaded(r"C:\other"));
    pinned.update(cx, |e, cx| e.navigate(p(r"C:\p"), NavKind::New, cx));
    wait_until(cx, &pinned, "p", loaded(r"C:\p"));
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();

    // Enter on a subfolder: it opens in a new tab beside the pinned one, which stays.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    let sub = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &sub, "sub", loaded(r"C:\p\sub"));
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\p")), Some(p(r"C:\p\sub"))]);
        assert_eq!(pinned_tabs(ws, cx), [true, false]);
        assert_eq!(ws.active, 1);
    });

    // Back from there returns to the pinned tab; its own history stays put (no tab per step).
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 0);
    assert!(
        !pinned.update(cx, |e, _| e.can_go(true)),
        "back is off in a pinned tab"
    );
    assert_eq!(
        open_history_menu(&ws, &pinned, cx, true),
        None,
        "and so is its history menu"
    );
    cx.simulate_keystrokes("alt-left");
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 2);
    assert_eq!(
        pinned.update(cx, |e, _| e.current_path().map(Path::to_path_buf)),
        Some(p(r"C:\p"))
    );

    // The sidebar too: a new tab the first time, the tab already on it the second (a tile with
    // another spelling of the folder).
    favorite_tiles(cx, &[r"C:\other", r"C:\Other\"]);
    click_tile(cx, "other", gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 3);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    click_tile(cx, "Other", gpui::Modifiers::none());
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx).len(), 3);
        assert_eq!(tab_paths(ws, cx)[ws.active], Some(p(r"C:\other")));
        assert_eq!(
            tab_paths(ws, cx)[0],
            Some(p(r"C:\p")),
            "the pinned tab stayed"
        );
    });

    // Unpinned, the tab browses again.
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    pinned.update(cx, |e, cx| e.navigate(p(r"C:\p\sub"), NavKind::New, cx));
    wait_until(cx, &pinned, "sub in place", loaded(r"C:\p\sub"));
    assert_eq!(tab_count(&ws, cx), 3);
}

/// A favorite's menu opens its folder in a window of its own or in a split pane (#940, #1024).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_favorites_menu_opens_it_in_a_window_or_a_split(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\b", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    favorite_tiles(cx, &[r"C:\b"]);

    let _ = crate::instance::take_new_windows();
    side_menus::right_click(cx, "tile b");
    side_menus::pick(cx, &t!("menu.open_new_window"));
    cx.run_until_parked();
    assert_eq!(crate::instance::take_new_windows(), [Some(p(r"C:\b"))]);
    assert_eq!(tab_count(&ws, cx), 1, "no tab opened");

    side_menus::right_click(cx, "tile b");
    side_menus::pick(cx, &t!("menu.open_in_split"));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.pane_views().len()), 2);
    assert_eq!(tab_count(&ws, cx), 1, "the same tab, split");
}

/// "Open in new tab" in the sidebar's menu opens the tab behind the one in front, as the row's
/// Ctrl+click (named on the menu row) and File Explorer's navigation pane do (#2092).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn open_in_new_tab_from_the_sidebar_menu_stays_behind(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\b", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    favorite_tiles(cx, &[r"C:\b"]);
    side_menus::right_click(cx, "tile b");
    side_menus::pick(cx, &t!("sidebar.open_in_new_tab"));
    cx.run_until_parked();
    assert_eq!(
        (tab_count(&ws, cx), active(&ws, cx)),
        (2, 0),
        "a second tab, the first still in front"
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn opening_a_folder_already_in_a_tab_switches_to_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\b", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);

    // Open in new tab from the list, in another spelling: the tab on b comes forward.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: p(r"c:\B\"),
            activate: true,
        });
    });
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 1));

    // In the background (middle click) it's left where it is.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: p(r"C:\b"),
            activate: false,
        });
    });
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 0));

    // The sidebar's Open in new tab (a favorite tile's menu) opens in the background too
    // (#2092): the tab on b is left where it is. The Go to folder box brings it forward.
    favorite_tiles(cx, &[r"C:\b"]);
    side_menus::right_click(cx, "tile b");
    side_menus::pick(cx, &t!("sidebar.open_in_new_tab"));
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 0));
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_input(r"C:\b");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 1));

    // Home in a tab of its own: a folder already open elsewhere closes it and switches there.
    open_home(cx, true);
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 3);
    open_from_home(cx, &p(r"C:\a"));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\a")), Some(p(r"C:\b"))]);
        assert_eq!(ws.active, 0);
    });
    assert_eq!(shown_page(cx), None);

    // Duplicate tab still duplicates.
    side_menus::run_tab_menu(cx, 1, &t!("sidebar.duplicate_tab"));
    assert_eq!(tab_count(&ws, cx), 3);

    // Turned off, a second tab opens.
    change(cx, |s| s.one_tab_per_folder = false);
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: p(r"C:\b"),
            activate: true,
        });
    });
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 4);
}

/// #2246: Home shown in place over a folder's tab (not a tab of its own) opening a folder that
/// another tab shows switches to that tab and Home gives way, instead of a second tab on it; and
/// the Go to folder box takes a typed path through the same check, even the current folder's. Only
/// the box's first row ("new tab here") asks for a second tab on the folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn one_tab_per_folder_holds_from_home_and_the_go_to_box(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\b", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));

    // Home over the first tab, then b from it: the tab on b comes forward.
    open_home(cx, false);
    cx.run_until_parked();
    assert_eq!(shown_page(cx), Some(t!("home.title").into_owned()));
    open_from_home(cx, &p(r"C:\b"));
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 1));
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    assert_eq!(shown_page(cx), None, "Home gave way on the first tab");
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\a")), Some(p(r"C:\b"))]);
    });

    // The box: the folder in front typed again is no second tab.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_input(r"C:\a");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 0));
    // Its first row, with nothing typed, is "new tab here".
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 3);
}

/// "Reopen closed tab" is always in a tab's menu and in the window menu, so it is found before it
/// is needed (#668): with nothing closed it does nothing, then it brings the closed tab back.
#[gpui::test]
fn reopen_closed_tab_is_always_in_the_tab_and_window_menus(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_many(r"C:\b", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let reopen = t!("sidebar.reopen_closed_tab").into_owned();

    assert!(side_menus::tab_menu_labels(cx, 0).contains(&reopen));
    side_menus::pick(cx, &reopen);
    assert_eq!(tab_count(&ws, cx), 1, "nothing to reopen yet");

    open_tabs(&ws, cx, &[r"C:\b"]);
    cx.dispatch_action(crate::workspace::CloseTab);
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 1);

    ws.update_in(cx, |ws, window, cx| {
        ws.open_window_menu(gpui::point(gpui::px(40.), gpui::px(8.)), window, cx);
    });
    cx.run_until_parked();
    let labels = side_menus::labels(cx).expect("the window menu opens");
    assert!(labels.contains(&reopen), "{labels:?}");
    side_menus::pick(cx, &reopen);
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\a")), Some(p(r"C:\b"))]);
    });
}

#[gpui::test]
fn the_tab_menu_adds_its_folder_to_the_favorites(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\work", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\work");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\work"));
    let pin = t!("sidebar.add_favorite").into_owned();
    let unpin = t!("sidebar.remove_favorite").into_owned();
    let on_sidebar = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| {
            let places = Arc::clone(&ws.active_view().read(cx).places);
            crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .is_pinned(Path::new(r"C:\work"), &places)
        })
    };
    assert!(!on_sidebar(cx));
    assert!(side_menus::tab_menu_labels(cx, 0).contains(&pin));
    side_menus::pick(cx, &pin);
    assert!(on_sidebar(cx));
    let labels = side_menus::tab_menu_labels(cx, 0);
    assert!(labels.contains(&unpin) && !labels.contains(&pin));
    side_menus::pick(cx, &unpin);
    assert!(!on_sidebar(cx));

    // A page has no folder to pin.
    open_home(cx, true);
    cx.run_until_parked();
    let labels = side_menus::tab_menu_labels(cx, 1);
    assert!(!labels.contains(&pin) && !labels.contains(&unpin));
}

#[gpui::test]
fn ctrl_t_does_what_settings_say(cx: &mut TestAppContext) {
    use crate::settings::NewTabAction;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));

    // Default: the Go to folder box.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    assert!(ws.update(cx, |ws, _| ws.palette.open.is_some()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 1);

    // A new tab on the current folder, straight away.
    change(cx, |s| s.new_tab = NewTabAction::CurrentFolder);
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert!(ws.palette.open.is_none());
        assert_eq!(tab_paths(ws, cx), [Some(p(r"C:\a")), Some(p(r"C:\a"))]);
        assert_eq!(ws.active, 1);
    });

    // A new tab with Home.
    change(cx, |s| s.new_tab = NewTabAction::Home);
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let home = t!("home.title").into_owned();
    ws.update(cx, |ws, _| {
        assert!(ws.palette.open.is_none());
        assert_eq!(ws.tab_views().count(), 3);
        assert_eq!(ws.active, 2);
    });
    assert_eq!(shown_page(cx), Some(home));

    // A new tab on the folder chosen for them (#781).
    change(cx, |s| {
        s.new_tab = NewTabAction::Folder;
        s.new_tab_folder = Some(p(r"C:\b"));
    });
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx).last(), Some(&Some(p(r"C:\b"))));
        assert_eq!(ws.active, 3);
    });
}

/// The window's title follows the active tab, also back to a tab that had the title before
/// (each pane used to remember what it last set, so switching back left the other tab's name).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn window_title_follows_the_active_tab(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in ["alpha", "beta"] {
        fs.insert_many(format!(r"C:\{dir}"), 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\alpha");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "alpha", loaded(r"C:\alpha"));
    cx.run_until_parked();
    assert_eq!(cx.window_title().as_deref(), Some("alpha - Arke"));
    open_tabs(&ws, cx, &[r"C:\beta"]);
    cx.run_until_parked();
    assert_eq!(cx.window_title().as_deref(), Some("beta - Arke"));
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    assert_eq!(cx.window_title().as_deref(), Some("alpha - Arke"));
}

/// In a split tab the title follows the pane in use; a page names the window after the page.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn window_title_follows_the_active_pane_and_names_pages(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    for dir in ["alpha", "beta"] {
        fs.insert_many(format!(r"C:\{dir}"), 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\alpha");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "alpha", loaded(r"C:\alpha"));
    let title = |cx: &mut VisualTestContext| cx.window_title().unwrap_or_default();
    let page = |key: &str| format!("{} - Arke", t!(key));

    let (left, right) = split_to(&ws, cx, r"C:\beta");
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    assert_eq!(title(cx), "beta - Arke");
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    assert_eq!(title(cx), "alpha - Arke");

    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(Target::RecycleBin, Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(title(cx), page("recycle.title"));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(Target::Home, Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(title(cx), page("home.title"));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    assert_eq!(title(cx), page("settings.title"));
    // Back to the split tab.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    assert_eq!(title(cx), "alpha - Arke");
}

// --- History menus that go stale, the timeline, pinned tabs (#152) ---

fn at(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<PathBuf> {
    view.update(cx, |e, _| e.current_path().map(Path::to_path_buf))
}

fn go(view: &Entity<Explorer>, cx: &mut VisualTestContext, path: &str) {
    view.update(cx, |e, cx| e.navigate(p(path), NavKind::New, cx));
    wait_until(cx, view, path, loaded(path));
}

/// A row chosen after the pane's history moved under the open menu (a slow folder finished
/// loading) still goes to the folder it named; one whose folder left that side does nothing.
/// Rows tell two folders of the same name apart by where they are.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_history_menu_row_goes_to_its_folder_after_the_history_moved(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\one\src", r"C:\two\src", r"C:\b", r"C:\c", r"C:\e"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\one\src");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "src", loaded(r"C:\one\src"));
    for path in [r"C:\two\src", r"C:\b", r"C:\c"] {
        go(&view, cx, path);
    }
    assert_eq!(
        open_history_menu(&ws, &view, cx, true),
        Some(vec!["b".into(), "src".into(), "src".into()])
    );
    // The folders' details; the row that moves the navigation group (R-6) has none.
    assert_eq!(
        ws.update(cx, |ws, _| ws.menu_details())
            .map(|d| d.into_iter().filter(|d| !d.is_empty()).collect::<Vec<_>>()),
        Some(vec![r"C:\".into(), r"C:\two".into(), r"C:\one".into()])
    );
    // C:\two\src, two steps back when the menu opened.
    let row = ws.update(cx, |ws, _| ws.menu_row_for_test(1)).expect("row");

    // Meanwhile the pane gets somewhere (a folder that was loading): its menu closes.
    go(&view, cx, r"C:\e");
    assert_eq!(ws.update(cx, |ws, _| ws.menu_labels()), None);
    ws.update_in(cx, |ws, window, cx| {
        ws.run_menu_row_for_test(row, window, cx);
    });
    wait_until(cx, &view, r"C:\two\src", loaded(r"C:\two\src"));
    assert_eq!(
        open_history_menu(&ws, &view, cx, false),
        Some(vec!["b".into(), "c".into(), "e".into()])
    );

    // A forward row whose folder is gone from the forward side by the time it is chosen.
    let row = ws.update(cx, |ws, _| ws.menu_row_for_test(2)).expect("row");
    go(&view, cx, r"C:\b");
    ws.update_in(cx, |ws, window, cx| {
        ws.run_menu_row_for_test(row, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(at(&view, cx), Some(p(r"C:\b")));
}

/// A jump to a folder that can't be opened (deleted, offline) leaves the timeline where it was:
/// Back then still goes back in this tab instead of skipping to the other one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_history_jump_that_fails_leaves_the_timeline_alone(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c", r"C:\d", r"C:\e"]);
    let (ws, cx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let (_, b) = two_tabs_with_history(&ws, cx);
    go(&b, cx, r"C:\e");
    assert_eq!(
        open_history_menu(&ws, &b, cx, true),
        Some(vec!["d".into(), "c".into()])
    );
    fs.remove_dir(Path::new(r"C:\c"));
    pick_menu_row(cx, 1);
    wait_until(cx, &b, "the error", |e| e.error.is_some());
    assert_eq!(at(&b, cx), Some(p(r"C:\e")));

    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &b, "back in this tab", loaded(r"C:\d"));
    assert_eq!(active(&ws, cx), 1);
}

/// Back and forward across two tabs with a history jump in between: the jump takes the steps it
/// passed over, and the round trip comes back the way it went. With back and forward across
/// tabs, the menu's first row is where the button goes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn history_jumps_and_the_timeline_round_trip_across_tabs(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c", r"C:\d", r"C:\e", r"C:\f"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let (a, b) = two_tabs_with_history(&ws, cx);
    go(&b, cx, r"C:\e");
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    go(&a, cx, r"C:\f");
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 1);

    // Back would first return to tab A (on f): that row comes first, then B's own folders.
    assert_eq!(
        open_history_menu(&ws, &b, cx, true),
        Some(vec!["f".into(), "d".into(), "c".into()])
    );
    pick_menu_row(cx, 2);
    wait_until(cx, &b, "B jumps to c", loaded(r"C:\c"));

    let here = |cx: &mut VisualTestContext| {
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "listed", |e| {
            e.model.as_ref().is_some_and(|m| m.complete) && e.display_path() == e.current_path()
        });
        (active(&ws, cx), at(&view, cx).expect("a folder"))
    };
    let mut trip = Vec::new();
    for keys in ["alt-left"; 5].into_iter().chain(["alt-right"; 7]) {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        trip.push(here(cx));
    }
    assert_eq!(
        trip,
        [
            // Back: tab A as it was left, A's own step, B where the jump left it, then A.
            (0, p(r"C:\f")),
            (0, p(r"C:\b")),
            (1, p(r"C:\c")),
            (0, p(r"C:\b")),
            (0, p(r"C:\a")),
            // Forward retraces it, then redoes the folders the jump passed over.
            (0, p(r"C:\b")),
            (1, p(r"C:\c")),
            (0, p(r"C:\b")),
            (0, p(r"C:\f")),
            (1, p(r"C:\c")),
            (1, p(r"C:\d")),
            (1, p(r"C:\e")),
        ]
    );

    // Back over the folders the jump passed: then the first row is what the button does.
    for _ in 0..2 {
        cx.simulate_keystrokes("alt-left");
        cx.run_until_parked();
        here(cx);
    }
    assert_eq!(here(cx), (1, p(r"C:\c")));
    assert_eq!(
        open_history_menu(&ws, &b, cx, true).map(|m| m[0].clone()),
        Some("f".into())
    );
    pick_menu_row(cx, 0);
    assert_eq!(here(cx), (0, p(r"C:\f")));
}

/// A history menu on the side of a split tab that isn't active: the jump happens there and
/// that side becomes the active one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_history_jump_on_the_other_side_of_a_split(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let left = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &left, "a", loaded(r"C:\a"));
    go(&left, cx, r"C:\b");
    let (left, right) = split_to(&ws, cx, r"C:\c");
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 1);
    // The buttons' menu is the active side's: open it on the left, then the right side becomes
    // the active one while the menu is still open, and the choice is made from it there. The menu
    // takes the keyboard and a click elsewhere closes it, so the right side is made active as its
    // own click would (`Activated`).
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);
    let menu = open_history_menu(&ws, &left, cx, true).expect("a menu");
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::Activated));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 1);
    let moves = [
        t!("layout.to_pane_bar"),
        t!("layout.to_sidebar"),
        t!("layout.hide_item", name = t!("layout.back")),
        t!("layout.hide_item", name = t!("layout.forward")),
    ];
    assert_eq!(
        ws.update(cx, |ws, _| ws.menu_labels()).map(|labels| labels
            .into_iter()
            .filter(|label| !moves.iter().any(|m| m == label))
            .collect::<Vec<_>>()),
        Some(menu.clone()),
        "the left side's menu is still open"
    );
    assert_eq!(menu.last().map(String::as_str), Some("a"));
    pick_menu_row(cx, menu.len() - 1);
    wait_until(cx, &left, "left back to a", loaded(r"C:\a"));
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);
    assert_eq!(at(&right, cx), Some(p(r"C:\c")));

    // The keys go to the pane the jump focused; a busy machine may take a moment to get there.
    wait(cx, "the jump left the focus on the pane", |cx| {
        cx.update(|window, cx| {
            gpui::Focusable::focus_handle(left.read(cx), cx).contains_focused(window, cx)
        })
    });
    // The steps stay in line: forward on the left comes back after the right's own step. Back
    // and forward go through the workspace as the keys' handler does (the keys themselves are
    // covered by the tests above): a key reaches it through the window's last drawn frame and
    // the focus, which a test can't wait on.
    let step = |cx: &mut VisualTestContext, back: bool| {
        ws.update_in(cx, |ws, window, cx| ws.go_in_history(back, window, cx));
        cx.run_until_parked();
    };
    step(cx, true);
    wait_until(cx, &right, "right back to b", loaded(r"C:\b"));
    step(cx, false);
    wait_until(cx, &right, "right forward to c", loaded(r"C:\c"));
    step(cx, false);
    wait_until(cx, &left, "left forward to b", loaded(r"C:\b"));
}

/// Jumping back to Home shows it, as pressing Back that many times does; with Home where the
/// tab started, the folders under it aren't offered.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_history_jump_back_to_home_shows_home(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\me", r"C:\me\Desktop", r"C:\x", r"C:\y"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    go(&view, cx, r"C:\me");
    start_on_home(&ws, cx);
    open_from_home(cx, &p(r"C:\me\Desktop"));
    wait_until(cx, &view, "desktop", loaded(r"C:\me\Desktop"));
    go(&view, cx, r"C:\x");
    go(&view, cx, r"C:\y");
    assert_eq!(
        open_history_menu(&ws, &view, cx, true),
        Some(vec![
            "x".into(),
            "Desktop".into(),
            t!("home.title").into_owned()
        ])
    );
    pick_menu_row(cx, 2);
    assert_eq!(shown_page(cx), Some(t!("home.title").into_owned()));
}

/// A key closes the open menu even with nothing focused (the key then never reaches the
/// workspace's elements).
#[gpui::test]
fn a_key_closes_the_menu_with_nothing_focused(cx: &mut TestAppContext) {
    // Nothing focused is what this tests (below, `blur`).
    crate::workspace::allow_focus_loss();
    let fs = folders(&[r"C:\a", r"C:\b"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    go(&view, cx, r"C:\b");
    assert!(open_history_menu(&ws, &view, cx, true).is_some());
    cx.update(gpui::Window::blur);
    cx.simulate_keystrokes("x");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.menu_labels()), None);
}

/// Keys close the open menu (its rows name tabs and folders a key may move), and so does a tab
/// opening or closing behind it: the tab menu's Close then can't hit another tab.
#[gpui::test]
fn menus_close_on_keys_and_when_the_tabs_change(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    go(&view, cx, r"C:\b");
    assert!(open_history_menu(&ws, &view, cx, true).is_some());
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.menu_labels()), None);

    open_tabs(&ws, cx, &[r"C:\c"]);
    // The tab menu of the second tab, then a tab closes before a row is chosen.
    side_menus::open_tab_menu(cx, 1);
    assert!(side_menus::labels(cx).is_some_and(|rows| !rows.is_empty()));
    ws.update_in(cx, |ws, window, cx| ws.close_tab(0, window, cx));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.menu_labels()), None);
    assert_eq!(side_menus::labels(cx), None, "no stale row to choose");
    assert_eq!(tab_count(&ws, cx), 1);
}

/// Ctrl+T set to Home opens a Home tab every time, also when Home is already open.
#[gpui::test]
fn ctrl_t_opens_home_again_and_again(cx: &mut TestAppContext) {
    use crate::settings::NewTabAction;
    let (ws, cx) = setup_workspace(cx, folders(&[r"C:\a"]), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    change(cx, |s| s.new_tab = NewTabAction::Home);
    let home = t!("home.title").into_owned();
    for (tabs, active_tab) in [(2, 1), (3, 2)] {
        cx.simulate_keystrokes("ctrl-t");
        cx.run_until_parked();
        ws.update(cx, |ws, _| {
            assert_eq!((ws.tab_views().count(), ws.active), (tabs, active_tab));
        });
        assert_eq!(shown_page(cx), Some(home.clone()));
    }
    // From another tab too: a new one, not a switch to the tab with Home.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    ws.update(cx, |ws, _| {
        assert_eq!((ws.tab_views().count(), ws.active), (4, 3));
    });
    assert_eq!(shown_page(cx), Some(home.clone()));
    assert_eq!(
        tab_names(cx).iter().filter(|t| **t == home).count(),
        3,
        "each new tab has its own Home; the first tab keeps its folder"
    );
}

/// A pinned tab whose folder can't be shown (gone, unplugged) can be sent somewhere else.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_tab_on_a_missing_folder_can_be_pointed_elsewhere(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\other", r"C:\third"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\gone");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "error page", |e| e.failed.is_some());
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    favorite_tiles(cx, &[r"C:\other"]);
    click_tile(cx, "other", gpui::Modifiers::none());
    wait_until(cx, &view, "in place", loaded(r"C:\other"));
    assert_eq!(tab_count(&ws, cx), 1);
    assert_eq!(ws.update(cx, |ws, cx| pinned_tabs(ws, cx)), [true]);

    // Shown again, it keeps its folder.
    view.update(cx, |e, cx| e.navigate(p(r"C:\third"), NavKind::New, cx));
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 2);
    assert_eq!(at(&view, cx), Some(p(r"C:\other")));
}

/// "New folder in" on a subfolder of a pinned tab makes it in a tab on that subfolder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn new_folder_in_a_subfolder_of_a_pinned_tab(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("sub")]);
    fs.insert_many(r"C:\p\sub", 1);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\p");
    let pinned = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &pinned, "p", loaded(r"C:\p"));
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    right_click(&pinned, cx, Some(0));
    run_command(&pinned, cx, MenuCommand::NewFolderIn);
    let sub = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &sub, "sub", loaded(r"C:\p\sub"));
    wait_shell("created", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::NewFolder {
            parent: p(r"C:\p\sub"),
            name: t!("ops.new_folder_name").into_owned(),
        }]
    );
    assert_eq!(at(&pinned, cx), Some(p(r"C:\p")));
    assert_eq!(tab_count(&ws, cx), 2);
}

/// A file typed in a pinned tab's path bar opens, and shows selected in its folder: in the
/// pinned tab when that is its folder, else in a tab on the folder (not on the file).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_typed_in_a_pinned_tab_opens_without_a_duplicate_tab(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1), file("notes.txt", 1)]);
    fs.insert_dir(r"C:\q", vec![file("x.txt", 1), file("y.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\p");
    let pinned = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &pinned, "p", loaded(r"C:\p"));
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input(r"C:\p\notes.txt");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "opened", || !shell.opened.lock().is_empty());
    wait_until(cx, &pinned, "selected", |e| {
        selected_name(e).as_deref() == Some("notes.txt")
    });
    assert_eq!(tab_count(&ws, cx), 1);
    assert_eq!(shell.opened.lock().as_slice(), [p(r"C:\p\notes.txt")]);

    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input(r"C:\q\y.txt");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "opened", || shell.opened.lock().len() == 2);
    wait(cx, "no tab opened", |cx| tab_count(&ws, cx) >= 2);
    let q = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &q, "q with y selected", |e| {
        loaded(r"C:\q")(e) && selected_name(e).as_deref() == Some("y.txt")
    });
    assert_eq!(at(&pinned, cx), Some(p(r"C:\p")));
}

/// Dragging over a pinned tab's targets starts no countdown (there's nowhere it could go).
#[gpui::test]
fn no_spring_countdown_over_a_pinned_tab(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, folders(&[r"C:\p", r"C:\p\sub"]), r"C:\p");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "p", loaded(r"C:\p"));
    let hover = |cx: &mut VisualTestContext, inside: bool| {
        let target = crate::spring::Target::Explorer(view.downgrade());
        cx.update(|window, cx| {
            crate::spring::hover_at(
                "crumb:test".into(),
                crate::spring::Action::Open(p(r"C:\p\sub")),
                target,
                inside,
                gpui::point(gpui::px(10.), gpui::px(10.)),
                window,
                cx,
            );
            crate::spring::pending_key(cx)
        })
    };
    assert_eq!(hover(cx, true).as_deref(), Some("crumb:test"));
    assert_eq!(hover(cx, false), None);
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    assert_eq!(hover(cx, true), None);
}

/// Middle click on a folder already open in a tab: that tab flashes instead of nothing
/// happening.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
fn a_folder_already_open_flashes_its_tab(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, folders(&[r"C:\a", r"C:\b"]), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    assert_eq!(ws.update(cx, |ws, _| ws.tab_flash_for_test(1)), None);
    let middle_click_b = |cx: &mut VisualTestContext| {
        first.update(cx, |_, cx| {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path: p(r"C:\B"),
                activate: false,
            });
        });
        cx.run_until_parked();
    };
    middle_click_b(cx);
    assert_eq!((tab_count(&ws, cx), active(&ws, cx)), (2, 0));
    let flash = ws.update(cx, |ws, _| ws.tab_flash_for_test(1));
    assert!(flash.is_some());
    assert_eq!(ws.update(cx, |ws, _| ws.tab_flash_for_test(0)), None);
    // Again: a new flash.
    middle_click_b(cx);
    assert_ne!(ws.update(cx, |ws, _| ws.tab_flash_for_test(1)), flash);
}

/// A saved workspace opens with its own pinned tabs; the one pinned before is kept with the tabs
/// it was among (#1530).
#[gpui::test]
fn a_saved_workspace_has_its_own_pinned_tabs(cx: &mut TestAppContext) {
    use crate::settings::SessionTab;
    let fs = folders(&[r"C:\Work", r"C:\p", r"C:\x"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\Work");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "work", loaded(r"C:\Work"));
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    let tab = |path: &str, pinned: bool| SessionTab {
        panes: vec![p(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned,
        name: None,
        synced: false,
        home: false,
        page: None,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    };
    let tabs = vec![tab(r"C:\p", true), tab(r"C:\x", false)];
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(|w| w.save("Own", tabs, 1), cx).expect("saved");
        });
    });
    ws.update_in(cx, |ws, window, cx| {
        ws.open_saved_workspace("Own", window, cx);
    });
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(all_pane_paths(ws, cx), [vec![p(r"C:\p")], vec![p(r"C:\x")]]);
        assert_eq!(pinned_tabs(ws, cx), [true, false]);
    });
    ws.update_in(cx, Workspace::open_unsaved_tabs);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(all_pane_paths(ws, cx), [vec![p(r"C:\Work")]]);
        assert_eq!(pinned_tabs(ws, cx), [true], "still pinned");
    });
}

/// A pinned split tab keeps both folders: a move on either side opens a new tab, and
/// synchronized browsing can't be turned on there.
#[gpui::test]
fn a_pinned_split_tab_keeps_both_sides(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\l", r"C:\l\sub", r"C:\r", r"C:\r\sub"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\l");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "l", loaded(r"C:\l"));
    let (left, right) = split_to(&ws, cx, r"C:\r");
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    cx.dispatch_action(ToggleSyncBrowsing);
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, cx| synced_tabs(ws, cx)), [false]);

    right.update(cx, |e, cx| e.navigate(p(r"C:\r\sub"), NavKind::New, cx));
    cx.run_until_parked();
    let new = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &new, r"r\sub in a new tab", loaded(r"C:\r\sub"));
    assert_eq!(tab_count(&ws, cx), 2);
    assert_eq!(at(&left, cx), Some(p(r"C:\l")));
    assert_eq!(at(&right, cx), Some(p(r"C:\r")));
}

/// A pinned tab split afterwards: the new side opens on the pinned folder and browses like any
/// other, also to a folder another tab shows; the first side keeps the pinned folder. Pinned anew,
/// both keep theirs (#1366).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_side_a_pinned_tab_is_split_into_goes_anywhere(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\home", vec![dir("videos"), dir("downloads")]);
    fs.insert_many(r"C:\home\videos", 1);
    fs.insert_many(r"C:\home\downloads", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\home\videos");
    let left = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &left, "videos", loaded(r"C:\home\videos"));
    open_tabs(&ws, cx, &[r"C:\home\downloads"]);
    ws.update_in(cx, |ws, window, cx| {
        ws.toggle_pin(0, cx);
        ws.activate(0, window, cx);
    });
    cx.run_until_parked();
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_ne!(left.entity_id(), right.entity_id());
    wait_until(cx, &right, "split", loaded(r"C:\home\videos"));

    // Step by step: up, then into a folder that the other tab shows.
    cx.simulate_keystrokes("alt-up");
    wait_until(cx, &right, "up in place", loaded(r"C:\home"));
    right.update(cx, |e, cx| {
        e.navigate(p(r"C:\home\downloads"), NavKind::New, cx);
    });
    wait_until(cx, &right, "in place", loaded(r"C:\home\downloads"));
    assert!(right.update(cx, |e, _| e.can_go(true)), "and back");
    // The sidebar opens in this side too.
    favorite_tiles(cx, &[r"C:\home"]);
    click_tile(cx, "home", gpui::Modifiers::none());
    wait_until(cx, &right, "from the sidebar", loaded(r"C:\home"));
    ws.update(cx, |ws, cx| {
        assert_eq!(
            all_pane_paths(ws, cx),
            [
                vec![p(r"C:\home\videos"), p(r"C:\home")],
                vec![p(r"C:\home\downloads")]
            ]
        );
        assert_eq!(ws.active, 0);
    });
    cx.dispatch_action(ToggleSyncBrowsing);
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, cx| synced_tabs(ws, cx)),
        [false, false],
        "still no synchronized browsing in a pinned tab"
    );

    // The first side stays.
    left.update(cx, |e, cx| e.navigate(p(r"C:\home"), NavKind::New, cx));
    cx.run_until_parked();
    assert_eq!(at(&left, cx), Some(p(r"C:\home\videos")));

    // Unpinned and pinned again, the pin is for both as they are now.
    ws.update(cx, |ws, cx| {
        ws.toggle_pin(0, cx);
        ws.toggle_pin(0, cx);
    });
    cx.run_until_parked();
    right.update(cx, |e, cx| {
        e.navigate(p(r"C:\home\videos"), NavKind::New, cx);
    });
    cx.run_until_parked();
    assert_eq!(at(&right, cx), Some(p(r"C:\home")));
}

/// A pinned tab dragged into a split with another tab stays pinned, in its place: closing the
/// other side leaves it as the pinned tab instead of an ordinary one (#1300).
#[gpui::test]
fn a_pinned_tab_dragged_into_a_split_stays_pinned(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    // Tab 0 (a) is pinned; tab 2 (c) is the one it is dropped on.
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    ws.update_in(cx, |ws, window, cx| ws.merge_tabs(0, 2, window, cx));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(pinned_tabs(ws, cx), [true, false]);
        assert_eq!(
            all_pane_paths(ws, cx),
            [vec![p(r"C:\c"), p(r"C:\a")], vec![p(r"C:\b")]]
        );
    });
    // Close the split: the two tabs come back (#1300), the pinned folder the pinned tab, first.
    let pinned_side = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    pinned_side.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(pinned_tabs(ws, cx), [true, false, false]);
        assert_eq!(
            all_pane_paths(ws, cx),
            [vec![p(r"C:\a")], vec![p(r"C:\c")], vec![p(r"C:\b")]]
        );
    });
}

/// Two tabs put together into a split by dragging one onto the other come apart into the same two
/// tabs when the split is closed, the side that was active shown (#1300). A tab split with the
/// button keeps only the active side, as before (#796).
#[gpui::test]
fn closing_a_split_made_by_dragging_gives_both_tabs_back(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    ws.update_in(cx, |ws, window, cx| ws.merge_tabs(1, 0, window, cx));
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 1);
    let right = ws.update(cx, |ws, _| ws.active_view().clone());
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(all_pane_paths(ws, cx), [vec![p(r"C:\a")], vec![p(r"C:\b")]]);
        assert_eq!(ws.active, 1, "the side that was active");
    });

    // Split with the button: only the active side stays.
    let (_, right) = split_to(&ws, cx, r"C:\c");
    right.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(all_pane_paths(ws, cx), [vec![p(r"C:\a")], vec![p(r"C:\c")]]);
    });
}

/// Home or Settings over a pinned tab: a folder chosen from Home or the sidebar opens in a new
/// tab and the pinned one keeps its folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_page_over_a_pinned_tab_opens_folders_beside_it(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\p", r"C:\other", r"C:\third"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let pinned = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &pinned, "p", loaded(r"C:\p"));
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();

    open_home(cx, false);
    open_from_home(cx, &p(r"C:\other"));
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 2);
    assert_eq!(at(&pinned, cx), Some(p(r"C:\p")));

    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    favorite_tiles(cx, &[r"C:\third"]);
    cx.dispatch_action(crate::workspace::OpenSettings);
    click_tile(cx, "third", gpui::Modifiers::none());
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\p")), Some(p(r"C:\other")), Some(p(r"C:\third"))]
        );
    });
}

/// Home from a pinned tab opens in a new tab, as any other place does from there; the pinned tab
/// keeps showing its folder (#1558).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_from_a_pinned_tab_opens_in_a_new_tab(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\p"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let pinned = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &pinned, "p", loaded(r"C:\p"));
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();

    open_home(cx, false);
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 2, "Home has a tab of its own");
    assert_eq!(active(&ws, cx), 1);
    assert_eq!(shown_page(cx), Some(t!("home.title").into_owned()));
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None, "the pinned tab shows its folder");
    assert_eq!(at(&pinned, cx), Some(p(r"C:\p")));
}

/// The Recycle Bin from a pinned tab, and from a pinned tab that shows Home, opens in a new tab and
/// leaves the pinned tab as it was (#1558).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_bin_from_a_pinned_tab_opens_in_a_new_tab(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\p"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "p", loaded(r"C:\p"));
    // Home over the folder, then pinned: the tab keeps Home.
    open_home(cx, false);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    assert_eq!(shown_page(cx), Some(t!("home.title").into_owned()));

    super::recycle_bin::read_bin(cx);
    open_recycle(cx);
    cx.run_until_parked();
    assert_eq!(tab_count(&ws, cx), 2, "the bin has a tab of its own");
    assert_eq!(active(&ws, cx), 1);
    assert_eq!(shown_page(cx), Some(t!("recycle.title").into_owned()));
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    assert_eq!(
        shown_page(cx),
        Some(t!("home.title").into_owned()),
        "the pinned tab still shows Home"
    );
}

/// Up from a pinned tab opens the parent in a new tab with the folder it came from selected.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn up_from_a_pinned_tab_selects_where_it_came_from(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("a"), dir("sub"), dir("z")]);
    fs.insert_many(r"C:\p\sub", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p\sub");
    let pinned = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &pinned, "sub", loaded(r"C:\p\sub"));
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    let up = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &up, "p with sub selected", |e| {
        loaded(r"C:\p")(e) && selected_name(e).as_deref() == Some("sub")
    });
    assert_eq!(at(&pinned, cx), Some(p(r"C:\p\sub")));
}

/// Pins brought back by a session or by Ctrl+Shift+T keep their folders too.
#[gpui::test]
fn restored_pinned_tabs_are_locked(cx: &mut TestAppContext) {
    use crate::settings::{Session, SessionTab};
    let fs = folders(&[r"C:\p", r"C:\q"]);
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(crate::commands::bind_defaults);
    let tab = |path: &str, pinned: bool| SessionTab {
        panes: vec![p(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned,
        name: None,
        synced: false,
        home: false,
        page: None,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    };
    let session = Session {
        workspace: None,
        split: None,
        tabs: vec![tab(r"C:\p", true), tab(r"C:\q", false)],
        active: 0,
        other: serde_json::Map::new(),
    };
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            p(r"C:\p"),
            false,
            Some(session),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let locks = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| {
            ws.tab_views()
                .map(|v| v.read(cx).locked)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(locks(cx), [true, false]);

    ws.update_in(cx, |ws, window, cx| ws.close_tab(0, window, cx));
    cx.run_until_parked();
    assert_eq!(locks(cx), [false]);
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, cx| pinned_tabs(ws, cx)), [true, false]);
    assert_eq!(locks(cx), [true, false]);
}

/// The back and forward buttons name the folder they go to, and follow the history; a button
/// that is off keeps the plain tooltip.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn back_and_forward_tooltips_name_the_destination(cx: &mut TestAppContext) {
    rust_i18n::set_locale("en");
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    screen::connect(cx);
    // The buttons are named by their tooltips, which end with their key.
    let tips = |cx: &mut VisualTestContext| {
        let screen = screen::Screen::read(cx);
        let named = |key: &str| {
            let found: Vec<String> = screen
                .with_role("Button")
                .map(|b| b.label().to_owned())
                .filter(|label| label.ends_with(key))
                .collect();
            assert_eq!(found.len(), 1, "one button with {key}: {found:?}");
            found[0].clone()
        };
        (named("(Alt+Left)"), named("(Alt+Right)"))
    };
    assert_eq!(
        tips(cx),
        (
            "Back (Alt+Left)".to_owned(),
            "Forward (Alt+Right)".to_owned()
        ),
        "nothing to go to: the plain tooltips"
    );
    for dir in [r"C:\b", r"C:\c"] {
        view.update(cx, |e, cx| e.navigate(p(dir), NavKind::New, cx));
        wait_until(cx, &view, dir, loaded(dir));
    }
    assert_eq!(
        tips(cx),
        (
            "Back to b (Alt+Left)".to_owned(),
            "Forward (Alt+Right)".to_owned()
        )
    );
    view.update_in(cx, |e, window, cx| {
        e.go_back(&crate::explorer::GoBack, window, cx);
    });
    wait_until(cx, &view, "back", loaded(r"C:\b"));
    assert_eq!(
        tips(cx),
        (
            "Back to a (Alt+Left)".to_owned(),
            "Forward to c (Alt+Right)".to_owned()
        )
    );
}

/// A tab row's element id (which holds its hover and tooltip state) follows the tab through a
/// reorder, so a moved tab never shows another tab's path.
#[gpui::test]
fn a_tab_row_id_follows_the_tab_through_a_reorder(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a", r"C:\b"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    let (id_a, id_b) = ws.update(cx, |ws, _| (ws.tab_row_id(0), ws.tab_row_id(1)));
    assert_ne!(id_a, id_b);
    drag_tab_up(cx, 1, 0);
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.tab_row_id(0), id_b, "b moved to the top with its id");
        assert_eq!(ws.tab_row_id(1), id_a);
        assert_eq!(ws.tab_tip(0, cx).as_deref(), Some(r"C:\b"));
        assert_eq!(ws.tab_tip(1, cx).as_deref(), Some(r"C:\a"));
    });
}

/// A tab in the sidebar shows its folder's full path on hover; a split tab lists both sides.
#[gpui::test]
fn a_tab_tooltip_is_the_full_path(cx: &mut TestAppContext) {
    let fs = folders(&[r"C:\a\x", r"C:\b"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a\x");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a\x"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.tab_tip(0, cx).as_deref(), Some(r"C:\a\x"));
        assert_eq!(ws.tab_tip(1, cx).as_deref(), Some(r"C:\b"));
        assert_eq!(ws.tab_tip(2, cx), None);
    });
    open_home(cx, true);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        let tip = ws.tab_tip(ws.active, cx);
        assert_eq!(tip, Some(t!("home.title").into_owned()));
    });
}

/// #530: "+" or Ctrl+T set to Home while the tab shows Home: both tabs show Home, the first one
/// doesn't fall back to the folder under it.
#[gpui::test]
fn a_new_home_tab_leaves_the_home_tab_it_came_from(cx: &mut TestAppContext) {
    use crate::settings::NewTabAction;
    let (ws, cx) = setup_workspace(cx, folders(&[r"C:\a"]), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    change(cx, |s| s.new_tab = NewTabAction::Home);
    let home = t!("home.title").into_owned();
    start_on_home(&ws, cx);
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    ws.update(cx, |ws, _| {
        assert_eq!(ws.active, 1);
    });
    assert_eq!(tab_names(cx), [home.clone(), home.clone()]);

    // Switching between them keeps both on Home.
    for ix in [0, 1, 0] {
        ws.update_in(cx, |ws, window, cx| ws.activate(ix, window, cx));
        cx.run_until_parked();
        assert_eq!(shown_page(cx), Some(home.clone()));
        assert_eq!(tab_names(cx), [home.clone(), home.clone()]);
    }

    // Closing one leaves the other on Home.
    ws.update_in(cx, |ws, window, cx| ws.close_tab(1, window, cx));
    cx.run_until_parked();
    assert_eq!(tab_names(cx), std::slice::from_ref(&home));
    assert_eq!(shown_page(cx), Some(home));
}

/// #581: clicking Home in the sidebar while a Home tab shows closes nothing, and "+" goes on
/// appending at the end of the tabs.
#[gpui::test]
fn the_sidebar_home_row_closes_no_home_tab(cx: &mut TestAppContext) {
    use crate::settings::NewTabAction;
    let (ws, cx) = setup_workspace(cx, folders(&[r"C:\a"]), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    change(cx, |s| s.new_tab = NewTabAction::Home);
    let home = t!("home.title").into_owned();
    start_on_home(&ws, cx);
    cx.run_until_parked();
    for _ in 0..2 {
        cx.simulate_keystrokes("ctrl-t");
        cx.run_until_parked();
    }
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let all_home = vec![home.clone(); 3];
    ws.update(cx, |ws, _| {
        assert_eq!(ws.active, 2);
    });
    assert_eq!(tab_names(cx), all_home);

    // On the last Home tab, then on the first: the row shows Home and closes nothing.
    for tab in [2, 0] {
        ws.update_in(cx, |ws, window, cx| ws.activate(tab, window, cx));
        cx.run_until_parked();
        let row = cx.debug_bounds("open-home").expect("the Home row is drawn");
        cx.simulate_click(row.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        ws.update(cx, |ws, _| {
            assert_eq!(ws.active, tab, "the tab stays");
        });
        assert_eq!(tab_names(cx), all_home, "no tab closed");
        assert_eq!(shown_page(cx), Some(home.clone()));
    }

    // "+" from the last tab appends at the end.
    ws.update_in(cx, |ws, window, cx| ws.activate(2, window, cx));
    cx.run_until_parked();
    let row = cx.debug_bounds("open-home").expect("the Home row is drawn");
    cx.simulate_click(row.center(), gpui::Modifiers::none());
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    ws.update(cx, |ws, _| {
        assert_eq!(ws.active, 3, "the new tab is the last one");
    });
    assert_eq!(tab_names(cx), vec![home; 4]);
}

/// #530: each Home tab has its own history. Back in one tab leaves the other on Home.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn back_on_one_home_tab_does_not_touch_the_other(cx: &mut TestAppContext) {
    use crate::settings::NewTabAction;
    let (ws, cx) = setup_workspace(cx, folders(&[r"C:\a", r"C:\b"]), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    go(&first, cx, r"C:\b");
    change(cx, |s| s.new_tab = NewTabAction::Home);
    let home = t!("home.title").into_owned();
    // Home over b: its history has Home after b. A second tab starts on Home.
    open_home(cx, false);
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let second = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_eq!(tab_names(cx), [home.clone(), home.clone()]);
    assert!(!second.update(cx, |e, _| e.can_go(true)), "Home starts it");

    // The second tab has nothing before Home: Back does nothing, the first tab stays on Home.
    cx.update(|window, cx| {
        second.update(cx, |e, cx| e.go_back(&crate::explorer::GoBack, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(tab_names(cx), [home.clone(), home.clone()]);

    // Back in the first tab goes to b; the second tab is still on Home.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.update(|window, cx| {
        first.update(cx, |e, cx| e.go_back(&crate::explorer::GoBack, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None);
    assert_eq!(tab_names(cx), ["b".to_owned(), home.clone()]);
    ws.update_in(cx, |ws, window, cx| ws.activate(1, window, cx));
    cx.run_until_parked();
    assert_eq!(shown_page(cx), Some(home));
}

/// #530: a session with several Home tabs brings each of them back, and saves them again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn session_restore_brings_back_several_home_tabs(cx: &mut TestAppContext) {
    use crate::settings::{Session, SessionTab};
    let fs = folders(&[r"C:\p", r"C:\q", r"C:\r"]);
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    let tab = |path: &str, home: bool| SessionTab {
        panes: vec![p(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned: false,
        name: None,
        synced: false,
        home,
        page: None,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    };
    let session = Session {
        workspace: None,
        split: None,
        tabs: vec![tab(r"C:\p", true), tab(r"C:\q", true), tab(r"C:\r", false)],
        active: 0,
        other: serde_json::Map::new(),
    };
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            p(r"C:\p"),
            false,
            Some(session),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let home = t!("home.title").into_owned();
    ws.update(cx, |ws, cx| {
        let saved: Vec<bool> = ws
            .session_snapshot(cx)
            .tabs
            .iter()
            .map(|t| t.home)
            .collect();
        assert_eq!(saved, [true, true, false]);
    });
    assert_eq!(tab_names(cx), [home.clone(), home, "r".to_owned()]);
}

/// #598: Settings and the Recycle Bin were tabs of their own: a restored session brings them back
/// as page tabs in their place, and saves them again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn session_restore_brings_back_settings_and_recycle_bin_tabs(cx: &mut TestAppContext) {
    use crate::settings::{Session, SessionPage, SessionTab};
    let fs = folders(&[r"C:\p", r"C:\q", r"C:\r"]);
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    let tab = |path: &str, page: Option<SessionPage>| SessionTab {
        panes: vec![p(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned: false,
        name: None,
        synced: false,
        home: false,
        page,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    };
    let session = Session {
        workspace: None,
        split: None,
        tabs: vec![
            tab(r"C:\p", None),
            tab(r"C:\p", Some(SessionPage::Settings)),
            tab(r"C:\q", Some(SessionPage::Recycle)),
            tab(r"C:\r", None),
        ],
        active: 1,
        other: serde_json::Map::new(),
    };
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let restore = session;
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            p(r"C:\p"),
            false,
            Some(restore),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        let saved: Vec<Option<SessionPage>> = ws
            .session_snapshot(cx)
            .tabs
            .iter()
            .map(|t| t.page)
            .collect();
        assert_eq!(
            saved,
            [
                None,
                Some(SessionPage::Settings),
                Some(SessionPage::Recycle),
                None
            ]
        );
    });
    assert_eq!(
        tab_names(cx),
        [
            "p".to_owned(),
            t!("settings.title").into_owned(),
            t!("recycle.title").into_owned(),
            "r".to_owned()
        ]
    );
}

/// #599: a middle click on Settings or the Recycle Bin opens the page in a new tab behind the
/// active one; the tab shown stays shown, and a page that is open already isn't opened again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn middle_click_opens_pages_in_background_tabs(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    middle_click_drawn(cx, "open-settings");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 0, "the tab shown stays shown");
    assert_eq!(
        tab_names(cx),
        ["a".to_owned(), t!("settings.title").into_owned()]
    );
    middle_click_drawn(cx, "open-recycle");
    middle_click_drawn(cx, "open-settings");
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 0);
    assert_eq!(
        tab_names(cx),
        [
            "a".to_owned(),
            t!("settings.title").into_owned(),
            t!("recycle.title").into_owned()
        ],
        "Settings, already open, isn't opened twice"
    );
}

/// #591: Ctrl+middle click on Home, the Recycle Bin or Settings opens the page in a new tab and
/// switches to it, as it does for a folder; Ctrl+click on an open Settings keeps it open.
#[gpui::test]
fn ctrl_middle_click_opens_pages_in_front_tabs(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    let ctrl_middle = |cx: &mut VisualTestContext, selector: &'static str| {
        cx.run_until_parked();
        let at = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"))
            .center();
        cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::control());
        cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::control());
        cx.run_until_parked();
    };
    ctrl_middle(cx, "open-home");
    assert_eq!(
        active(&ws, cx),
        1,
        "Ctrl+middle click on Home switches to its tab"
    );
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    ctrl_middle(cx, "open-recycle");
    assert_eq!(
        active(&ws, cx),
        2,
        "Ctrl+middle click on the Recycle Bin switches to it"
    );
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    ctrl_middle(cx, "open-settings");
    assert_eq!(
        active(&ws, cx),
        3,
        "Ctrl+middle click on Settings switches to it"
    );
    // Settings is open and shown: Ctrl+click on its button doesn't close it.
    click_drawn_with(cx, "open-settings", Modifiers::control());
    assert_eq!(
        tab_names(cx).len(),
        4,
        "Ctrl+click on an open Settings closes nothing"
    );
    assert_eq!(active(&ws, cx), 3);
    // Ctrl+middle click on a page open in another tab switches to that tab.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    ctrl_middle(cx, "open-settings");
    assert_eq!(active(&ws, cx), 3, "the open Settings comes to the front");
    assert_eq!(tab_names(cx).len(), 4, "and isn't opened twice");
}

/// #591: Ctrl+click on Home, the Recycle Bin or Settings opens the page in a new tab behind the
/// one shown, as it does for a folder; Ctrl+Shift+click opens it in front.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_click_opens_pages_in_background_tabs(cx: &mut TestAppContext) {
    use gpui::Modifiers;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    for selector in ["open-home", "open-recycle", "open-settings"] {
        click_drawn_with(cx, selector, Modifiers::control());
        assert_eq!(
            active(&ws, cx),
            0,
            "Ctrl+click on {selector} leaves the tab shown"
        );
    }
    assert_eq!(
        tab_names(cx),
        [
            "a".to_owned(),
            t!("home.title").into_owned(),
            t!("recycle.title").into_owned(),
            t!("settings.title").into_owned()
        ]
    );
    // Settings is open already: Ctrl+click flashes its tab, as a middle click does.
    click_drawn_with(cx, "open-settings", Modifiers::control());
    assert_eq!(active(&ws, cx), 0);
    assert_eq!(tab_names(cx).len(), 4, "Settings isn't opened twice");
    click_drawn_with(cx, "open-home", Modifiers::control_shift());
    assert_eq!(
        active(&ws, cx),
        4,
        "Ctrl+Shift+click switches to the new Home tab"
    );
    assert_eq!(tab_names(cx).len(), 5);
}

/// Where a split pane's columns leave Name less than its minimum, Type goes behind the others, past
/// the pane's edge (#3010): what is seen without scrolling is what it would be without Type. In
/// panes with room it is where it was put.
#[gpui::test]
fn split_panes_put_the_type_column_last_when_narrow(cx: &mut TestAppContext) {
    use crate::prefs::Col;
    let fs = folders(&[r"C:\a", r"C:\b"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    cx.simulate_resize(gpui::size(gpui::px(2400.), gpui::px(900.)));
    split_to(&ws, cx, r"C:\b");
    cx.run_until_parked();
    let columns = |cx: &mut VisualTestContext| first.update(cx, |v, _| v.header_columns_for_test());
    let order =
        |cx: &mut VisualTestContext| columns(cx).into_iter().map(|c| c.0).collect::<Vec<_>>();
    let as_put = [Col::Name, Col::Modified, Col::Type, Col::Size];
    let last = [Col::Name, Col::Modified, Col::Size, Col::Type];
    assert_eq!(order(cx), as_put, "room for it");
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(900.)));
    cx.run_until_parked();
    assert_eq!(order(cx), last, "behind the others");
    let with_type = columns(cx);
    let switch = |cx: &mut VisualTestContext, shown: bool| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|s| s.show_type = shown, cx);
            });
        });
        cx.run_until_parked();
    };
    switch(cx, false);
    let without = columns(cx);
    assert_eq!(with_type[..3], without[..], "Type takes no room from them");
    switch(cx, true);
    cx.simulate_resize(gpui::size(gpui::px(2400.), gpui::px(900.)));
    cx.run_until_parked();
    assert_eq!(order(cx), as_put, "back in its place");
}

/// With Type behind the others in a narrow split pane (#3010), dragging headers saves what the
/// user moved and nothing else: Type, not where it was put, neither moves nor is moved beside.
#[gpui::test]
fn headers_dragged_with_type_last_save_the_right_order(cx: &mut TestAppContext) {
    use crate::prefs::Col;
    use gpui::{Modifiers, MouseButton, point, px, size};
    let fs = folders(&[r"C:\a", r"C:\b"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    cx.simulate_resize(size(px(900.), px(900.)));
    split_to(&ws, cx, r"C:\b");
    cx.run_until_parked();
    let order = |cx: &mut VisualTestContext| {
        first.update(cx, |v, _| {
            let cells = v.header_columns_for_test();
            cells.into_iter().map(|c| c.0).collect::<Vec<_>>()
        })
    };
    let at = |cx: &mut VisualTestContext, col: Col| {
        first.update(cx, |v, _| {
            let y = v.list_bounds_for_test().top() - crate::theme::h_header() / 2.;
            let cells = v.header_columns_for_test();
            let (_, left, width) = cells.into_iter().find(|c| c.0 == col).expect("shown");
            point(left + width / 2., y)
        })
    };
    // Scrolls the two headers to the middle of the pane first: not all of them fit in it.
    let drag = |cx: &mut VisualTestContext, moved: Col, target: Col| {
        let list = first.update(cx, |v, _| v.list_bounds_for_test());
        let middle = (at(cx, moved).x + at(cx, target).x) / 2.;
        cx.simulate_event(gpui::ScrollEvent {
            position: list.center(),
            delta: gpui::ScrollDelta::Pixels(point(list.center().x - middle, px(0.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let (from, to) = (at(cx, moved), at(cx, target));
        for x in [from.x, to.x] {
            assert!(x > list.left() && x < list.right(), "in view");
        }
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        let on_the_way = from + (to - from) / 2.;
        cx.simulate_mouse_move(on_the_way, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    };
    let narrow = [Col::Name, Col::Modified, Col::Size, Col::Type];
    assert_eq!(order(cx), narrow);
    drag(cx, Col::Type, Col::Size);
    drag(cx, Col::Size, Col::Type);
    assert_eq!(order(cx), narrow);
    let stored = |cx: &mut VisualTestContext| {
        cx.simulate_resize(size(px(2400.), px(900.)));
        cx.run_until_parked();
        let wide = order(cx);
        cx.simulate_resize(size(px(900.), px(900.)));
        cx.run_until_parked();
        wide
    };
    let as_put = [Col::Name, Col::Modified, Col::Type, Col::Size];
    assert_eq!(stored(cx), as_put, "nothing was moved");
    drag(cx, Col::Size, Col::Modified);
    assert_eq!(order(cx), [Col::Name, Col::Size, Col::Modified, Col::Type]);
    assert_eq!(
        stored(cx),
        [Col::Name, Col::Size, Col::Modified, Col::Type],
        "Size went before the date, Type kept its place after it"
    );
}

/// Tabs drag with the favorites' reorder (`arke_ui::reorder`): the dragged tab's place stays
/// empty while its copy follows the pointer, the tab it passes slides into its new place, and let
/// go over its own empty place it stays there (not sent to the end), gliding in from under the
/// pointer.
#[gpui::test]
fn tabs_reorder_with_the_shared_drag(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    crate::motion::force_for_test(true);
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    settle(cx);
    let second = cx.debug_bounds("tab-1").expect("tab b");

    start_tab_drag(cx, 0);
    settle(cx);
    assert!(
        ws.update(cx, |ws, _| ws.tab_lifted_for_test(0)),
        "a's place is left empty"
    );
    // Past b's middle: a takes its place and b slides up into a's.
    let over = point(second.center().x, second.center().y + px(4.));
    cx.simulate_mouse_move(over, Some(MouseButton::Left), Modifiers::none());
    settle(cx);
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\b")), Some(p(r"C:\a")), Some(p(r"C:\c"))]
        );
    });
    let slide = ws.update(cx, |ws, _| ws.tab_slide_from_for_test(0));
    assert!(
        slide.is_some_and(|(dx, dy)| dx.abs() < 0.5 && dy > 0.),
        "b slides up from below: {slide:?}"
    );

    // Let go over its own place, where only the slot is drawn.
    let at = point(second.center().x + px(6.), second.center().y + px(6.));
    cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [Some(p(r"C:\b")), Some(p(r"C:\a")), Some(p(r"C:\c"))],
            "it stays where it was let go"
        );
        assert!(!ws.tab_lifted_for_test(1), "put back once let go");
    });
    assert!(
        ws.update(cx, |ws, _| ws.tab_slide_from_for_test(1))
            .is_some(),
        "it glides into its place from under the pointer"
    );
    crate::motion::force_for_test(false);
}

/// #605: switching tabs is done at once, and the active tab's highlight travels from the tab
/// that was active to the new one instead of jumping; with animations off it doesn't travel.
#[gpui::test]
fn the_active_tab_highlight_travels_to_the_new_tab(cx: &mut TestAppContext) {
    crate::motion::force_for_test(true);
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    settle(cx);
    assert_eq!(active(&ws, cx), 1);
    let was = cx.debug_bounds("tab-1").expect("tab b");

    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(active(&ws, cx), 0, "the switch itself is at once");
    let from = ws
        .update(cx, |ws, cx| ws.sidebar().read(cx).tab_glide())
        .expect("the highlight travels");
    assert!(
        (from.top() - was.top()).abs() < gpui::px(0.5)
            && (from.size.height - was.size.height).abs() < gpui::px(0.5),
        "from the tab that was active: {from:?} {was:?}"
    );

    crate::motion::force_for_test(false);
    settle(cx);
    ws.update_in(cx, |ws, window, cx| ws.activate(1, window, cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).tab_glide()),
        None,
        "animations off: it is simply there"
    );
}

/// #574: the sidebar's Home row lines up with the first row beside it, under the title row they
/// share: the pane's row of buttons with tabs in the sidebar, the tabs with tabs on top.
#[gpui::test]
fn the_home_row_lines_up_with_the_row_beside_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    settle(cx);
    let middle = |cx: &mut VisualTestContext, selector: &'static str| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} drawn"))
            .center()
            .y
    };
    let (home, row) = (middle(cx, "open-home"), middle(cx, "pane-row"));
    assert!(
        (home - row).abs() < gpui::px(0.5),
        "tabs in the sidebar: Home at {home:?}, the pane's row at {row:?}"
    );

    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.tab_layout = crate::settings::TabLayout::Horizontal,
                cx,
            );
        });
    });
    settle(cx);
    let (home, tab) = (middle(cx, "open-home"), middle(cx, "tab-0"));
    assert!(
        (home - tab).abs() < gpui::px(0.5),
        "tabs on top: Home at {home:?}, the tab at {tab:?}"
    );
}

/// #599, #657: a middle click on Home or Settings opens the page in a new tab behind the active
/// one, on the sidebar's rows and on the collapsed sidebar's buttons alike.
#[gpui::test]
fn middle_click_on_home_and_settings_opens_a_background_tab(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    let set_collapsed = |cx: &mut VisualTestContext, collapsed: bool| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(|st| st.sidebar_collapsed = collapsed, cx);
            });
        });
        settle(cx);
    };
    let middle_click = |cx: &mut VisualTestContext, selector: &'static str| {
        let at = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} drawn"))
            .center();
        cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
        cx.run_until_parked();
    };
    let home = t!("home.title").into_owned();
    let settings = t!("settings.title").into_owned();
    for (collapsed, home_at, settings_at) in [
        (false, "open-home".to_owned(), "open-settings".to_owned()),
        (true, format!("rail {home}"), format!("rail {settings}")),
    ] {
        // The tabs are read where the open sidebar lists them.
        let before = tab_names(cx).len();
        set_collapsed(cx, collapsed);
        // The selectors are leaked: a test's few strings, and `debug_bounds` wants 'static.
        let home_at: &'static str = Box::leak(home_at.into_boxed_str());
        let settings_at: &'static str = Box::leak(settings_at.into_boxed_str());
        middle_click(cx, home_at);
        middle_click(cx, settings_at);
        assert_eq!(active(&ws, cx), 0, "the tab shown stays shown");
        set_collapsed(cx, false);
        let titles = tab_names(cx);
        assert!(
            titles.len() > before && titles.contains(&settings),
            "collapsed: {collapsed}: {titles:?}"
        );
        assert!(titles.contains(&home), "collapsed: {collapsed}: {titles:?}");
        // Back to one folder tab for the next round.
        ws.update_in(cx, Workspace::close_all_tabs);
        cx.run_until_parked();
    }
}

/// #660: closing a Home, Settings or Recycle Bin tab and pressing Ctrl+Shift+T brings that page
/// back in a tab at its old place; a closed folder tab still comes back as a folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn reopening_a_closed_tab_brings_its_page_back(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    middle_click_drawn(cx, "open-home");
    middle_click_drawn(cx, "open-recycle");
    middle_click_drawn(cx, "open-settings");
    cx.run_until_parked();
    // Page tabs opened from the sidebar go to the end, in the order they were opened (#656).
    let expected = [
        "a".to_owned(),
        t!("home.title").into_owned(),
        t!("recycle.title").into_owned(),
        t!("settings.title").into_owned(),
    ];
    assert_eq!(tab_names(cx), expected);
    // Each page's tab, closed from the end, comes back in the same place showing its page.
    for ix in (1..=3).rev() {
        ws.update_in(cx, |ws, window, cx| ws.close_tab(ix, window, cx));
        cx.run_until_parked();
        assert_eq!(tab_names(cx).len(), expected.len() - 1);
        cx.simulate_keystrokes("ctrl-shift-t");
        cx.run_until_parked();
        assert_eq!(tab_names(cx), expected, "tab {ix} came back as its page");
        assert_eq!(active(&ws, cx), ix);
        assert_eq!(shown_page(cx), Some(expected[ix].clone()));
    }
    // A folder tab is still a folder.
    ws.update_in(cx, |ws, window, cx| ws.close_tab(0, window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert_eq!(tab_names(cx), expected);
    assert_eq!(shown_page(cx), None);
}

/// #656: tabs opened fresh (Ctrl+T, the sidebar) go to the end; tabs opened from a tab's content
/// go right after it, in the order they were opened, until another tab is shown.
#[gpui::test]
fn new_tabs_go_to_the_end_and_tabs_from_content_follow_their_opener(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c", r"C:\d"] {
        fs.insert_many(dir, 1);
    }
    for dir in ["x1", "x2", "x3", "y1", "y2"] {
        fs.insert_many(format!(r"C:\{dir}"), 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    let paths = |ws: &Entity<Workspace>, cx: &mut VisualTestContext| -> Vec<String> {
        ws.update(cx, |ws, cx| {
            tab_paths(ws, cx)
                .into_iter()
                .map(|p| p.map_or_else(String::new, |p| p.display().to_string()))
                .collect()
        })
    };
    let show = |ws: &Entity<Workspace>, cx: &mut VisualTestContext, ix: usize| {
        ws.update_in(cx, |ws, window, cx| ws.activate(ix, window, cx));
        cx.run_until_parked();
    };
    let middle_click = |ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str| {
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        view.update(cx, |_, cx| {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path: p(path),
                activate: false,
            });
        });
        cx.run_until_parked();
    };

    // Ctrl+T with B shown: the new tab is last.
    show(&ws, cx, 1);
    cx.dispatch_action(NewTab);
    cx.run_until_parked();
    assert_eq!(
        paths(&ws, cx),
        [r"C:\a", r"C:\b", r"C:\c", r"C:\b"],
        "Ctrl+T appends"
    );
    ws.update_in(cx, |ws, window, cx| ws.close_tab(3, window, cx));
    cx.run_until_parked();

    // Three folders opened from B in the background: right after B, in click order.
    show(&ws, cx, 1);
    for dir in [r"C:\x1", r"C:\x2", r"C:\x3"] {
        middle_click(&ws, cx, dir);
    }
    assert_eq!(
        paths(&ws, cx),
        [r"C:\a", r"C:\b", r"C:\x1", r"C:\x2", r"C:\x3", r"C:\c"]
    );
    assert_eq!(active(&ws, cx), 1, "background tabs leave B shown");

    // From C (now at 5): right after C.
    show(&ws, cx, 5);
    middle_click(&ws, cx, r"C:\y1");
    middle_click(&ws, cx, r"C:\y2");
    assert_eq!(
        paths(&ws, cx),
        [
            r"C:\a", r"C:\b", r"C:\x1", r"C:\x2", r"C:\x3", r"C:\c", r"C:\y1", r"C:\y2"
        ]
    );

    // Back on B, a new run starts right after B.
    show(&ws, cx, 1);
    middle_click(&ws, cx, r"C:\d");
    assert_eq!(paths(&ws, cx)[2], r"C:\d", "switching tabs resets the run");

    // A page opened from the sidebar goes last.
    middle_click_drawn(cx, "open-settings");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 10);
    assert_eq!(active(&ws, cx), 1);
}

/// "Double-click closes a tab" (#471) is off at first: a double click on a tab only shows it, as
/// before. On, it closes the tab, but never a pinned one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_double_click_closes_a_tab_when_set_to(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    let fs = folders(&[r"C:\a", r"C:\b", r"C:\c"]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    let double_click = |cx: &mut VisualTestContext, selector: &'static str| {
        cx.run_until_parked();
        let at = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"))
            .center();
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::none(),
                click_count,
            });
        }
        cx.run_until_parked();
    };
    double_click(cx, "tab-title-1");
    assert_eq!(tab_count(&ws, cx), 3, "off: the tab is only shown");
    assert_eq!(active(&ws, cx), 1);

    change(cx, |s| s.double_click_closes_tab = true);
    double_click(cx, "tab-title-1");
    ws.update(cx, |ws, cx| {
        assert_eq!(all_pane_paths(ws, cx), [vec![p(r"C:\a")], vec![p(r"C:\c")]]);
    });

    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    double_click(cx, "tab-title-0");
    assert_eq!(tab_count(&ws, cx), 2, "a pinned tab stays");
}

/// A tab on a folder with a custom icon (#274) shows it, as the folder's favorite does (#1176):
/// the tab asks the favorites' cache for it at the size it draws it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini folder icons")]
fn a_tab_shows_its_folders_custom_icon(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![Entry::new("a", EntryKind::Dir, 0, None, 0x11), dir("b")],
    );
    fs.insert_dir(r"C:\w\a", Vec::new());
    fs.insert_dir(r"C:\w\b", Vec::new());
    // As File Explorer writes it: UTF-16 with a byte order mark.
    let mut ini = vec![0xFF, 0xFE];
    ini.extend(
        "[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    fs.set_content(r"C:\w\a\desktop.ini", ini);
    let shell = Arc::new(FakeShell::default());
    // In the folder itself: no list shows it as an item, which would ask for its icon.
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w\a"));
    let scale = cx.update(|window, _| window.scale_factor());
    let size = crate::media::icon_source_px(f32::from(crate::theme::icon()), scale);
    let cover = PathBuf::from(r"C:\w\a\cover.ico");
    let asked = |shell: &FakeShell| {
        shell
            .resource_icons
            .lock()
            .iter()
            .any(|(file, _, px)| *file == cover && *px == size)
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !asked(&shell) {
        assert!(
            Instant::now() < deadline,
            "the tab never asked for the icon at its size {size}: {:?}",
            shell.resource_icons.lock()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// #2460: a tab reopened with Ctrl+Shift+T has its Back and Forward history again, on both sides
/// of a split tab and across tabs, where the history holds a page too.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_reopened_tab_has_its_history_again(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, four_folders(), r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "a", loaded(r"C:\a"));
    let go = |cx: &mut VisualTestContext, view: &Entity<Explorer>, path: &str| {
        view.update(cx, |e, cx| e.navigate(p(path), NavKind::New, cx));
        wait_until(cx, view, path, loaded(path));
    };
    let press = |cx: &mut VisualTestContext, keys: &str| {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    };
    open_tabs(&ws, cx, &[r"C:\b"]);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    go(cx, &view, r"C:\c");
    // The left side: b, c, Home, and back on c with Home ahead. The right side: c, then a.
    open_home(cx, false);
    press(cx, "alt-left");
    let (left, _) = split_to(&ws, cx, r"C:\a");

    ws.update_in(cx, |ws, window, cx| ws.close_tab(1, window, cx));
    cx.run_until_parked();
    press(cx, "ctrl-shift-t");
    let views = ws.update(cx, |ws, _| ws.pane_views());
    assert_ne!(views[0].entity_id(), left.entity_id(), "a new pane");
    for (view, path) in views.iter().zip([r"C:\c", r"C:\a"]) {
        wait_until(cx, view, path, loaded(path));
    }

    // The side in use first, then the other, then the tab it was reopened from.
    press(cx, "alt-left");
    wait_until(cx, &views[1], "the right side back to c", loaded(r"C:\c"));
    press(cx, "alt-left");
    wait_until(cx, &views[0], "the left side back to b", loaded(r"C:\b"));
    press(cx, "alt-left");
    assert_eq!(active(&ws, cx), 0);

    // And forward again, up to the page that was ahead.
    press(cx, "alt-right");
    assert_eq!(active(&ws, cx), 1);
    press(cx, "alt-right");
    wait_until(cx, &views[0], "the left side forward to c", loaded(r"C:\c"));
    press(cx, "alt-right");
    wait_until(
        cx,
        &views[1],
        "the right side forward to a",
        loaded(r"C:\a"),
    );
    press(cx, "alt-right");
    assert_eq!(
        views[0].update(cx, |e, _| e.page()),
        Some(arke_core::NavPage::Home)
    );
}

/// #2394: a split tab's row is as tall as any other in every density, with its two halves inside
/// it, so splitting a tab moves none below it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn splitting_a_tab_moves_no_tab_below_it(cx: &mut TestAppContext) {
    use crate::settings::{Density, SettingsStore};
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    open_tabs(&ws, cx, &[r"C:\b"]);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    let densities = [Density::Compact, Density::Standard, Density::Comfortable];
    let show = |cx: &mut VisualTestContext, density: Density| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.density = density, cx));
        });
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        let row = cx.debug_bounds("tab-0").expect("the first tab");
        let below = cx.debug_bounds("tab-1").expect("the second tab");
        (row, below)
    };
    let single: Vec<_> = densities.iter().map(|&d| show(cx, d)).collect();
    split_to(&ws, cx, r"C:\c");
    for (&density, &(row, below)) in densities.iter().zip(&single) {
        assert_eq!(show(cx, density), (row, below), "{density:?}");
        for half in ["tab-half-0-0", "tab-half-0-1"] {
            let half = cx.debug_bounds(half).expect("a half of the split tab");
            assert!(
                half.top() >= row.top() && half.bottom() <= row.bottom(),
                "{density:?}: {half:?} in {row:?}"
            );
        }
    }
}
