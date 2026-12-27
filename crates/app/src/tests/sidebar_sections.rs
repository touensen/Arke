// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the sidebar's sections (`workspace/sidebar.rs`): Favorites, This PC and Network
//! each collapse to their heading and expand again with a click (remembered in the
//! settings), Favorites' heading comes before its tiles (#648), a drop on a collapsed heading still
//! lands, and a shadow under the Home row shows
//! while the places are scrolled. Home, Favorites and This PC hide and come back from the
//! sidebar's menus, and the vertical tabs get a scrollbar once they don't fit (#323).

use gpui::{Bounds, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, point, px};

use super::*;
use crate::settings::{Settings, SettingsStore, SidebarSection};
use crate::theme::Density;

fn p(name: &str) -> PathBuf {
    PathBuf::from(r"C:\w").join(name)
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

fn current(cx: &mut VisualTestContext) -> Settings {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.clone())
}

fn refresh(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    let id: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(id).is_some()
}

fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let id: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn click(cx: &mut VisualTestContext, at: gpui::Point<Pixels>) {
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    cx.run_until_parked();
    refresh(cx);
}

fn collapsed(cx: &mut VisualTestContext, section: SidebarSection) -> bool {
    current(cx).is_collapsed(section)
}

/// A window on `C:\w`, whose folders `a` to `c` and `p00` to `p29` can be favorites.
fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let mut names: Vec<String> = ["a", "b", "c"].iter().map(|n| (*n).to_owned()).collect();
    names.extend((0..30).map(|i| format!("p{i:02}")));
    fs.insert_dir(r"C:\w", names.iter().map(|n| dir(n)).collect());
    for name in &names {
        fs.insert_dir(p(name), Vec::new());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    refresh(cx);
    (ws, cx)
}

