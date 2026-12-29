// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the user's own submenus of the context menus, "groups" in Settings (#218): made,
//! filled, renamed and taken apart on the menu order's page with the mouse and the keyboard, what
//! a screen reader is told of them, and how the menus show them.

use gpui::{Modifiers, MouseButton, point, px, size};

use super::menu_customize::{
    change, drag, drawn, highlight, keyboard_on, labels_at, menu_order_page, on_row, reads,
    refresh, row_of, told, wait_level, wait_more_options,
};
use super::*;
use crate::settings::Settings;
use crate::shell::ShellMenuEntry;

/// The layout as built with a group `Tools` of `rows` in the place of the first of them.
fn with_group(rows: &[&str]) -> Vec<String> {
    let mut layout: Vec<String> = Vec::new();
    for token in crate::menu_layout::DEFAULT {
        if rows.first() == Some(&token) {
            layout.push("group:1:Tools".into());
            layout.extend(rows.iter().map(ToString::to_string));
            layout.push("/group".into());
        } else if token == "-" || !rows.contains(&token) {
            layout.push(token.to_owned());
        }
    }
    layout
}

/// What is in the group `key` in the stored layout, lines as "-".
fn inside(s: &Settings, key: &str) -> Vec<String> {
    let begins = format!("{key}:");
    s.menu_layout
        .iter()
        .skip_while(|t| !t.starts_with(&begins))
        .skip(1)
        .take_while(|t| *t != "/group")
        .cloned()
        .collect()
}

/// The page with a group of Add to Shelf and Copy path in it.
fn page_with_group(cx: &mut TestAppContext) -> &mut VisualTestContext {
    let cx = menu_order_page(cx);
    change(cx, |s| s.menu_layout = with_group(&["shelf", "copy_path"]));
    refresh(cx);
    cx
}

fn row_text(name: &str, count: usize) -> String {
    t!("menuorder.group_row", name = name, count = count).into_owned()
}

/// "Add group" puts one above "More options" with its name ready to be typed over, open beside its
/// row; while there is none the page has no place for one. Esc keeps the name, F2 and "Rename"
/// change it, and nothing typed leaves it.
#[gpui::test]
fn a_group_is_added_and_named(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    assert!(cx.debug_bounds("menu-editor-group").is_none());
    let (menu, tray) = (
        drawn(cx, "menu-editor-menu"),
        drawn(cx, "menu-editor-hidden"),
    );
    assert!(tray.left() > menu.right());

    let add = drawn(cx, "menu-editor-add-group");
    cx.simulate_click(add.center(), Modifiers::none());
    refresh(cx);
    assert_eq!(
        reads(cx),
        Some(t!("menuorder.group_name").into_owned()),
        "the keyboard is in its name"
    );
    cx.simulate_input("Tools");
    cx.simulate_keystrokes("enter");
    refresh(cx);
    let s = settings(cx);
    assert!(
        s.menu_layout.iter().any(|t| t == "group:1:Tools"),
        "{:?}",
        s.menu_layout
    );
    assert_eq!(reads(cx), Some(row_text("Tools", 0)), "on its row");
    assert!(
        told(cx, &t!("menuorder.group_keys")),
        "the first group's keys"
    );
    let row = drawn(cx, "menu-editor entry group:1");
    let more = drawn(cx, "menu-editor entry more_options");
    assert!(row.bottom() <= more.top(), "above More options");
    // Beside its row, between the menu and the box.
    let (menu, group, tray) = (
        drawn(cx, "menu-editor-menu"),
        drawn(cx, "menu-editor-group"),
        drawn(cx, "menu-editor-hidden"),
    );
    assert!(group.left() < menu.right() && group.left() > menu.center().x);
    assert!(group.right() < tray.left());
    assert!(group.top() >= menu.top() && group.top() <= row.top());
    assert!(cx.debug_bounds("menu-editor-group-empty").is_some());

    cx.simulate_keystrokes("f2");
    refresh(cx);
    cx.simulate_input("Other");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert_eq!(reads(cx), Some(row_text("Tools", 0)), "Esc keeps the name");
    let rename = drawn(cx, "menu-editor-group-rename");
    cx.simulate_click(rename.center(), Modifiers::none());
    refresh(cx);
    cx.simulate_keystrokes("ctrl-a backspace enter");
    refresh(cx);
    assert_eq!(
        reads(cx),
        Some(row_text("Tools", 0)),
        "a name it has to have"
    );
    // Only the window in front is told that the keyboard left something.
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("f2");
    assert_eq!(reads(cx), Some(t!("menuorder.group_name").into_owned()));
    cx.simulate_input("My tools");
    // Going elsewhere keeps what is typed.
    on_row(cx, "menu-editor entry open");
    let layout = settings(cx).menu_layout;
    assert!(
        layout.iter().any(|t| t == "group:1:My tools"),
        "{layout:?}, {:?} has the keyboard",
        reads(cx)
    );
    // Both names, and the group.
    cx.simulate_keystrokes("ctrl-z ctrl-z ctrl-z");
    refresh(cx);
    assert!(settings(cx).menu_layout.is_empty(), "as built again");
    assert!(cx.debug_bounds("menu-editor-group").is_none());
    assert!(reads(cx).is_some(), "the keyboard is still on the page");
}