/// Favorites collapses to its heading, which owns the tiles as well as the list (#648): both go
/// (the Shelf under them too), and it is remembered. A folder dropped on the collapsed heading
/// still goes first in the list.
#[gpui::test]
fn favorites_collapse_and_still_take_a_drop(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    assert!(drawn(cx, "pin-row-0"), "c is listed");
    assert!(drawn(cx, "tile-slot-0"), "a is a tile");

    let heading = bounds(cx, "pin-list-label");
    click(cx, heading.center());
    assert!(
        collapsed(cx, SidebarSection::Favorites),
        "kept in the settings"
    );
    assert!(!drawn(cx, "pin-row-0"), "the list is hidden");
    assert!(
        !drawn(cx, "tile-slot-0") && !drawn(cx, "pin-tiles"),
        "the tiles are under the heading, and fold with the list"
    );
    assert!(drawn(cx, "pin-list-label"), "the heading stays");

    // Drag the folder p00 from the list onto the collapsed heading: it goes first in the list.
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let (list, height) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let row = point(list.left() + px(60.), list.top() + height * 3.5);
    cx.simulate_mouse_down(row, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        row + point(px(12.), px(1.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    cx.update(|_, cx| assert!(cx.has_active_drag()));
    let heading = bounds(cx, "pin-list-label").center();
    cx.simulate_mouse_move(heading, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    let at = heading + point(px(1.), px(0.));
    cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert!(
        drawn(cx, "pin-insertion-mark"),
        "the collapsed heading shows where it goes"
    );
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let settings = current(cx);
    assert_eq!(settings.pinned, vec![p("p00"), p("c")]);
    assert_eq!(settings.favorites, Some(vec![p("a"), p("b")]));
    assert!(
        settings.is_collapsed(SidebarSection::Favorites),
        "still collapsed"
    );

    refresh(cx);
    let at = bounds(cx, "pin-list-label").center();
    click(cx, at);
    assert!(!collapsed(cx, SidebarSection::Favorites));
    assert!(
        drawn(cx, "pin-row-0") && drawn(cx, "pin-row-1") && drawn(cx, "tile-slot-0"),
        "the tiles and the list are back"
    );
}

/// #648: the Favorites heading comes before what it owns: Home's row, then the heading, the tiles,
/// the list. Read the other way round, the tiles looked like Home's.
#[gpui::test]
fn the_favorites_heading_sits_above_its_tiles(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    let home = bounds(cx, "open-home");
    let heading = bounds(cx, "pin-list-label");
    let tiles = bounds(cx, "pin-tiles");
    let row = bounds(cx, "pin-row-0");
    assert!(home.bottom() <= heading.top(), "{home:?} / {heading:?}");
    assert!(
        heading.bottom() <= tiles.top() && tiles.top() - heading.bottom() < px(8.),
        "the tiles follow their heading: {heading:?} / {tiles:?}"
    );
    assert!(
        tiles.bottom() <= row.top(),
        "then the list: {tiles:?} / {row:?}"
    );
    assert!(
        bounds(cx, "this-pc-header").top() > row.bottom(),
        "This PC comes after"
    );

    // Only tiles, nothing listed (the Recycle Bin removed too): the heading still heads them.
    change(cx, |st| {
        st.pinned = Vec::new();
        st.recycle_pinned = false;
    });
    refresh(cx);
    assert!(!drawn(cx, "pin-row-0"));
    assert!(
        bounds(cx, "pin-list-label").bottom() <= bounds(cx, "pin-tiles").top(),
        "the heading is drawn for the tiles alone"
    );

    change(cx, |st| st.hidden_sections = vec![SidebarSection::Home]);
    refresh(cx);
    assert!(!drawn(cx, "open-home"));
    assert!(bounds(cx, "pin-list-label").bottom() <= bounds(cx, "pin-tiles").top());
}

/// Network collapses to its heading and expands again; its add button stays.
#[gpui::test]
fn network_collapses_to_its_heading(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change_shares(cx, |shares| *shares = vec![PathBuf::from(r"\\nas\docs")]);
    refresh(cx);
    let share = format!(
        "sidebar {}",
        t!("sidebar.share_label", share = "docs", server = "nas")
    );
    assert!(drawn(cx, &share));

    let at = bounds(cx, "network-header").center();

    click(cx, at);
    assert!(collapsed(cx, SidebarSection::Network));
    assert!(!drawn(cx, &share), "the shares are hidden");
    assert!(drawn(cx, "network-header"), "the heading stays");

    let at = bounds(cx, "network-header").center();

    click(cx, at);
    assert!(!collapsed(cx, SidebarSection::Network));
    assert!(drawn(cx, &share));
}

/// Every section's state is kept on its own, This PC's included.
#[gpui::test]
fn sections_collapse_independently(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| st.pinned = vec![p("c")]);
    refresh(cx);
    let at = bounds(cx, "this-pc-header").center();
    click(cx, at);
    let at = bounds(cx, "network-header").center();
    click(cx, at);
    assert_eq!(
        current(cx).collapsed_sections,
        vec![SidebarSection::ThisPc, SidebarSection::Network]
    );
    assert!(drawn(cx, "pin-row-0"), "Favorites is still open");
    let at = bounds(cx, "this-pc-header").center();
    click(cx, at);
    assert_eq!(
        current(cx).collapsed_sections,
        vec![SidebarSection::Network]
    );
    // The tabs don't collapse.
    let at = bounds(cx, "tabs-header").center();
    click(cx, at);
    assert!(drawn(cx, "sidebar-tabs-frame"));
    assert_eq!(
        current(cx).collapsed_sections,
        vec![SidebarSection::Network]
    );
}

/// A row dropping in under a heading that was just expanded takes a click made during the
/// transition, even when the press comes while it plays and the release after it ended: the rows
/// are styled in place, never wrapped in an animation that is taken away again (that mounted them
/// anew, and the release found no press).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_click_during_the_drop_in_still_lands(cx: &mut TestAppContext) {
    crate::motion::force_for_test(true);
    let fs = FakeFs::new();
    fs.insert_many(r"C:\w", 1);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(crate::shell::Place {
        label: "Local Disk (C:)".into(),
        path: PathBuf::from(r"C:\"),
        kind: crate::shell::PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    change(cx, |st| st.toggle_collapsed(SidebarSection::ThisPc));
    refresh(cx);
    let drive = "sidebar Local Disk (C:)";
    assert!(!drawn(cx, drive), "This PC starts collapsed");

    let at = bounds(cx, "this-pc-header").center();
    click(cx, at);
    assert!(!collapsed(cx, SidebarSection::ThisPc));
    // Drawn mid-transition (the cue's clock is real time, so it is set going again here).
    ws.update(cx, |ws, cx| {
        ws.sidebar()
            .update(cx, |sidebar, _| sidebar.set_section_cue_playing(true));
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let row = bounds(cx, drive).center();
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: row,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    // Over before the release, and drawn so.
    ws.update(cx, |ws, cx| {
        ws.sidebar()
            .update(cx, |sidebar, _| sidebar.set_section_cue_playing(false));
    });
    refresh(cx);
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: row,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    cx.run_until_parked();
    wait_until(cx, &view, "the drive opens", loaded(r"C:\"));
    crate::motion::force_for_test(false);
}

/// The shadow under the Home row shows only while the places are scrolled down.
#[gpui::test]
fn the_home_row_casts_a_shadow_only_when_scrolled(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.pinned = (0..30).map(|i| p(&format!("p{i:02}"))).collect();
    });
    refresh(cx);
    assert!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_overflow()) > px(40.),
        "the places scroll"
    );
    assert!(!drawn(cx, "sidebar-scroll-shadow"), "at the top: none");

    ws.update(cx, |ws, cx| {
        ws.sidebar()
            .update(cx, |sidebar, cx| sidebar.scroll_places(px(40.), cx));
    });
    refresh(cx);
    let shadow = bounds(cx, "sidebar-scroll-shadow");
    let frame = bounds(cx, "sidebar-places-frame");
    assert!(
        (shadow.top() - frame.top()).abs() <= px(1.),
        "at the top edge of the places, under the Home row: {shadow:?} {frame:?}"
    );
    assert!(shadow.size.width >= frame.size.width, "across the sidebar");

    ws.update(cx, |ws, cx| {
        ws.sidebar()
            .update(cx, |sidebar, cx| sidebar.scroll_places(px(0.), cx));
    });
    refresh(cx);
    assert!(!drawn(cx, "sidebar-scroll-shadow"), "back at the top");
}

/// Opens a tab for each of `p00` on, `count` of them, the last one active.
fn open_tabs(ws: &Entity<Workspace>, cx: &mut VisualTestContext, count: usize) {
    for i in 0..count {
        let path = format!(r"C:\w\p{i:02}");
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(PathBuf::from(&path), at, true, window, cx);
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "load", loaded(&path));
    }
    refresh(cx);
}

/// Tab `ix` is drawn with its whole height inside the vertical tab list.
fn tab_shown(cx: &mut VisualTestContext, ix: usize) -> bool {
    let list = bounds(cx, "sidebar-tabs-frame");
    let id: &'static str = Box::leak(format!("tab-{ix}").into_boxed_str());
    cx.debug_bounds(id)
        .is_some_and(|b| b.top() >= list.top() - px(1.) && b.bottom() <= list.bottom() + px(1.))
}

/// A spot on the tab list's scrollbar, near the bottom: right of the tabs, short of the sidebar's
/// edge.
fn tab_track(cx: &mut VisualTestContext) -> gpui::Point<Pixels> {
    let list = bounds(cx, "sidebar-tabs-frame");
    point(list.right() + px(2.), list.bottom() - px(8.))
}

fn tabs_scroll(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> (Pixels, Pixels) {
    ws.update(cx, |ws, cx| ws.sidebar().read(cx).tabs_scroll())
}

/// The vertical tabs get the file list's scrollbar once they don't fit, and only then: a press on
/// its track below the thumb pages down (#323). The active tab is scrolled into view each time it
/// changes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tab_list_has_a_scrollbar_once_full(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    // One tab: nothing to scroll, and nothing there takes the press.
    let at = tab_track(cx);
    click(cx, at);
    assert_eq!(tabs_scroll(&ws, cx), (px(0.), px(0.)));

    open_tabs(&ws, cx, 30);
    let (overflow, offset) = tabs_scroll(&ws, cx);
    assert!(overflow > px(0.), "the tabs don't fit");
    assert!(offset < px(0.), "scrolled down");
    assert!(tab_shown(cx, 30), "to the active tab, the last one");

    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    refresh(cx);
    assert!(tab_shown(cx, 0), "back up to the first once it is active");
    assert!(tabs_scroll(&ws, cx).1 > px(-0.5));

    let at = tab_track(cx);
    click(cx, at);
    assert!(tabs_scroll(&ws, cx).1 < px(-40.), "paged down");
    assert!(!tab_shown(cx, 0));
    // The active tab didn't change, so it isn't scrolled back to.
    refresh(cx);
    assert!(!tab_shown(cx, 0), "stays where it was paged to");
}

/// #2275: collapsed with the tabs first, the column has no empty block above the tabs where the
/// places would be: they follow the buttons at the top, as in the full sidebar, and the line is
/// under them (not over them).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_collapsed_sidebar_with_the_tabs_first_has_no_gap_above_them(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.sidebar_order = ["tabs", "home", "favorites", "this_pc", "network"]
            .map(String::from)
            .to_vec();
        st.sidebar_collapsed = true;
    });
    open_tabs(&ws, cx, 3);
    refresh(cx);
    assert!(drawn(cx, "sidebar-rail"));
    let toggle = bounds(cx, "sidebar-toggle");
    let first = bounds(cx, "rail w");
    // The back and forward buttons and a line sit between them; the block of two empty buttons
    // that stood in the places' room is gone.
    assert!(
        first.top() - toggle.bottom() < px(36.) * 3.5,
        "the first tab is {:?} under the toggle",
        first.top() - toggle.bottom()
    );
    assert!(drawn(cx, "rail p00"), "the tabs are in the column");
}

/// #2267: the line under the tabs, when they are first, is as close to them as the line above them
/// is to the places when they are last, and it can still be dragged where a tab can be dropped.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_line_is_as_close_to_the_tabs_as_to_the_places(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    open_tabs(&ws, cx, 2);
    let gap = |cx: &mut VisualTestContext, above: &'static str| {
        bounds(cx, "sidebar-split").top() - bounds(cx, above).bottom()
    };
    let places = gap(cx, "sidebar-places-frame");
    change(cx, |st| {
        st.sidebar_order = ["tabs", "home", "favorites", "this_pc", "network"]
            .map(String::from)
            .to_vec();
    });
    refresh(cx);
    let tabs = gap(cx, "sidebar-tabs-frame");
    assert!((tabs - places).abs() <= px(0.5), "{places:?} -> {tabs:?}");
    assert!(!drawn(cx, "open-home-rule"), "one line under the tabs");

    let line = bounds(cx, "sidebar-split").center();
    cx.simulate_mouse_down(line, MouseButton::Left, Modifiers::none());
    let moved = line + point(px(0.), px(20.));
    cx.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(current(cx).sidebar_split > 0., "the line was dragged");
}