/// In a window the menu is taller than, a row held at the edge of the page scrolls it to a place
/// out of view, and a new group is brought into view with what is under it.
#[gpui::test]
fn a_page_taller_than_the_window_scrolls_for_a_drag_and_to_a_new_group(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let height = px(600.);
    cx.simulate_resize(size(px(1400.), height));
    refresh(cx);
    let from = drawn(cx, "menu-editor entry open").center();
    let edge = point(from.x, height - px(20.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    for at in [from + point(px(8.), px(2.)), edge] {
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
    }
    for _ in 0..20 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        refresh(cx);
    }
    let menu = drawn(cx, "menu-editor-menu");
    assert!(menu.top() < px(0.), "scrolled down: {menu:?}");
    let layout = settings(cx).menu_layout;
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(edge, MouseButton::Left, Modifiers::none());
    refresh(cx);
    assert_eq!(settings(cx).menu_layout, layout, "Esc ends the drag");

    // The row picked up has the keyboard; "Add group" is next.
    cx.simulate_keystrokes("tab");
    refresh(cx);
    let add = drawn(cx, "menu-editor-add-group");
    assert!(add.top() > px(0.), "back in view: {add:?}");
    cx.simulate_click(add.center(), Modifiers::none());
    refresh(cx);
    let (field, tools) = (
        drawn(cx, "menu-editor-group-name"),
        drawn(cx, "menu-editor-group-tools"),
    );
    assert!(field.top() > px(0.) && field.bottom() < height, "{field:?}");
    assert!(tools.bottom() < height, "{tools:?}");
    // Narrow, the text over the menu keeps its width: the buttons go under it.
    cx.simulate_resize(size(px(820.), px(3000.)));
    refresh(cx);
    let (text, add) = (
        drawn(cx, "menu-editor-shared"),
        drawn(cx, "menu-editor-add-group"),
    );
    assert!(text.size.width > px(100.), "{text:?}");
    assert!(add.top() >= text.bottom(), "{add:?}");
}

/// A row let go on a group goes into it, near its edges above or below it, and dragged out it is in
/// the menu, in the box or among the icons again. What has to stay in the menu isn't taken, and why
/// is said.
#[gpui::test]
fn rows_are_dragged_into_a_group_and_out_of_it(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    let group = "menu-editor entry group:1";
    let (from, to) = (drawn(cx, "menu-editor entry reveal"), drawn(cx, group));
    drag(cx, from, to);
    assert_eq!(
        inside(&settings(cx), "group:1"),
        ["shelf", "copy_path", "reveal"]
    );
    // Between two rows of it.
    let (from, to) = (
        drawn(cx, "menu-editor entry pin"),
        drawn(cx, "menu-editor entry copy_path"),
    );
    let upper = gpui::Bounds::new(to.origin, gpui::size(to.size.width, px(4.)));
    drag(cx, from, upper);
    assert_eq!(
        inside(&settings(cx), "group:1"),
        ["shelf", "pin", "copy_path", "reveal"]
    );
    // The group's upper edge: above it, not into it.
    let (from, to) = (drawn(cx, "menu-editor entry properties"), drawn(cx, group));
    let edge = gpui::Bounds::new(to.origin, gpui::size(to.size.width, px(4.)));
    drag(cx, from, edge);
    assert_eq!(inside(&settings(cx), "group:1").len(), 4);
    assert!(drawn(cx, "menu-editor entry properties").top() < drawn(cx, group).top());

    // Out of it: into the menu, and into the box.
    let (from, to) = (
        drawn(cx, "menu-editor entry pin"),
        drawn(cx, "menu-editor entry properties"),
    );
    drag(cx, from, to);
    assert_eq!(
        reads(cx),
        Some(t!("sidebar.add_favorite").into_owned()),
        "the keyboard goes with it"
    );
    let (from, to) = (
        drawn(cx, "menu-editor entry reveal"),
        drawn(cx, "menu-editor-hidden"),
    );
    drag(cx, from, to);
    let s = settings(cx);
    assert_eq!(s.menu_hidden, ["reveal"]);
    assert!(!inside(&s, "group:1").contains(&"pin".to_owned()));
    // Back from the box into the group.
    let (from, to) = (drawn(cx, "menu-editor hidden reveal"), drawn(cx, group));
    drag(cx, from, to);
    let s = settings(cx);
    assert!(s.menu_hidden.is_empty());
    assert_eq!(
        inside(&s, "group:1").last().map(String::as_str),
        Some("reveal")
    );

    // Open is always in the menu itself: held over the open group it isn't taken.
    let (from, to) = (
        drawn(cx, "menu-editor entry open"),
        drawn(cx, "menu-editor entry copy_path"),
    );
    cx.simulate_mouse_down(from.center(), MouseButton::Left, Modifiers::none());
    for at in [from.center() + point(px(8.), px(2.)), to.center()] {
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
    }
    assert!(cx.debug_bounds("menu-editor-main-only").is_some());
    assert!(cx.debug_bounds("menu-editor-drop-line").is_none());
    let before = settings(cx).menu_layout;
    cx.simulate_mouse_up(to.center(), MouseButton::Left, Modifiers::none());
    refresh(cx);
    assert_eq!(settings(cx).menu_layout, before);
    assert!(cx.debug_bounds("menu-editor-main-only").is_none());
}

/// The icon row's buttons can't be turned off, so they are never in a group: let go on one, a button
/// is a row next to it, and goes back into the icon row.
#[gpui::test]
fn an_icon_let_go_on_a_group_is_a_row_next_to_it(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    let (from, to) = (
        drawn(cx, "menu-editor icon 0"),
        drawn(cx, "menu-editor entry group:1"),
    );
    drag(cx, from, to);
    assert_eq!(inside(&settings(cx), "group:1"), ["shelf", "copy_path"]);
    let (from, to) = (
        drawn(cx, "menu-editor entry cut"),
        drawn(cx, "menu-editor icon 0"),
    );
    assert!(from.top() < drawn(cx, "menu-editor entry more_options").top());
    drag(cx, from, to);
    assert!(
        cx.debug_bounds("menu-editor entry cut").is_none(),
        "a button again"
    );
}

/// In a narrow window the menu gives way to the group beside it, and its icon buttons stay in it.
#[gpui::test]
fn the_icon_buttons_stay_in_a_narrow_menu(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    let wide = drawn(cx, "menu-editor-menu").size.width;
    cx.simulate_resize(size(px(700.), px(900.)));
    refresh(cx);
    let menu = drawn(cx, "menu-editor-menu");
    assert!(menu.size.width < wide, "{menu:?} beside {wide:?}");
    let last = (0..)
        .map_while(|ix| cx.debug_bounds(format!("menu-editor icon {ix}").leak()))
        .last()
        .expect("icon buttons");
    assert!(last.right() <= menu.right(), "{last:?} in {menu:?}");
}

/// One group is open at a time, the menu and the box staying where they are: a click opens
/// another, and so does a drag held over its row as long as over any place that opens.
#[gpui::test]
fn a_group_opens_for_a_click_and_for_a_drag_held_over_it(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    change(cx, |s| {
        let more = s.menu_layout.iter().position(|t| t == "more_options");
        let at = more.unwrap();
        let two = ["group:2:Two", "properties", "/group"].map(str::to_owned);
        s.menu_layout.retain(|t| t != "properties");
        s.menu_layout.splice(at - 1..at - 1, two);
    });
    refresh(cx);
    let places = |cx: &mut VisualTestContext| {
        ["menu-editor-menu", "menu-editor-hidden"].map(|part| drawn(cx, part).origin)
    };
    let at_first = places(cx);
    assert!(
        cx.debug_bounds("menu-editor entry shelf").is_some(),
        "the first is open"
    );
    on_row(cx, "menu-editor entry group:2");
    assert!(cx.debug_bounds("menu-editor entry properties").is_some());
    assert!(
        cx.debug_bounds("menu-editor entry shelf").is_none(),
        "one at a time"
    );
    assert_eq!(places(cx), at_first);

    let (from, to) = (
        drawn(cx, "menu-editor entry pin"),
        drawn(cx, "menu-editor entry group:1"),
    );
    cx.simulate_mouse_down(from.center(), MouseButton::Left, Modifiers::none());
    for at in [from.center() + point(px(8.), px(2.)), to.center()] {
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
    }
    assert!(cx.debug_bounds("menu-editor entry shelf").is_none());
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    refresh(cx);
    let row = drawn(cx, "menu-editor entry shelf");
    let upper = row.origin + point(px(20.), px(3.));
    cx.simulate_mouse_move(upper, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    cx.simulate_mouse_up(upper, MouseButton::Left, Modifiers::none());
    refresh(cx);
    assert_eq!(
        inside(&settings(cx), "group:1"),
        ["pin", "shelf", "copy_path"]
    );
}

/// A click on the row of the open group closes it, the menu and the box staying where they are, and
/// one more opens it again. While it is closed its keys are still there, "Add separator" puts none
/// into it, and a drag held over it opens it. A screen reader closes and opens it too, the keyboard
/// going to its row, and so does Left there.
#[gpui::test]
fn a_group_closes_for_a_second_click(cx: &mut TestAppContext) {
    const GROUP: &str = "menu-editor entry group:1";
    let cx = page_with_group(cx);
    let places = |cx: &mut VisualTestContext| {
        ["menu-editor-menu", "menu-editor-hidden", GROUP].map(|part| drawn(cx, part))
    };
    let open = |cx: &mut VisualTestContext| {
        refresh(cx);
        let is_open = cx.debug_bounds("menu-editor-group").is_some();
        assert_eq!(
            cx.debug_bounds("menu-editor-group-tools").is_some(),
            is_open
        );
        let name = row_text("Tools", inside(&settings(cx), "group:1").len());
        let told = screen::Screen::read(cx).named(&name).expanded();
        assert_eq!(told, Some(is_open));
        is_open
    };
    let at_first = places(cx);
    assert!(open(cx), "from the start");
    on_row(cx, GROUP);
    assert!(!open(cx), "closed by a click");
    assert_eq!(places(cx), at_first);
    on_row(cx, GROUP);
    assert!(open(cx), "and opened by the next");
    assert_eq!(places(cx), at_first);

    // Closed from inside it.
    cx.simulate_keystrokes("right");
    assert_eq!(reads(cx), Some(t!("menu.add_to_shelf").into_owned()));
    screen::collapse(cx, &row_text("Tools", 2));
    assert!(!open(cx));
    assert_eq!(reads(cx), Some(row_text("Tools", 2)));
    screen::expand(cx, &row_text("Tools", 2));
    assert!(open(cx));
    cx.simulate_keystrokes("left");
    assert!(!open(cx));
    let add = drawn(cx, "menu-editor-add-line");
    cx.simulate_click(add.center(), Modifiers::none());
    refresh(cx);
    assert_eq!(inside(&settings(cx), "group:1"), ["shelf", "copy_path"]);

    // The next row put into it opens it.
    on_row(cx, "menu-editor entry pin");
    cx.simulate_keystrokes("alt-right");
    assert!(open(cx));
    assert_eq!(
        inside(&settings(cx), "group:1"),
        ["shelf", "copy_path", "pin"]
    );
    on_row(cx, GROUP);
    assert!(!open(cx));
    let (from, to) = (drawn(cx, "menu-editor entry open_with"), drawn(cx, GROUP));
    cx.simulate_mouse_down(from.center(), MouseButton::Left, Modifiers::none());
    for at in [from.center() + point(px(8.), px(2.)), to.center()] {
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
    }
    assert!(!open(cx));
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    assert!(open(cx), "held over it");
    cx.simulate_mouse_up(to.center(), MouseButton::Left, Modifiers::none());
}

/// The keyboard alone: Right goes into a group, the arrows along it, Alt with them moves the row,
/// Left goes back; Alt+Right puts a row into the group and Alt+Left takes it out, the keyboard
/// staying on it. A screen reader reads the group with how much is in it, whether it is open, and
/// what happened.
#[gpui::test]
fn groups_are_used_from_the_keyboard(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    let (shelf, copy_path, pin, open) = (
        t!("menu.add_to_shelf").into_owned(),
        t!("menu.copy_path").into_owned(),
        t!("sidebar.add_favorite").into_owned(),
        t!("menu.open").into_owned(),
    );
    // Closed, and open again.
    on_row(cx, "menu-editor entry group:1");
    on_row(cx, "menu-editor entry group:1");
    assert_eq!(reads(cx), Some(row_text("Tools", 2)));
    let screen = screen::Screen::read(cx);
    assert_eq!(screen.focused().unwrap().expanded(), Some(true));

    cx.simulate_keystrokes("right");
    refresh(cx);
    let (role, first, list) = keyboard_on(cx);
    assert_eq!((role.as_str(), list.as_str()), ("ListItem", "Tools"));
    assert_eq!(first, shelf);
    cx.simulate_keystrokes("down");
    assert_eq!(reads(cx).as_deref(), Some(copy_path.as_str()));
    cx.simulate_keystrokes("alt-up");
    assert_eq!(inside(&settings(cx), "group:1"), ["copy_path", "shelf"]);
    assert_eq!(reads(cx).as_deref(), Some(copy_path.as_str()));
    assert!(told(cx, &crate::key_reorder::position_text(0, 2)));
    cx.simulate_keystrokes("left");
    assert_eq!(reads(cx), Some(row_text("Tools", 2)));
    cx.simulate_keystrokes("enter");
    assert_eq!(reads(cx).as_deref(), Some(copy_path.as_str()));

    // Out, right below the group, and in again.
    cx.simulate_keystrokes("alt-left");
    assert_eq!(inside(&settings(cx), "group:1"), ["shelf"]);
    assert_eq!(reads(cx).as_deref(), Some(copy_path.as_str()));
    assert!(told(cx, &t!("menuorder.group_out", name = "Tools")));
    cx.simulate_keystrokes("up");
    assert_eq!(reads(cx), Some(row_text("Tools", 1)), "right below it");
    cx.simulate_keystrokes("down alt-right");
    assert_eq!(inside(&settings(cx), "group:1"), ["shelf", "copy_path"]);
    assert_eq!(reads(cx).as_deref(), Some(copy_path.as_str()));
    assert!(told(cx, &t!("menuorder.group_in", name = "Tools")));

    // From above the group too, which is then the nearest; what stays in the menu says so.
    on_row(cx, "menu-editor entry pin");
    cx.simulate_keystrokes("alt-right");
    assert_eq!(reads(cx).as_deref(), Some(pin.as_str()));
    assert_eq!(
        inside(&settings(cx), "group:1"),
        ["shelf", "copy_path", "pin"]
    );
    on_row(cx, "menu-editor entry open");
    cx.simulate_keystrokes("alt-right");
    assert_eq!(reads(cx).as_deref(), Some(open.as_str()));
    assert!(told(cx, &t!("menuorder.main_only")));
    // Not Back: the page is still there.
    cx.simulate_keystrokes("alt-left");
    refresh(cx);
    assert!(cx.debug_bounds("menu-editor-menu").is_some());

    // The last row put into the box: the keyboard is on the group.
    change(cx, |s| s.menu_layout = with_group(&["shelf"]));
    refresh(cx);
    on_row(cx, "menu-editor entry shelf");
    cx.simulate_keystrokes("space");
    assert_eq!(settings(cx).menu_hidden, ["shelf"]);
    assert_eq!(reads(cx), Some(row_text("Tools", 0)));
    // Nothing to go to: why is said.
    cx.simulate_keystrokes("right");
    assert_eq!(reads(cx), Some(row_text("Tools", 0)));
    assert!(told(cx, &t!("menuorder.group_elsewhere")));
}

/// What a screen reader makes of the page: the keys are told once, of the page and not again of
/// each list the keyboard goes into; a row that is moved is still the same one, where it would
/// else read the name of the row that takes its place; its place in its list is told, counted as
/// Windows is told it (from 0, their number of the list); and so is a change taken back.
#[gpui::test]
fn a_screen_reader_is_told_the_keys_once_and_the_places_of_the_rows(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    let place = |cx: &mut VisualTestContext| {
        refresh(cx);
        let screen = screen::Screen::read(cx);
        let row = screen.focused().expect("a row has the keyboard");
        let list = row.parent().expect("it is in a list");
        let row = row.json();
        (
            row["accesskit_id"].clone(),
            row["aria"]["position_in_set"].as_u64(),
            list.json()["aria"]["size_of_set"].as_u64(),
        )
    };
    on_row(cx, "menu-editor entry group:1");
    let screen = screen::Screen::read(cx);
    let title = t!("menuorder.title");
    let keys = t!("menuorder.group_keys");
    let told_keys: Vec<screen::Node<'_>> = screen
        .in_order()
        .into_iter()
        .filter(|n| n.description().contains(&*keys))
        .collect();
    assert_eq!(told_keys.len(), 1);
    assert_eq!(
        (told_keys[0].role(), told_keys[0].label()),
        ("Group", &*title)
    );

    cx.simulate_keystrokes("right down");
    let (row, at, count) = place(cx);
    assert_eq!((at, count), (Some(1), Some(2)));
    cx.simulate_keystrokes("alt-up");
    assert_eq!(place(cx), (row, Some(0), Some(2)), "the same row, moved");

    // In the menu itself too, and its icon row.
    for row in ["menu-editor entry open", "menu-editor icon 0"] {
        on_row(cx, row);
        let (id, from, count) = place(cx);
        cx.simulate_keystrokes("alt-down");
        let (now, to, still) = place(cx);
        assert_eq!((now, still), (id, count), "{row}");
        assert_ne!(to, from, "{row}");
        assert!(to < count, "{row}");
    }

    for _ in 0..3 {
        cx.simulate_keystrokes("ctrl-z");
        refresh(cx);
        assert!(told(cx, &t!("menu.undo")));
    }
    assert_eq!(inside(&settings(cx), "group:1"), ["shelf", "copy_path"]);
    cx.simulate_keystrokes("ctrl-z");
    refresh(cx);
    assert!(told(cx, &t!("undo.nothing")));
}

/// Tab goes from the menu's row to the group's, then what can be done with the group, and the
/// separator's button after them; a separator is added in the group when the keyboard was there.
#[gpui::test]
fn tab_goes_through_the_group_and_a_separator_goes_into_it(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    on_row(cx, "menu-editor entry open");
    let mut names = Vec::new();
    for _ in 0..4 {
        cx.simulate_keystrokes("tab");
        refresh(cx);
        names.push(keyboard_on(cx).1);
    }
    assert_eq!(
        names,
        [
            t!("menu.add_to_shelf").into_owned(),
            t!("menu.rename").into_owned(),
            t!("menuorder.group_apart").into_owned(),
            t!("menuorder.add_group").into_owned(),
        ]
    );
    on_row(cx, "menu-editor entry shelf");
    let add = drawn(cx, "menu-editor-add-line");
    cx.simulate_click(add.center(), Modifiers::none());
    refresh(cx);
    assert_eq!(
        inside(&settings(cx), "group:1"),
        ["shelf", "-", "copy_path"]
    );
    let line = drawn(cx, "menu-editor group-line 1");
    let tray = drawn(cx, "menu-editor-hidden");
    drag(cx, line, tray);
    assert_eq!(inside(&settings(cx), "group:1"), ["shelf", "copy_path"]);
}

/// "Ungroup" leaves what was in the group in its place, the keyboard on the first of it. Turned
/// off, a group goes with all that is in it, and comes back so.
#[gpui::test]
fn a_group_is_taken_apart_and_hidden_whole(cx: &mut TestAppContext) {
    let cx = page_with_group(cx);
    // Closed, and open again.
    on_row(cx, "menu-editor entry group:1");
    on_row(cx, "menu-editor entry group:1");
    cx.simulate_keystrokes("space");
    refresh(cx);
    assert_eq!(settings(cx).menu_hidden, ["group:1"]);
    assert!(cx.debug_bounds("menu-editor-group").is_none());
    assert!(cx.debug_bounds("menu-editor entry shelf").is_none());
    on_row(cx, "menu-editor hidden group:1");
    assert_eq!(reads(cx).as_deref(), Some("Tools"));
    cx.simulate_keystrokes("space");
    refresh(cx);
    assert!(settings(cx).menu_hidden.is_empty());
    assert_eq!(inside(&settings(cx), "group:1"), ["shelf", "copy_path"]);

    let apart = drawn(cx, "menu-editor-group-apart");
    cx.simulate_click(apart.center(), Modifiers::none());
    refresh(cx);
    let s = settings(cx);
    assert!(
        !s.menu_layout
            .iter()
            .any(|t| t.starts_with("group:") || t == "/group"),
        "{:?}",
        s.menu_layout
    );
    assert_eq!(reads(cx), Some(t!("menu.add_to_shelf").into_owned()));
    assert!(told(cx, &t!("menuorder.group_apart_done", name = "Tools")));
    assert!(cx.debug_bounds("menu-editor-group").is_none());
}

/// Every group is on the page for every kind of menu, also one with nothing for that kind, which
/// says so and takes what is dragged to it.
#[gpui::test]
fn a_group_with_nothing_for_a_menu_says_so(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    // Only in a folder's empty space.
    change(cx, |s| s.menu_layout = with_group(&["view"]));
    refresh(cx);
    assert!(cx.debug_bounds("menu-editor-group-empty").is_some());
    let labels: Vec<String> = screen::Screen::read(cx)
        .nodes()
        .map(|n| n.label().to_owned())
        .collect();
    assert!(labels.contains(&row_text("Tools", 0)), "{labels:?}");
    let (from, to) = (
        drawn(cx, "menu-editor entry shelf"),
        drawn(cx, "menu-editor-group-empty"),
    );
    drag(cx, from, to);
    assert_eq!(inside(&settings(cx), "group:1"), ["view", "shelf"]);
    assert!(cx.debug_bounds("menu-editor-group-empty").is_none());
}

/// The menus show a group as a submenu with the rows the menu has of it, the arrows and Enter
/// working in it; one with none isn't there, nor one turned off.
#[gpui::test]
fn the_menus_show_a_group_as_a_submenu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\g", vec![dir("docs"), file("a.txt", 1)]);
    let fake = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&fake), r"C:\g");
    wait_until(cx, &view, "load", loaded(r"C:\g"));
    let copy_path = t!("menu.copy_path").into_owned();
    let shelf = t!("menu.add_to_shelf").into_owned();
    change(cx, |s| {
        s.menu_layout = with_group(&["shelf", "-", "view", "-", "copy_path"]);
    });
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(labels.contains(&"Tools ›".to_owned()), "{labels:?}");
    assert!(!labels.contains(&copy_path), "{labels:?}");
    highlight(cx, "Tools");
    cx.simulate_keystrokes("right");
    assert_eq!(
        labels_at(&view, cx, 1),
        [shelf, "—".to_owned(), copy_path.clone()]
    );
    cx.simulate_keystrokes("down enter");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    wait_shell("copy path", || fake.clipboard_text.lock().is_some());

    // Turned off, and with only what this menu hasn't.
    change(cx, |s| s.menu_hidden = vec!["group:1".into()]);
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&"Tools ›".to_owned()), "{labels:?}");
    assert!(!labels.contains(&copy_path), "{labels:?}");
    cx.simulate_keystrokes("escape");
    change(cx, |s| {
        s.menu_hidden.clear();
        s.menu_layout = with_group(&["view"]);
    });
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&"Tools ›".to_owned()), "{labels:?}");
}