/// #1866: with the tabs first in the sidebar, the line under them sets how tall their list is, as
/// the line above them does for the places when they are last: it starts with room for several
/// tabs, dragged it sets the height (saved), and a double click shares the room by itself again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_line_under_the_first_tabs_sets_their_height(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.sidebar_order = ["tabs", "home", "favorites", "this_pc", "network"]
            .map(String::from)
            .to_vec();
    });
    open_tabs(&ws, cx, 12);
    assert!(!drawn(cx, "sidebar-places-frame"), "nothing above the tabs");
    let pitch = crate::theme::h_row_side() + crate::theme::s_2();
    let before = bounds(cx, "sidebar-tabs-frame");
    assert!(
        before.size.height >= pitch * 5. - px(1.),
        "room for several tabs: {before:?}"
    );

    let line = bounds(cx, "sidebar-split");
    assert!(line.top() >= before.bottom() - px(1.), "under the tabs");
    cx.simulate_mouse_down(line.center(), MouseButton::Left, Modifiers::none());
    // Up: twelve tabs already fill what they are given, so the line takes room from them.
    let moved = line.center() - point(px(0.), px(80.));
    cx.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    let during = bounds(cx, "sidebar-tabs-frame");
    assert!(
        (during.size.height - (before.size.height - px(80.))).abs() <= px(1.),
        "{before:?} -> {during:?}"
    );
    cx.simulate_mouse_up(moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    let saved = current(cx).sidebar_split;
    assert!(
        (saved - f32::from(during.size.height)).abs() <= 1.,
        "saved {saved}"
    );
    assert!(
        (bounds(cx, "sidebar-tabs-frame").size.height - during.size.height).abs() <= px(1.),
        "stays"
    );

    // Double-click: shared by itself again.
    let line = bounds(cx, "sidebar-split").center();
    click(cx, line);
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: line,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: line,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
    refresh(cx);
    assert_eq!(current(cx).sidebar_split, 0.);
    assert!(
        (bounds(cx, "sidebar-tabs-frame").size.height - before.size.height).abs() <= px(1.),
        "back to the start"
    );
}

/// The wheel turned `notches` over the tab stack (up is positive: earlier tabs).
fn wheel_on_stack(cx: &mut VisualTestContext, notches: f32) {
    let at = bounds(cx, "tab-stack").center();
    cx.simulate_event(gpui::ScrollEvent {
        position: at,
        delta: gpui::ScrollDelta::Lines(point(0., notches)),
        ..gpui::ScrollEvent::default()
    });
    cx.run_until_parked();
    refresh(cx);
}

/// With too little room for two tabs, the vertical tabs become a stack (#318): one card, the
/// count by the heading, so the places above keep their room. The wheel over it turns the
/// cards without switching; a click on the card switches to the tab it shows; leaving it shows
/// the active tab again; its arrow lists every tab. With room again the list comes back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tabs_stack_when_the_sidebar_is_short(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    open_tabs(&ws, cx, 6);
    let active = |cx: &mut VisualTestContext| ws.update(cx, |ws, _| ws.active);
    assert_eq!(active(cx), 6);
    assert!(!drawn(cx, "tab-stack"), "room for all of them");
    assert!(!drawn(cx, "tabs-count"));

    // Shorter and shorter, until the tabs have less room than two rows.
    let mut height = 900.;
    while !drawn(cx, "tab-stack") {
        height -= 20.;
        assert!(
            height > 200.,
            "the tabs stack before the window is this short"
        );
        cx.simulate_resize(gpui::size(px(1200.), px(height)));
        refresh(cx);
    }
    assert!(drawn(cx, "tabs-count"), "the count is by the heading");
    assert!(drawn(cx, "tab-6"), "the card is the active tab");
    assert!(!drawn(cx, "tab-5"), "and the only one drawn");

    // The wheel up two notches: two tabs back, without switching.
    wheel_on_stack(cx, 1.);
    wheel_on_stack(cx, 1.);
    assert!(drawn(cx, "tab-4"));
    assert_eq!(active(cx), 6, "only turned, not switched");
    // Down past the last: it stops there.
    for _ in 0..4 {
        wheel_on_stack(cx, -1.);
    }
    assert!(drawn(cx, "tab-6"));

    // Leaving puts the active tab back on top.
    wheel_on_stack(cx, 1.);
    assert!(drawn(cx, "tab-5"));
    let away = bounds(cx, "sidebar-places-frame").center();
    cx.simulate_mouse_move(away, None, Modifiers::none());
    refresh(cx);
    assert!(drawn(cx, "tab-6"), "the active tab again");

    // A click on the card shown switches to it.
    wheel_on_stack(cx, 1.);
    wheel_on_stack(cx, 1.);
    let card = bounds(cx, "tab-4");
    click(cx, point(card.left() + px(30.), card.center().y));
    assert_eq!(active(cx), 4, "switched to the tab the card showed");
    assert!(drawn(cx, "tab-4"));

    // The arrow lists them all.
    let more = bounds(cx, "tab-stack-more").center();
    click(cx, more);
    assert_eq!(labels(cx).map(|l| l.len()), Some(7), "every tab");
    cx.simulate_keystrokes("escape");
    refresh(cx);

    // Room again: the list is back.
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    refresh(cx);
    assert!(!drawn(cx, "tab-stack"));
    assert!(!drawn(cx, "tabs-count"));
    assert!(tab_shown(cx, 4));
}

/// The sidebar gets short (a smaller window, places that come in as Arke starts) while the active
/// tab's highlight is on its way to a tab just switched to: on the stack's card it is there at
/// once, or the card would have none from then on (#1588).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tabs_stacked_while_the_highlight_moves_keep_it(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    open_tabs(&ws, cx, 1);
    let mut height = 900.;
    while !drawn(cx, "tab-stack") {
        height -= 20.;
        assert!(height > 200., "the tabs stack before that");
        cx.simulate_resize(gpui::size(px(1200.), px(height)));
        refresh(cx);
    }
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    refresh(cx);
    assert!(!drawn(cx, "tab-stack"));

    crate::motion::force_for_test(true);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    cx.simulate_resize(gpui::size(px(1200.), px(height)));
    refresh(cx);
    let glide = ws.update(cx, |ws, cx| ws.sidebar().read(cx).tab_glide());
    crate::motion::force_for_test(false);
    assert!(drawn(cx, "tab-stack"));
    assert_eq!(glide, None, "the highlight is on the card");
}

/// The places give the tabs their room back (a section folded, the layout editor closed) with
/// nothing else to draw after it: the tabs are listed again in the frames Arke asks for itself.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tabs_unstack_by_themselves(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    open_tabs(&ws, cx, 2);
    change(cx, |st| {
        st.pinned = (0..30).map(|i| p(&format!("p{i:02}"))).collect();
    });
    refresh(cx);
    assert!(drawn(cx, "tab-stack"), "the favorites take the room");

    // The frames asked for, until the window is at rest.
    let rest = |cx: &mut VisualTestContext| {
        let mut frames = 0;
        while cx.update(gpui::Window::simulate_next_frame) > 0 {
            frames += 1;
            assert!(frames < 30, "the window comes to rest");
        }
    };
    // Those the test's own drawing left over first.
    rest(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.toggle_collapsed(SidebarSection::Favorites), cx);
        });
    });
    rest(cx);
    assert!(!drawn(cx, "tab-stack"));
    assert!(tab_shown(cx, 2));
}