/// Pinned commands of other programs go into a group too, there from the start or once they are
/// read: a group with only such a command is in the menu while the command is. A submenu among
/// them fills as it opens, the keyboard in it, and its rows run.
#[gpui::test]
fn pinned_commands_are_in_a_group(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\g", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.lazy_submenus.lock() = vec![(
        "Give access to".into(),
        vec![ShellMenuEntry::Item {
            access: None,
            id: 30,
            verb: None,
            label: "Remove access".into(),
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        }],
    )];
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\g");
    wait_until(cx, &view, "load", loaded(r"C:\g"));
    change(cx, |s| {
        s.menu_pinned = vec!["Send to".into(), "Give access to".into()];
        let mut layout = with_group(&["shelf"]);
        let end = layout.iter().position(|t| t == "/group").unwrap();
        layout.insert(end, "pin:Send to".into());
        let more = layout.iter().position(|t| t == "more_options").unwrap();
        let only = ["group:2:Only", "pin:Give access to", "/group"].map(str::to_owned);
        layout.splice(more..more, only);
        s.menu_layout = layout;
    });
    right_click(&view, cx, Some(0));
    wait_more_options(&view, cx);
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&"Send to ›".to_owned()), "{labels:?}");
    let more = row_of(&view, cx, &format!("{} ›", t!("menu.more_options")));
    assert_eq!(labels[more - 1], "Only ›", "{labels:?}");
    highlight(cx, "Tools");
    cx.simulate_keystrokes("right");
    assert_eq!(
        labels_at(&view, cx, 1),
        [t!("menu.add_to_shelf").into_owned(), "Send to ›".to_owned()]
    );
    cx.simulate_keystrokes("left");

    highlight(cx, "Only");
    cx.simulate_keystrokes("right");
    assert_eq!(labels_at(&view, cx, 1), ["Give access to ›"]);
    cx.simulate_keystrokes("right");
    wait_level(&view, cx, 2, &["Remove access"]);
    let session = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().shell_state().1
        })
        .unwrap();
    cx.simulate_keystrokes("enter");
    wait_shell("ran the command in the group", || {
        !shell.shell_invoked.lock().is_empty()
    });
    assert_eq!(*shell.shell_invoked.lock(), [(session, 30)]);

    // Unpinned while the menu is open: the group with nothing left goes.
    right_click(&view, cx, Some(0));
    wait_more_options(&view, cx);
    view.update(cx, |v, cx| v.toggle_shell_pin("Give access to", cx));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&"Only ›".to_owned()), "{labels:?}");
    assert!(labels.contains(&"Tools ›".to_owned()), "{labels:?}");
    view.update(cx, |v, cx| v.toggle_shell_pin("Send to", cx));
    highlight(cx, "Tools");
    cx.simulate_keystrokes("right");
    assert_eq!(
        labels_at(&view, cx, 1),
        [t!("menu.add_to_shelf").into_owned()]
    );
}