fn right_click(cx: &mut VisualTestContext, at: gpui::Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

/// The open sidebar menu's rows, as drawn.
fn menu(_ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Vec<String>> {
    side_menus::drawn(cx)
}

/// The open menu's rows, without the lines.
fn labels(cx: &mut VisualTestContext) -> Option<Vec<String>> {
    side_menus::labels(cx)
}

/// "Hide “…”" for the section whose name is the locale key `name`.
fn hide_label(name: &str) -> String {
    t!("layout.hide_item", name = t!(name)).into_owned()
}

/// A section heading's menu, as drawn, with nothing hidden: Hide (`hide`), Move up and Move down
/// where it can go (R-2), a line, then the rest of the menu of the sidebar's empty space (#465).
fn heading_menu(hide: &str, up: bool, down: bool) -> Vec<String> {
    let mut rows = vec![hide.to_owned()];
    if up {
        rows.push(format!("{} [Shift+Alt+↑]", t!("layout.move_up")));
    }
    if down {
        rows.push(format!("{} [Shift+Alt+↓]", t!("layout.move_down")));
    }
    rows.push("-".to_owned());
    rows.push(t!("sidebar.follow_folder").into_owned());
    rows
}

/// Brings the hidden section `name` back from the menu of `from` (a heading, or the sidebar's
/// empty space): "Show hidden items ›", then its row in the submenu.
fn show_again(ws: &Entity<Workspace>, cx: &mut VisualTestContext, from: &str, name: &str) {
    let show = t!("layout.show_hidden").into_owned();
    refresh(cx);
    let at = bounds(cx, from).center();
    right_click(cx, at);
    let rows = labels(cx).expect("a menu");
    assert!(rows.contains(&show), "{from}: {rows:?}");
    pick(ws, cx, &show);
    let rows = labels(cx).expect("the hidden items, in a submenu");
    assert!(rows.iter().any(|r| r == name), "{name} in {rows:?}");
    pick(ws, cx, name);
}

fn pick(_ws: &Entity<Workspace>, cx: &mut VisualTestContext, label: &str) {
    side_menus::pick(cx, label);
    refresh(cx);
}

/// Favorites and This PC hide from their heading's menu, and a right click on the sidebar's empty
/// space (below the tabs) shows them again from "Show hidden items ›" (#323); kept in the
/// settings.
#[gpui::test]
fn sections_hide_from_their_heading_and_come_back(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    let this_pc = t!("sidebar.this_pc").into_owned();
    let favorites = t!("sidebar.favorites").into_owned();
    let show = t!("layout.show_hidden").into_owned();

    let at = bounds(cx, "this-pc-header").center();
    right_click(cx, at);
    let hide = hide_label("sidebar.this_pc");
    assert_eq!(menu(&ws, cx), Some(heading_menu(&hide, true, true)));
    pick(&ws, cx, &hide);
    assert_eq!(current(cx).hidden_sections, vec![SidebarSection::ThisPc]);
    assert!(
        !collapsed(cx, SidebarSection::ThisPc),
        "hidden, not collapsed"
    );
    assert!(!drawn(cx, "this-pc-header"), "gone, heading and all");
    assert!(drawn(cx, "network-header"), "Network stays until hidden");

    let at = bounds(cx, "pin-list-label").center();
    right_click(cx, at);
    pick(&ws, cx, &hide_label("sidebar.favorites"));
    assert!(!drawn(cx, "pin-list-label") && !drawn(cx, "pin-row-0"));
    assert!(
        !drawn(cx, "tile-slot-0"),
        "the tiles are Favorites', and go with it"
    );
    assert_eq!(
        current(cx).hidden_sections,
        vec![SidebarSection::ThisPc, SidebarSection::Favorites]
    );

    // The empty space's menu: the hidden ones are a list of their own, and the sections can be
    // reset (R-12).
    let at = bounds(cx, "tab-list-end").center();
    right_click(cx, at);
    assert_eq!(
        menu(&ws, cx),
        Some(vec![
            show.clone(),
            t!("layout.reset_sidebar").into_owned(),
            "-".to_owned(),
            t!("sidebar.follow_folder").into_owned(),
            "-".to_owned(),
            t!("layout.edit_menu").into_owned(),
        ])
    );
    pick(&ws, cx, &show);
    assert_eq!(
        menu(&ws, cx),
        Some(vec![favorites.clone(), this_pc.clone()]),
        "in a submenu, in their order"
    );
    pick(&ws, cx, &this_pc);
    assert_eq!(current(cx).hidden_sections, vec![SidebarSection::Favorites]);
    assert!(drawn(cx, "this-pc-header"), "back");
    assert!(menu(&ws, cx).is_none(), "the menu closed");

    show_again(&ws, cx, "tab-list-end", &favorites);
    assert!(current(cx).hidden_sections.is_empty());
    assert!(
        drawn(cx, "pin-list-label") && drawn(cx, "pin-row-0") && drawn(cx, "tile-slot-0"),
        "listed again, the tiles with it"
    );
}

/// "Show hidden items ›" opens its submenu beside it when the pointer rests on it, as in the file
/// list's menu, and not before the short wait; resting on another row closes it, or cancels the
/// wait.
#[gpui::test]
fn show_hidden_items_opens_on_hover(cx: &mut TestAppContext) {
    use std::time::Duration;
    let (ws, cx) = window(cx);
    change(cx, |st| st.hidden_sections = vec![SidebarSection::ThisPc]);
    refresh(cx);
    let show = t!("layout.show_hidden").into_owned();
    let this_pc = t!("sidebar.this_pc").into_owned();

    let at = bounds(cx, "tab-list-end").center();
    right_click(cx, at);
    let before = menu(&ws, cx).expect("the empty space's menu is open");
    assert_eq!(before.first(), Some(&show), "{before:?}");

    // Not at once.
    side_menus::hover_row(cx, 0, Duration::from_millis(50));
    assert_eq!(
        labels(cx).map(|l| l.contains(&this_pc)),
        Some(false),
        "not before the wait"
    );
    side_menus::hover_row(cx, 0, Duration::from_millis(300));
    assert_eq!(labels(cx), Some(vec![this_pc.clone()]), "its submenu");
    let first = side_menus::first_level_labels(cx).expect("the menu stays open");
    assert!(first.contains(&show), "{first:?}");

    // Resting on another row closes the submenu; the menu stays.
    side_menus::hover_row(cx, 1, Duration::from_millis(300));
    cx.executor().advance_clock(Duration::from_millis(500));
    assert_eq!(labels(cx), Some(first.clone()), "only the menu");

    // Esc in the submenu goes back to the menu, then closes it.
    side_menus::hover_row(cx, 0, Duration::from_millis(300));
    assert_eq!(labels(cx), Some(vec![this_pc.clone()]));
    cx.simulate_keystrokes("escape");
    cx.executor().advance_clock(Duration::from_millis(500));
    assert_eq!(labels(cx), Some(first), "back to the menu");
    // Another row before the wait is over: nothing opens.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(menu(&ws, cx).is_none(), "the menu closed");
    let at = bounds(cx, "tab-list-end").center();
    right_click(cx, at);
    side_menus::hover_row(cx, 0, Duration::from_millis(50));
    side_menus::hover_row(cx, 1, Duration::from_millis(300));
    let kept = labels(cx).expect("the menu is open");
    assert!(!kept.contains(&this_pc), "{kept:?}");
}

/// Home hides from its row's menu, and only its row: the tiles and the list under Favorites stay
/// (#463). The sidebar's empty space brings Home back.
#[gpui::test]
fn home_hides_only_its_row(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    let hide = hide_label("home.title");
    let home = t!("home.title").into_owned();

    let at = bounds(cx, "open-home").center();
    right_click(cx, at);
    // The first section: it only moves down.
    assert_eq!(menu(&ws, cx), Some(heading_menu(&hide, false, true)));
    pick(&ws, cx, &hide);
    assert_eq!(current(cx).hidden_sections, vec![SidebarSection::Home]);
    assert!(!drawn(cx, "open-home"), "the Home row is gone");
    assert!(drawn(cx, "tile-slot-0"), "the tiles stay");
    assert!(drawn(cx, "pin-row-0"), "the list stays");

    show_again(&ws, cx, "tab-list-end", &home);
    assert!(current(cx).hidden_sections.is_empty());
    assert!(drawn(cx, "open-home") && drawn(cx, "tile-slot-0"));
}

/// Favorites hides the tiles and the list together, Home or not; showing it brings both back
/// (#463).
#[gpui::test]
fn favorites_hides_the_tiles_and_the_list_together(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    assert!(drawn(cx, "tile-slot-0") && drawn(cx, "pin-row-0"));

    change(cx, |st| {
        st.hidden_sections = vec![SidebarSection::Favorites];
    });
    refresh(cx);
    assert!(drawn(cx, "open-home"), "the Home row stays");
    assert!(!drawn(cx, "tile-slot-0"), "no tiles");
    assert!(
        !drawn(cx, "pin-list-label") && !drawn(cx, "pin-row-0"),
        "no list"
    );

    change(cx, |st| {
        st.hidden_sections = vec![SidebarSection::Home, SidebarSection::Favorites];
    });
    refresh(cx);
    assert!(!drawn(cx, "open-home") && !drawn(cx, "tile-slot-0"));
    assert!(!drawn(cx, "pin-list-label") && !drawn(cx, "pin-row-0"));
    assert!(drawn(cx, "this-pc-header"), "the rest of the sidebar stays");

    change(cx, |st| st.hidden_sections = vec![SidebarSection::Home]);
    refresh(cx);
    assert!(!drawn(cx, "open-home"));
    assert!(
        drawn(cx, "tile-slot-0") && drawn(cx, "pin-row-0"),
        "both are back"
    );
}

/// The Recycle Bin is a section of its own (#1026): hidden from its row's menu, it comes back
/// from the menu of the sidebar's empty space like the others (#308), whether the favorites are
/// shown or not, and it stays when the favorites are hidden.
#[gpui::test]
fn the_recycle_bin_comes_back_from_the_sidebars_menu(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let recycle = t!("recycle.title").into_owned();
    change(cx, |st| st.set_hidden(SidebarSection::Favorites, true));
    refresh(cx);
    assert!(drawn(cx, "open-recycle"), "it stays without the favorites");

    side_menus::right_click(cx, "open-recycle");
    pick(&ws, cx, &hide_label("recycle.title"));
    assert!(!current(cx).recycle_pinned);
    assert!(!drawn(cx, "open-recycle"));
    show_again(&ws, cx, "tab-list-end", &recycle);
    let settings = current(cx);
    assert!(settings.recycle_pinned);
    assert!(
        settings.is_hidden(SidebarSection::Favorites),
        "the favorites stay as they were"
    );
    assert!(drawn(cx, "open-recycle"));
}

/// The Recycle Bin and the Shelf, moved up into the list, have their icon where the headings' are; under the favorites' list they line up with the folders' (#1028).
#[gpui::test]
fn the_recycle_bin_and_the_shelf_line_up_with_the_other_rows(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.sidebar_foot = Some(Vec::new());
        st.set_hidden(SidebarSection::Favorites, true);
    });
    for density in [Density::Compact, Density::Standard, Density::Comfortable] {
        change(cx, move |st| st.density = density);
        refresh(cx);
        let heading = bounds(cx, "this-pc-header-icon").left();
        assert_eq!(bounds(cx, "recycle-icon").left(), heading, "{density:?}");
        assert_eq!(bounds(cx, "shelf-icon").left(), heading, "{density:?}");
    }
    let heading = bounds(cx, "this-pc-header-icon").left();

    // Under a list of favorites they keep the room of a tree's chevron, as before.
    change(cx, |st| {
        st.set_hidden(SidebarSection::Favorites, false);
        st.pinned = vec![std::path::PathBuf::from(r"C:\")];
    });
    refresh(cx);
    assert!(
        bounds(cx, "recycle-icon").left() > heading,
        "under the list"
    );
}

/// With the Shelf moved above the Recycle Bin and away from the favorites, neither row makes room
/// for a tree chevron: they line up with the headings' icons, not one row indented (#2040).
#[gpui::test]
fn a_shelf_moved_to_the_top_leaves_the_recycle_bin_aligned(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.pinned = vec![std::path::PathBuf::from(r"C:\")];
        st.sidebar_order = [
            "shelf",
            "recycle_bin",
            "home",
            "favorites",
            "this_pc",
            "network",
            "tabs",
        ]
        .map(String::from)
        .to_vec();
    });
    refresh(cx);
    let heading = bounds(cx, "this-pc-header-icon").left();
    assert_eq!(bounds(cx, "shelf-icon").left(), heading, "the Shelf");
    assert_eq!(
        bounds(cx, "recycle-icon").left(),
        heading,
        "the Recycle Bin"
    );

    // Right under the favorites' list they still line up with its folders.
    change(cx, |st| {
        st.sidebar_foot = Some(Vec::new());
        st.sidebar_order = [
            "home",
            "favorites",
            "shelf",
            "recycle_bin",
            "this_pc",
            "network",
            "tabs",
        ]
        .map(String::from)
        .to_vec();
    });
    refresh(cx);
    assert!(
        bounds(cx, "shelf-icon").left() > heading,
        "the Shelf, under the list"
    );
    assert!(
        bounds(cx, "recycle-icon").left() > heading,
        "the Recycle Bin, under the list"
    );
}

/// Network hides from its heading's menu and comes back from the sidebar's empty space (#387).
#[gpui::test]
fn network_hides_and_comes_back(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let hide = hide_label("sidebar.network");
    let network = t!("sidebar.network").into_owned();

    let at = bounds(cx, "network-header").center();
    right_click(cx, at);
    assert_eq!(menu(&ws, cx), Some(heading_menu(&hide, true, true)));
    pick(&ws, cx, &hide);
    assert_eq!(current(cx).hidden_sections, vec![SidebarSection::Network]);
    assert!(!drawn(cx, "network-header"), "gone, heading and all");
    assert!(drawn(cx, "this-pc-header"), "This PC stays");

    show_again(&ws, cx, "tab-list-end", &network);
    assert!(current(cx).hidden_sections.is_empty());
    assert!(drawn(cx, "network-header"), "back");
}

/// A right click on a section's heading opens the sections' menu, even with no empty space to
/// click (#465): a section hidden from its own heading comes back from any other's.
fn heading_opens_the_sections_menu(cx: &mut TestAppContext, heading: &'static str) {
    let (ws, cx) = window(cx);
    let this_pc = t!("sidebar.this_pc").into_owned();
    let at = bounds(cx, "this-pc-header").center();
    right_click(cx, at);
    pick(&ws, cx, &hide_label("sidebar.this_pc"));
    assert_eq!(current(cx).hidden_sections, vec![SidebarSection::ThisPc]);
    show_again(&ws, cx, heading, &this_pc);
    assert!(current(cx).hidden_sections.is_empty());
    assert!(drawn(cx, "this-pc-header"), "back");
}

#[gpui::test]
fn the_favorites_heading_opens_the_sections_menu(cx: &mut TestAppContext) {
    heading_opens_the_sections_menu(cx, "pin-list-label");
}

#[gpui::test]
fn the_network_heading_opens_the_sections_menu(cx: &mut TestAppContext) {
    heading_opens_the_sections_menu(cx, "network-header");
}

#[gpui::test]
fn the_home_row_opens_the_sections_menu(cx: &mut TestAppContext) {
    heading_opens_the_sections_menu(cx, "open-home");
}

/// With the tabs on top the Tabs heading is gone, and the headings still open the menu (#465).
#[gpui::test]
fn the_headings_open_the_sections_menu_with_the_tabs_on_top(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.tab_layout = crate::settings::TabLayout::Horizontal;
    });
    refresh(cx);
    assert!(!drawn(cx, "tabs-header"), "the tabs are on top");
    let hide = hide_label("sidebar.network");
    let at = bounds(cx, "network-header").center();
    right_click(cx, at);
    // The last of the sections without the tabs: it only moves up.
    assert_eq!(menu(&ws, cx), Some(heading_menu(&hide, true, false)));
    pick(&ws, cx, &hide);
    assert_eq!(current(cx).hidden_sections, vec![SidebarSection::Network]);
    assert!(!drawn(cx, "network-header"));
}

/// A spot on the places list's scrollbar `from_bottom` above its lower end: right of the rows,
/// short of the sidebar's edge.
fn places_track(cx: &mut VisualTestContext, from_bottom: Pixels) -> gpui::Point<Pixels> {
    let frame = bounds(cx, "sidebar-places-frame");
    point(frame.right() + px(2.), frame.bottom() - from_bottom)
}

/// The places list has the tab list's scrollbar (#427): nothing is there while the places fit, and
/// once they don't a press below the thumb pages down and the thumb can be dragged.
#[gpui::test]
fn the_places_list_has_a_scrollbar_once_it_overflows(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let overflow = |ws: &Entity<Workspace>, cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_overflow())
    };
    let offset = |ws: &Entity<Workspace>, cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_offset())
    };
    // Fits: no scrollbar to take the press.
    assert!(overflow(&ws, cx) < px(1.), "the places fit");
    let at = places_track(cx, px(8.));
    click(cx, at);
    assert_eq!(offset(&ws, cx), px(0.));

    change(cx, |st| {
        st.pinned = (0..30).map(|i| p(&format!("p{i:02}"))).collect();
    });
    refresh(cx);
    let max = overflow(&ws, cx);
    assert!(max > px(40.), "the places scroll");
    // A press below the thumb pages down.
    let at = places_track(cx, px(8.));
    click(cx, at);
    assert!(offset(&ws, cx) < px(-40.), "paged down");

    // The thumb dragged: from the top of the list to its end.
    ws.update(cx, |ws, cx| {
        ws.sidebar()
            .update(cx, |sidebar, cx| sidebar.scroll_places(px(0.), cx));
    });
    refresh(cx);
    let frame = bounds(cx, "sidebar-places-frame");
    let grab = point(frame.right() + px(2.), frame.top() + px(3.));
    cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
    let to = point(grab.x, frame.bottom());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(
        (offset(&ws, cx) + max).abs() < px(1.),
        "dragged to the end: {:?} of {max:?}",
        offset(&ws, cx)
    );
}

/// Every heading has its icon, centered on a row as tall as the sidebar's rows in each density,
/// Home's row has the same look, and no hairline parts one place from the next: the only line is
/// the one between the places and the tabs.
#[gpui::test]
fn section_headings_have_an_icon_and_follow_the_density(cx: &mut TestAppContext) {
    use crate::settings::Density;
    let (_ws, cx) = window(cx);
    change(cx, |st| st.pinned = vec![p("c")]);
    refresh(cx);
    let headings = [
        "open-home",
        "pin-list-label",
        "this-pc-header",
        "network-header",
        "tabs-header",
    ];
    for density in [Density::Compact, Density::Standard, Density::Comfortable] {
        change(cx, move |st| st.density = density);
        refresh(cx);
        let row = crate::theme::h_row_side();
        for id in headings {
            let heading = bounds(cx, id);
            assert_eq!(heading.size.height, row, "{density:?}: {id} is a row tall");
            let icon = bounds(cx, &format!("{id}-icon"));
            assert_eq!(icon.size.height, crate::theme::icon(), "{density:?}: {id}");
            assert!(
                (icon.center().y - heading.center().y).abs() < px(1.),
                "{density:?}: {id}'s icon is centered: {icon:?} in {heading:?}"
            );
            assert!(
                icon.left() >= heading.left() && icon.right() < heading.center().x,
                "{density:?}: {id}'s icon comes first"
            );
        }
        let left = bounds(cx, "pin-list-label-icon").left();
        assert_eq!(bounds(cx, "open-home-icon").left(), left, "{density:?}");
        for id in headings {
            assert!(!drawn(cx, &format!("{id}-rule")), "{density:?}: {id}");
        }
        assert!(drawn(cx, "sidebar-split"), "the line above the tabs");
    }

    // The tabs between the places: a line on each side of them, and still none among the places.
    change(cx, |st| {
        st.sidebar_order = ["home", "favorites", "tabs", "this_pc", "network"]
            .map(String::from)
            .to_vec();
    });
    refresh(cx);
    assert!(drawn(cx, "sidebar-split") && drawn(cx, "this-pc-header-rule"));
    assert!(!drawn(cx, "pin-list-label-rule") && !drawn(cx, "network-header-rule"));
}

/// The Shelf hides from its row's menu, and only the section: what it holds stays, and the empty
/// space's menu shows it again.
#[gpui::test]
fn the_shelf_hides_and_comes_back(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let held = vec![(p("a"), true), (p("b"), true)];
    cx.update(|_, cx| {
        crate::shelf::ShelfStore::global(cx).update(cx, |s, cx| s.add(held, cx));
    });
    refresh(cx);
    let hide = hide_label("shelf.title");
    let shelf = t!("shelf.title").into_owned();
    let held_count = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| crate::shelf::ShelfStore::global(cx).read(cx).shelf().len())
    };
    assert!(drawn(cx, "shelf-row"), "shown by default");
    assert_eq!(held_count(cx), 2);

    let at = bounds(cx, "shelf-row").center();
    right_click(cx, at);
    let rows = labels(cx).expect("the Shelf row has a menu");
    assert!(rows.contains(&hide), "{rows:?}");
    // In the bottom row, from which it can go up among the sections (#1028).
    assert!(
        rows.contains(&t!("layout.to_list").into_owned()),
        "{rows:?}"
    );
    pick(&ws, cx, &hide);
    assert_eq!(current(cx).hidden_sections, vec![SidebarSection::Shelf]);
    assert!(!drawn(cx, "shelf-row"), "gone");
    assert!(drawn(cx, "this-pc-header"), "the other sections stay");
    assert_eq!(held_count(cx), 2, "what it holds stays");

    show_again(&ws, cx, "tab-list-end", &shelf);
    assert!(current(cx).hidden_sections.is_empty());
    assert!(drawn(cx, "shelf-row"), "back");
    assert_eq!(held_count(cx), 2);
}

/// The Shelf is its own switch: hiding Favorites leaves it, and hiding it leaves Favorites.
#[gpui::test]
fn the_shelf_and_favorites_hide_apart(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| st.pinned = vec![p("c")]);
    change(cx, |st| st.set_hidden(SidebarSection::Favorites, true));
    refresh(cx);
    assert!(drawn(cx, "shelf-row"));
    change(cx, |st| {
        st.set_hidden(SidebarSection::Favorites, false);
        st.set_hidden(SidebarSection::Shelf, true);
    });
    refresh(cx);
    assert!(!drawn(cx, "shelf-row") && drawn(cx, "pin-row-0"));
}

/// #686: Home at the top and Settings at the bottom start where the headings and the tabs do, so
/// their icons and text sit on the same line down the whole sidebar.
#[gpui::test]
fn home_and_settings_line_up_with_the_headings_and_tabs(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| st.pinned = vec![p("c")]);
    refresh(cx);
    let edge = bounds(cx, "pin-list-label").left();
    for id in [
        "open-home",
        "open-settings",
        "this-pc-header",
        "tabs-header",
        "tab-0",
    ] {
        assert_eq!(
            bounds(cx, id).left(),
            edge,
            "{id} starts on the headings' line"
        );
    }
}
