// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the context menu as customized in Settings › Context menu: the shorter New
//! entries (#190), the layout arranged on the menu order's page (#263, #1431, #823) and whole
//! Windows submenus pinned to the main menu (#88).

use gpui::{Bounds, Modifiers, MouseButton, Pixels, point, px, size};

pub(super) use super::kit::{bounds as drawn, change, refresh};
use super::*;
use crate::settings::Settings;
use crate::shell::ShellMenuEntry;

/// Drags the element drawn at `from` to the middle of `to`, as the mouse does.
pub(super) fn drag(cx: &mut VisualTestContext, from: Bounds<Pixels>, to: Bounds<Pixels>) {
    cx.simulate_mouse_down(from.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from.center() + point(px(8.), px(-2.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    cx.simulate_mouse_move(to.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    cx.simulate_mouse_up(to.center(), MouseButton::Left, Modifiers::none());
    refresh(cx);
}

/// Where entry `key` is in the layout `s` has: what decides where its rows are drawn.
fn place_of(s: &Settings, key: &str) -> usize {
    crate::menu_layout::resolve(&s.menu_layout, &[], &s.menu_pinned)
        .iter()
        .position(|t| t.key() == Some(key))
        .unwrap_or_else(|| panic!("{key} in the layout"))
}

/// The built-in layout with entry `key` moved to the top, into Open's group, as stored.
fn layout_first(key: &str) -> Vec<String> {
    let mut layout: Vec<String> = crate::menu_layout::DEFAULT
        .iter()
        .copied()
        .filter(|t| *t != key)
        .map(ToString::to_string)
        .collect();
    let open = layout.iter().position(|t| t == "open").unwrap();
    layout.insert(open, key.to_owned());
    layout
}

/// The names of the buttons the icon row is built with.
pub(super) fn four_buttons() -> [String; 4] {
    ["menu.cut", "menu.copy", "menu.rename", "menu.delete"].map(|key| t!(key).into_owned())
}

/// The built-in layout with the icon row's buttons `keys` before the ones it is built with, as
/// stored.
pub(super) fn layout_with_buttons(keys: &[&str]) -> Vec<String> {
    let added = keys.iter().map(|key| format!("icon:{key}"));
    let built = crate::menu_layout::DEFAULT;
    added.chain(built.map(str::to_owned)).collect()
}

/// Whether the open menu's icon row has icons only, and each button's name and whether it can be
/// pressed.
pub(super) fn icon_buttons(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
) -> (bool, Vec<(String, bool)>) {
    view.update(cx, |v, _| {
        let menu = v.context_menu.open.as_ref();
        menu.expect("the menu is open").icon_buttons_for_test()
    })
}

/// Highlights the row labelled `label` in the level the keys move in, as the keyboard does.
pub(super) fn highlight(cx: &mut VisualTestContext, label: &str) {
    super::popup_menus::highlight_row(cx, label);
}

pub(super) fn labels_at(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    level: usize,
) -> Vec<String> {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map_or_else(Vec::new, |m| m.labels_at(level))
    })
}

/// A folder's menu has "New file…" and "New folder…" in "New", reached with the keyboard too,
/// and New folder as a row a click away, the first below Open's group (#2350); a file's menu has
/// neither. "Move to new folder" can be turned off (#190).
#[gpui::test]
fn the_new_entries_are_grouped_and_move_to_new_folder_can_be_hidden(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("docs"), file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    let new = format!("{} ›", t!("menu.new"));
    let move_to = t!("menu.move_to_new_folder").into_owned();
    let icons = format!("[{}]", four_buttons().join(" "));

    // docs, a folder.
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    let at = labels.iter().position(|l| *l == new).expect("New");
    assert_eq!(
        labels[at - 2..at],
        ["—".to_owned(), t!("menu.new_folder").into_owned()],
        "{labels:?}"
    );
    assert!(labels.contains(&move_to), "{labels:?}");
    assert_eq!(labels.last(), Some(&icons));
    highlight(cx, &t!("menu.new"));
    cx.simulate_keystrokes("right");
    assert_eq!(
        labels_at(&view, cx, 1),
        [
            t!("menu.new_file_in").into_owned(),
            t!("menu.new_folder_in").into_owned()
        ]
    );
    cx.simulate_keystrokes("escape escape");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));

    // a.txt, a file.
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&new), "{labels:?}");
    assert!(labels.contains(&move_to), "{labels:?}");
    assert_eq!(labels.last(), Some(&icons));
    cx.simulate_keystrokes("escape");

    change(cx, |st| st.menu_hidden = vec!["move_new_folder".into()]);
    for row in [0, 1] {
        right_click(&view, cx, Some(row));
        let labels = menu_labels(&view, cx).unwrap();
        assert!(!labels.contains(&move_to), "{labels:?}");
        cx.simulate_keystrokes("escape");
    }
}

/// The blank-space menu's "Sort by" goes with "View" and "Refresh": the one switch of the list
/// turns all three off (#1372).
#[gpui::test]
fn turning_view_off_takes_sort_by_off_too(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\v", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));
    let sort = format!("{} ›", t!("settings.sort_by"));
    right_click(&view, cx, None);
    let labels = menu_labels(&view, cx).unwrap();
    assert!(labels.contains(&sort), "{labels:?}");
    cx.simulate_keystrokes("escape");

    change(cx, |st| st.menu_hidden = vec!["view".into()]);
    right_click(&view, cx, None);
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&sort), "{labels:?}");
}

/// Settings › Context menu › "Edit…": the menu order's page, with a screen reader connected.
pub(super) fn menu_order_page(cx: &mut TestAppContext) -> &mut VisualTestContext {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(size(px(1400.), px(3000.)));
    screen::connect(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.context_menu"));
    refresh(cx);
    let edit = drawn(cx, "menu-order-edit");
    cx.simulate_click(edit.center(), Modifiers::none());
    refresh(cx);
    cx
}

/// "Edit…" opens the page that shows a file's menu as a right click does, the icon row on top;
/// Esc goes back to the Context menu page (#1431).
#[gpui::test]
fn the_menu_order_page_opens_and_goes_back(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let open = drawn(cx, "menu-editor entry open");
    let properties = drawn(cx, "menu-editor entry properties");
    assert!(open.top() < properties.top());
    assert!(
        drawn(cx, "menu-editor icon 0").top() < open.top(),
        "the icon row on top"
    );
    assert!(cx.debug_bounds("menu-editor-hidden").is_some());
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(cx.debug_bounds("menu-editor-menu").is_none());
    assert!(
        cx.debug_bounds("menu-order-edit").is_some(),
        "back on Context menu"
    );
}

/// Which menu the page shows is picked from its list with the keyboard. Enter used to end Arke:
/// the choice changes the page, which was still handling the key.
#[gpui::test]
fn the_kind_of_menu_is_picked_with_the_keyboard(cx: &mut TestAppContext) {
    use crate::explorer::MenuKind;
    let cx = menu_order_page(cx);
    let shown = |cx: &mut VisualTestContext| {
        super::screen::Screen::read(cx)
            .with_role("ComboBox")
            .map(|n| n.value().to_owned())
            .collect::<Vec<_>>()
    };
    let [file, folder] = [MenuKind::File, MenuKind::Folder].map(|k| k.sentence().into_owned());
    assert!(shown(cx).contains(&file), "{:?}", shown(cx));
    press_as(cx, "ComboBox", &t!("menuorder.kind"));
    refresh(cx);
    cx.simulate_keystrokes("down enter");
    refresh(cx);
    assert!(shown(cx).contains(&folder), "{:?}", shown(cx));
}

/// A row let go on the upper half of another goes right before it in the one order; one let go
/// on the box is turned off, and dragged back it shows again where it was put; what can't be
/// turned off isn't taken (#1431).
#[gpui::test]
fn rows_are_dragged_to_their_place_and_into_the_box(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let (from, to) = (
        drawn(cx, "menu-editor entry properties"),
        drawn(cx, "menu-editor entry open"),
    );
    drag(cx, from, to);
    let st = settings(cx);
    assert!(place_of(&st, "properties") < place_of(&st, "open"));
    assert!(st.menu_hidden.is_empty());
    assert!(
        drawn(cx, "menu-editor entry properties").top() < drawn(cx, "menu-editor entry open").top()
    );

    let (from, to) = (
        drawn(cx, "menu-editor entry shelf"),
        drawn(cx, "menu-editor-hidden"),
    );
    drag(cx, from, to);
    assert_eq!(settings(cx).menu_hidden, ["shelf"]);
    assert!(cx.debug_bounds("menu-editor entry shelf").is_none());
    let (from, to) = (
        drawn(cx, "menu-editor hidden shelf"),
        drawn(cx, "menu-editor entry open"),
    );
    drag(cx, from, to);
    assert!(settings(cx).menu_hidden.is_empty());
    assert!(cx.debug_bounds("menu-editor entry shelf").is_some());

    let (from, to) = (
        drawn(cx, "menu-editor entry open"),
        drawn(cx, "menu-editor-hidden"),
    );
    drag(cx, from, to);
    assert!(settings(cx).menu_hidden.is_empty(), "Open stays");
}

/// Another program's item goes into the box like Arke's rows, from the mouse and with Delete, and
/// is dragged back among the others; a row that is always shown says so while it is over the box.
/// The line where a row lands is only there while the pointer is over the menu (#1431).
#[gpui::test]
fn the_box_takes_other_programs_items_and_says_what_it_does_not(cx: &mut TestAppContext) {
    use crate::menu_rows::{Place, Row, remember};
    let item = |text: &str| {
        Place::Row(Row {
            text: text.to_owned(),
            submenu: false,
            enabled: true,
            access: None,
            icon: None,
            apart: false,
        })
    };
    remember(".txt", None, vec![item("Print"), item("Sign it")], true);
    let cx = menu_order_page(cx);
    change(cx, |st| st.expand_more_options = true);
    refresh(cx);
    let (from, to) = (
        drawn(cx, "menu-editor item Print"),
        drawn(cx, "menu-editor-hidden"),
    );
    drag(cx, from, to);
    assert_eq!(settings(cx).menu_hidden, ["item:Print"]);
    assert!(cx.debug_bounds("menu-editor item Print").is_none());
    let (from, to) = (
        drawn(cx, "menu-editor hidden item:Print"),
        drawn(cx, "menu-editor entry open"),
    );
    drag(cx, from, to);
    assert!(settings(cx).menu_hidden.is_empty());
    assert!(settings(cx).menu_pinned.is_empty(), "not pinned there");
    on_row(cx, "menu-editor item Print");
    cx.simulate_keystrokes("delete");
    refresh(cx);
    assert_eq!(settings(cx).menu_hidden, ["item:Print"]);

    // Open, held: over another row, over the box, over nothing, and over the row again.
    let open = drawn(cx, "menu-editor entry open");
    let row = drawn(cx, "menu-editor entry shelf").center();
    let hidden = drawn(cx, "menu-editor-hidden");
    let nothing = point(hidden.right() + px(60.), hidden.bottom() + px(60.));
    cx.simulate_mouse_down(open.center(), MouseButton::Left, Modifiers::none());
    let start = open.center() + point(px(8.), px(-2.));
    for (at, line, refused) in [
        (start, true, false),
        (row, true, false),
        (hidden.center(), false, true),
        (nothing, false, false),
        (row, true, false),
    ] {
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        // The move that starts the drag is told to no row yet.
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
        let shown = cx.debug_bounds("menu-editor-drop-line").is_some();
        assert_eq!(shown, line, "the line at {at:?}");
        let shown = cx.debug_bounds("menu-editor-refused").is_some();
        assert_eq!(shown, refused, "the box's answer at {at:?}");
    }
    cx.simulate_mouse_move(nothing, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(nothing, MouseButton::Left, Modifiers::none());
    refresh(cx);
    assert!(settings(cx).menu_layout.is_empty(), "let go over nothing");
}

/// #2394: before anything was right-clicked the page has the other programs' items of the menus
/// read ahead.
#[gpui::test]
fn items_of_menus_read_ahead_are_there_before_a_right_click(cx: &mut TestAppContext) {
    let menu = crate::shell::ShellMenu {
        session: 1,
        entries: vec![crate::shell::ShellMenuEntry::Item {
            access: None,
            id: 7,
            verb: None,
            label: "Weigh it".into(),
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        }],
        partial: false,
        filling: Vec::new(),
    };
    crate::explorer::learn_warmed_menu("*", Path::new(r"C:\warm\item"), menu, &[]);
    let cx = menu_order_page(cx);
    change(cx, |st| st.expand_more_options = true);
    refresh(cx);
    assert!(cx.debug_bounds("menu-editor item Weigh it").is_some());
}

/// The rows of one entry ("Open" and "Open as folder", "Extract to" and "Extract here") move as one:
/// the keyboard is on the first of them, and a screen reader is told that one only (#1431).
#[gpui::test]
fn rows_that_move_as_one_have_the_keyboard_once(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    on_row(cx, "menu-editor entry open");
    assert_eq!(reads(cx).as_deref(), Some(&*t!("menu.open")));
    on_row(cx, "menu-editor entry extract");
    assert!(reads(cx).is_some());
    cx.simulate_keystrokes("delete");
    refresh(cx);
    assert_eq!(settings(cx).menu_hidden, ["extract"]);
    on_row(cx, "menu-editor hidden extract");
    cx.simulate_keystrokes("delete");
    refresh(cx);
    assert!(settings(cx).menu_hidden.is_empty(), "shown again");
    assert!(cx.debug_bounds("menu-editor entry extract").is_some());
    assert!(settings(cx).menu_layout.is_empty(), "the order as built");
}

/// Rows that move as one follow the pointer together, whichever was taken, one under the other as
/// they are in the menu; a row that moves alone is lifted alone.
#[gpui::test]
fn rows_that_move_as_one_are_lifted_together(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let lifted = |cx: &mut VisualTestContext, from: Bounds<Pixels>| -> Vec<Bounds<Pixels>> {
        cx.simulate_mouse_down(from.center(), MouseButton::Left, Modifiers::none());
        let at = from.center() + point(px(8.), px(2.));
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
        let rows = [
            "menu-editor lifted 0",
            "menu-editor lifted 1",
            "menu-editor lifted 2",
            "menu-editor lifted 3",
            "menu-editor lifted 4",
        ];
        let rows = rows.iter().map_while(|row| cx.debug_bounds(row)).collect();
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        refresh(cx);
        rows
    };
    let first = drawn(cx, "menu-editor entry panes");
    let last = first + point(px(0.), first.size.height * 3.);
    for from in [first, last] {
        let rows = lifted(cx, from);
        assert_eq!(rows.len(), 4, "copy, move, extract and compress");
        assert!(rows.iter().is_sorted_by(|a, b| a.bottom() <= b.top()));
    }
    let alone = drawn(cx, "menu-editor entry copy_path");
    assert_eq!(lifted(cx, alone).len(), 1);
}

/// The first drag changes the one thing dragged: the menu's other rows stay in their order, with
/// the lines between them (#1431). A line moved with the keyboard keeps the keyboard.
#[gpui::test]
fn the_first_change_leaves_the_other_rows_alone(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let labels = |cx: &mut VisualTestContext| -> Vec<String> {
        crate::explorer::menu_sample(crate::explorer::MenuKind::File, &settings(cx))
            .iter()
            .filter_map(|shown| match shown {
                crate::explorer::Shown::Row(row) => Some(row.label.to_string()),
                crate::explorer::Shown::Line(_) => Some("—".to_owned()),
                crate::explorer::Shown::Icons(_) => None,
            })
            .collect()
    };
    let mut rows = labels(cx);
    // "Copy path" onto the upper half of "Add to favorites": right under "Open with".
    let (from, to) = (
        drawn(cx, "menu-editor entry copy_path"),
        drawn(cx, "menu-editor entry pin"),
    );
    drag(cx, from, to);
    let at = |rows: &[String], key: &str| {
        let label = t!(key).into_owned();
        rows.iter().position(|r| *r == label).unwrap()
    };
    let copy_path = rows.remove(at(&rows, "menu.copy_path"));
    let pin = at(&rows, "sidebar.add_favorite");
    rows.insert(pin, copy_path);
    assert_eq!(labels(cx), rows);

    // The line under "Open as folder" one place down: the first one where it is between two rows,
    // past the entries that have a group to themselves. And back up.
    let line = at(&rows, "menu.open_as_folder") + 1;
    assert_eq!(rows[line], "—");
    let selector = format!("menu-editor line-row {line}");
    on_row(cx, &selector);
    cx.simulate_keystrokes("alt-shift-down");
    refresh(cx);
    let once = labels(cx);
    assert_ne!(once, rows);
    cx.simulate_keystrokes("alt-shift-up");
    refresh(cx);
    assert_eq!(labels(cx), rows, "still on the line, which went back");
}

/// #836 on the menu order's page: Shift+Alt with the arrows moves a row as a drag does and screen
/// readers are told where it went; Delete puts it into the box, and Ctrl+Z takes that back.
#[gpui::test]
fn rows_move_and_hide_from_the_keyboard(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let told = |cx: &mut VisualTestContext, text: &str| {
        screen::Screen::read(cx)
            .with_role("Status")
            .any(|n| n.label() == text)
    };
    on_row(cx, "menu-editor entry shelf");
    let was = place_of(&settings(cx), "shelf");
    // The places a row can take: the menu's rows and lines, each once.
    // And the icon row's buttons, which come first in the list the keyboard goes along.
    let count = menu_stops(cx).len();
    let icons = icon_stops(cx);
    cx.simulate_keystrokes("alt-shift-home");
    refresh(cx);
    let st = settings(cx);
    assert!(place_of(&st, "shelf") < place_of(&st, "open"), "first now");
    assert_ne!(place_of(&st, "shelf"), was);
    assert!(drawn(cx, "menu-editor entry shelf").top() < drawn(cx, "menu-editor entry open").top());
    assert!(
        told(cx, &crate::key_reorder::position_text(icons, count)),
        "its new place is told"
    );

    cx.simulate_keystrokes("delete");
    refresh(cx);
    assert_eq!(settings(cx).menu_hidden, ["shelf"]);
    assert!(told(cx, &t!("menuorder.hidden")));
    cx.simulate_keystrokes("ctrl-z");
    refresh(cx);
    assert!(settings(cx).menu_hidden.is_empty(), "taken back");
}

/// The rows of a file's menu as the keyboard goes along them, each once: what each moves, and what
/// a screen reader reads of it.
fn menu_stops(cx: &mut VisualTestContext) -> Vec<(crate::explorer::MenuOwner, String)> {
    use crate::explorer::Shown;
    let shown = crate::explorer::menu_sample(crate::explorer::MenuKind::File, &settings(cx));
    let mut stops: Vec<(crate::explorer::MenuOwner, String)> = Vec::new();
    for place in &shown {
        let found: Vec<(Option<crate::explorer::MenuOwner>, String)> = match place {
            Shown::Row(row) => vec![(row.owner.clone(), row.label.to_string())],
            Shown::Line(owner) => vec![(owner.clone(), t!("menuorder.line").into_owned())],
            // The icon row's buttons come first, and the keyboard goes along them too (#2013).
            Shown::Icons(buttons) => buttons
                .iter()
                .map(|b| (Some(b.owner.clone()), b.label.to_string()))
                .collect(),
        };
        for (owner, label) in found {
            if let Some(owner) = owner
                && !stops.iter().any(|(o, _)| *o == owner)
            {
                stops.push((owner, label));
            }
        }
    }
    stops
}

/// How many of the menu's stops are the icon row's buttons (the first ones).
fn icon_stops(cx: &mut VisualTestContext) -> usize {
    button_labels(cx).len()
}

/// What a screen reader was told last: one of the page's status lines reads `text`.
pub(super) fn told(cx: &mut VisualTestContext, text: &str) -> bool {
    screen::Screen::read(cx)
        .with_role("Status")
        .any(|n| n.label() == text)
}

/// The control the keyboard is on: its role, its name, and the name of the list it is an item
/// of (empty when it is none's).
pub(super) fn keyboard_on(cx: &mut VisualTestContext) -> (String, String, String) {
    let screen = screen::Screen::read(cx);
    let node = screen.focused().expect("something has the keyboard");
    let list = node
        .parent()
        .filter(|parent| parent.role() == "List")
        .map_or_else(String::new, |parent| parent.label().to_owned());
    (node.role().to_owned(), node.label().to_owned(), list)
}

/// #2013: the commands of the menu aren't Tab stops each. Tab goes from the page's buttons to the
/// row of the menu and the row of the box the keyboard was last on (the first at the start), and
/// on out of the page; Shift+Tab comes back the same way, to Reset at the top.
#[gpui::test]
fn tab_stops_once_in_each_list_of_the_menu_order(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    change(cx, |st| st.menu_hidden = vec!["shelf".into(), "pin".into()]);
    refresh(cx);
    let menu = crate::explorer::MenuKind::File.sentence().into_owned();
    let hidden = t!("menuorder.hidden").into_owned();
    let item = |label: &str, list: &str| ("ListItem".to_owned(), label.to_owned(), list.to_owned());
    let add_line = (
        "Button".to_owned(),
        t!("menuorder.add_line").into_owned(),
        String::new(),
    );
    let add_group = (
        "Button".to_owned(),
        t!("menuorder.add_group").into_owned(),
        String::new(),
    );
    let stops = menu_stops(cx);

    cx.simulate_keystrokes("tab");
    assert_eq!(
        keyboard_on(cx),
        (
            "ComboBox".to_owned(),
            t!("menuorder.kind").into_owned(),
            String::new()
        ),
        "the kind of menu shown first"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(
        keyboard_on(cx),
        item(&stops[0].1, &menu),
        "the menu's first stop: its first button"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(
        keyboard_on(cx),
        add_group,
        "Add group and Add separator, after the menu's list and before the hidden items (#2013)"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(keyboard_on(cx), add_line);
    cx.simulate_keystrokes("tab");
    let (role, first_hidden, list) = keyboard_on(cx);
    assert_eq!(
        (role.as_str(), list.as_str()),
        ("ListItem", hidden.as_str())
    );
    cx.simulate_keystrokes("tab");
    let (role, _, list) = keyboard_on(cx);
    assert!(
        !(role == "ListItem" && (list == menu || list == hidden)),
        "Tab leaves the lists after one row each: on {role} of {list:?}"
    );

    // The rows the keyboard was last on are the stops: down the menu, Tab and Shift+Tab come back
    // to that row.
    let open_at = stops
        .iter()
        .position(|(owner, _)| *owner == crate::explorer::MenuOwner::Entry("open"))
        .expect("Open in a file's menu");
    on_row(cx, "menu-editor entry open");
    cx.simulate_keystrokes("down down");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        keyboard_on(cx).0,
        "ComboBox",
        "the kind of menu, before the menu"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(
        keyboard_on(cx),
        item(&stops[open_at + 2].1, &menu),
        "the row it was on"
    );
    cx.simulate_keystrokes("tab tab");
    assert_eq!(keyboard_on(cx), add_line);
    cx.simulate_keystrokes("tab");
    assert_eq!(keyboard_on(cx), item(&first_hidden, &hidden));
    cx.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab shift-tab");
    assert_eq!(
        keyboard_on(cx),
        (
            "Button".to_owned(),
            t!("menupref.reset").into_owned(),
            String::new()
        ),
        "Reset, at the top of the page"
    );
}

/// #2013: in the menu's list the arrows go from row to row, a screen reader reading each; Alt+Up
/// and Alt+Down move the row and keep the keyboard on it, its new place told; Space puts it into
/// the box and the keyboard goes on to the next row; in the box Space shows it again. What can't
/// be turned off stays, and says so.
#[gpui::test]
fn the_menu_order_lists_are_walked_with_the_arrows_and_space(cx: &mut TestAppContext) {
    use crate::explorer::MenuOwner;
    let cx = menu_order_page(cx);
    let stops = menu_stops(cx);
    let names: Vec<String> = stops.iter().map(|(_, label)| label.clone()).collect();
    let last = names.len() - 1;
    // The icon row's buttons are the first stops of the list.
    let icons = icon_stops(cx);
    assert!(icons > 0, "a file's menu has buttons");
    let open = stops
        .iter()
        .position(|(owner, _)| *owner == MenuOwner::Entry("open"))
        .expect("Open in a file's menu");
    on_row(cx, "menu-editor entry open");
    assert_eq!(reads(cx).as_deref(), Some(names[open].as_str()));
    for (keys, at) in [
        ("down", open + 1),
        ("end", last),
        ("home", 0),
        ("pagedown", last.min(crate::keynav::PAGE_ROWS)),
        ("pageup", 0),
        ("up", 0),
    ] {
        cx.simulate_keystrokes(keys);
        assert_eq!(reads(cx).as_deref(), Some(names[at].as_str()), "{keys}");
    }

    // A row with a row above it moves up one place and back down with Alt and the arrows.
    let (at, key) = (icons + 1..last)
        .find_map(|ix| match (&stops[ix - 1].0, &stops[ix].0) {
            (MenuOwner::Entry(_), MenuOwner::Entry(key)) => Some((ix, *key)),
            _ => None,
        })
        .expect("two entries next to each other");
    on_row(cx, &format!("menu-editor entry {key}"));
    cx.simulate_keystrokes("alt-up");
    let mut swapped = names.clone();
    swapped.swap(at - 1, at);
    let now: Vec<String> = menu_stops(cx).into_iter().map(|(_, l)| l).collect();
    assert_eq!(now, swapped, "{key} one place up");
    assert_eq!(
        reads(cx).as_deref(),
        Some(names[at].as_str()),
        "still on it"
    );
    assert!(told(
        cx,
        &crate::key_reorder::position_text(at - 1, names.len())
    ));
    cx.simulate_keystrokes("alt-down");
    let now: Vec<String> = menu_stops(cx).into_iter().map(|(_, l)| l).collect();
    assert_eq!(now, names, "{key} back where it was");

    // Space: into the box, the keyboard on to the next row of the menu.
    let shelf = stops
        .iter()
        .position(|(owner, _)| *owner == MenuOwner::Entry("shelf"))
        .expect("Add to Shelf in a file's menu");
    let next = stops[shelf + 1..]
        .iter()
        .find(|(owner, _)| !matches!(owner, MenuOwner::Line(_)))
        .map(|(_, label)| label.clone());
    on_row(cx, "menu-editor entry shelf");
    cx.simulate_keystrokes("space");
    assert_eq!(settings(cx).menu_hidden, ["shelf"]);
    assert_eq!(reads(cx), next, "on to the next row");
    assert!(told(cx, &t!("menuorder.hidden")));

    // In the box: back into the menu, the keyboard going with it, the box being empty now.
    on_row(cx, "menu-editor hidden shelf");
    cx.simulate_keystrokes("space");
    assert!(settings(cx).menu_hidden.is_empty(), "shown again");
    assert_eq!(reads(cx).as_deref(), Some(names[shelf].as_str()));
    assert!(told(cx, &t!("menuorder.shown")));

    // Open is always shown.
    on_row(cx, "menu-editor entry open");
    cx.simulate_keystrokes("space");
    assert!(settings(cx).menu_hidden.is_empty());
    assert_eq!(
        reads(cx).as_deref(),
        Some(names[open].as_str()),
        "still on Open"
    );
    assert!(told(cx, &t!("menuorder.always_shown")));
}

/// The icon row's buttons as the menu shows them, left to right.
fn button_labels(cx: &mut VisualTestContext) -> Vec<String> {
    use crate::explorer::Shown;
    crate::explorer::menu_sample(crate::explorer::MenuKind::File, &settings(cx))
        .into_iter()
        .filter_map(|place| match place {
            Shown::Icons(buttons) => Some(buttons),
            Shown::Row(_) | Shown::Line(_) => None,
        })
        .flatten()
        .map(|b| b.label.to_string())
        .collect()
}

/// #2013: the icon row's buttons (Cut, Copy, ...) have the keyboard like the rows: they are the
/// first of the menu's list, read as items of it; Shift+Alt with the arrows moves one among the
/// buttons and the keyboard stays on it; they can't be turned off, and Space says so.
#[gpui::test]
fn the_icon_rows_buttons_take_the_keyboard(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let menu = crate::explorer::MenuKind::File.sentence().into_owned();
    let stops = menu_stops(cx);
    let buttons = button_labels(cx);
    assert!(buttons.len() >= 2, "{buttons:?}");

    on_row(cx, "menu-editor icon 0");
    assert_eq!(
        keyboard_on(cx),
        ("ListItem".to_owned(), buttons[0].clone(), menu),
        "a button has the keyboard, as an item of the menu's list"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(reads(cx).as_deref(), Some(buttons[1].as_str()));
    let last = buttons.len() - 1;
    cx.simulate_keystrokes(&"down ".repeat(last));
    assert_eq!(
        reads(cx).as_deref(),
        Some(stops[buttons.len()].1.as_str()),
        "the arrows go on from the last button to the first row"
    );
    cx.simulate_keystrokes("home");
    assert_eq!(reads(cx).as_deref(), Some(buttons[0].as_str()));

    // One place later, and the keyboard goes with it.
    cx.simulate_keystrokes("alt-shift-down");
    let mut moved = buttons.clone();
    moved.swap(0, 1);
    assert_eq!(button_labels(cx), moved);
    assert_eq!(
        reads(cx).as_deref(),
        Some(buttons[0].as_str()),
        "still on it"
    );
    assert!(told(cx, &crate::key_reorder::position_text(1, stops.len())));

    // Cut, Copy, Rename and Delete stay in the menu.
    cx.simulate_keystrokes("space");
    assert!(settings(cx).menu_hidden.is_empty());
    assert!(told(cx, &t!("menuorder.always_shown")));
}

/// #2350: New folder is a row of a folder's menu that moves as any other: from the first place the
/// next Shift+Alt+Up puts it into the icon row, after the buttons there, and Shift+Alt+Down takes
/// it out again. The keyboard stays on it, its name shown while the icons have none, and a screen
/// reader is told where it went.
#[gpui::test]
fn a_row_goes_into_the_icon_row_and_out_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::explorer::{MenuKind, Shown, menu_sample};
    let cx = menu_order_page(cx);
    // The kind of menu is the first Tab stop; a folder's is the next one after a file's.
    cx.simulate_keystrokes("tab down");
    refresh(cx);
    let menu = MenuKind::Folder.sentence().into_owned();
    let new_folder = t!("menu.new_folder").into_owned();
    let buttons = |cx: &mut VisualTestContext| -> Vec<(String, bool)> {
        match menu_sample(MenuKind::Folder, &settings(cx)).swap_remove(0) {
            Shown::Icons(buttons) => {
                let shown = buttons.iter().map(|b| (b.label.to_string(), b.named));
                shown.collect()
            }
            Shown::Row(_) | Shown::Line(_) => Vec::new(),
        }
    };
    let named = |names: &[String], named: bool| -> Vec<(String, bool)> {
        names.iter().map(|name| (name.clone(), named)).collect()
    };
    let four = four_buttons();
    assert_eq!(buttons(cx), named(&four, true));

    on_row(cx, "menu-editor entry new_folder");
    cx.simulate_keystrokes("alt-shift-home");
    assert_eq!(buttons(cx), named(&four, true), "the first row, no button");
    cx.simulate_keystrokes("alt-shift-up");
    let mut five = four.to_vec();
    five.push(new_folder.clone());
    assert_eq!(buttons(cx), named(&five, false));
    assert!(cx.debug_bounds("menu-editor entry new_folder").is_none());
    let icon_row = t!("menuorder.icon_row");
    assert!(told(cx, &t!("menuorder.group_in", name = icon_row)));
    assert_eq!(
        keyboard_on(cx),
        ("ListItem".to_owned(), new_folder.clone(), menu)
    );
    refresh(cx);
    assert!(
        cx.debug_bounds("menu-action-name").is_some(),
        "the name of the button the keyboard is on"
    );

    cx.simulate_keystrokes("alt-shift-down");
    assert_eq!(buttons(cx), named(&four, true), "the names are back");
    assert!(told(cx, &t!("menuorder.group_out", name = icon_row)));
    assert_eq!(reads(cx), Some(new_folder), "still on it");
    assert!(cx.debug_bounds("menu-action-name").is_none());
    let row = drawn(cx, "menu-editor entry new_folder");
    assert!(row.top() < drawn(cx, "menu-editor entry open").top());
}

/// #2350: what has a submenu can't go into the icon row from the keyboard either, which is told.
#[gpui::test]
fn a_submenu_is_kept_out_of_the_icon_row_from_the_keyboard(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    change(cx, |st| st.menu_layout = layout_first("open_with"));
    refresh(cx);
    let before = settings(cx).menu_layout;
    on_row(cx, "menu-editor entry open_with");
    cx.simulate_keystrokes("alt-shift-up");
    refresh(cx);
    assert!(told(cx, &t!("menuorder.icons_refused")));
    assert_eq!(settings(cx).menu_layout, before);
    assert_eq!(button_labels(cx), four_buttons());
}

/// #2013: "Add separator" puts the line right below the row the keyboard was on, not where the
/// first one that fits is.
#[gpui::test]
fn a_separator_is_added_below_the_selected_row(cx: &mut TestAppContext) {
    use crate::explorer::MenuOwner;
    let cx = menu_order_page(cx);
    let stops = menu_stops(cx);
    let icons = icon_stops(cx);
    // The last row that has another row of its group right under it.
    let at = (icons..stops.len() - 1)
        .rfind(|&ix| {
            matches!(
                (&stops[ix].0, &stops[ix + 1].0),
                (MenuOwner::Entry(_), MenuOwner::Entry(_))
            ) && stops[ix].0 != stops[ix + 1].0
        })
        .expect("two entries next to each other");
    let MenuOwner::Entry(key) = stops[at].0.clone() else {
        unreachable!()
    };
    on_row(cx, &format!("menu-editor entry {key}"));
    screen::click(cx, &t!("menuorder.add_line"));
    refresh(cx);
    let now = menu_stops(cx);
    assert_eq!(now.len(), stops.len() + 1, "one line more");
    assert_eq!(now[at].0, stops[at].0);
    assert!(
        matches!(now[at + 1].0, MenuOwner::Line(_)),
        "the line is right below it: {:?}",
        now.iter().map(|(_, label)| label).collect::<Vec<_>>()
    );

    // #2590: there is no place for another one there, and the page says so until another row is
    // selected.
    assert!(cx.debug_bounds("menu-editor-no-line").is_none());
    screen::click(cx, &t!("menuorder.add_line"));
    refresh(cx);
    assert_eq!(menu_stops(cx).len(), now.len(), "the menu stays as it is");
    assert!(cx.debug_bounds("menu-editor-no-line").is_some());
    assert!(cx.debug_bounds("menu-editor-shared").is_none());
    on_row(cx, "menu-editor entry open");
    assert!(cx.debug_bounds("menu-editor-no-line").is_none());
    assert!(cx.debug_bounds("menu-editor-shared").is_some());
}

/// #1842: a row of the menu order's list tells its key as the real context menu's rows do, in its
/// own property, not left to be read out of the drawn text.
#[gpui::test]
fn a_row_tells_its_shortcut_as_the_menu_does(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let screen = screen::Screen::read(cx);
    let properties = t!("menu.properties").into_owned();
    let row = screen
        .with_role("ListItem")
        .find(|n| n.label() == properties)
        .expect("Properties in the list");
    assert_eq!(row.json()["aria"]["keyboard_shortcut"], "Alt+Enter");
}

/// Drags the element drawn as `selector` onto the icon row's second button. Which marks show while
/// it is held there: where it goes in, which button it takes the place of, that it can't go there,
/// and the line of the rows.
fn drag_onto_the_icon_row(cx: &mut VisualTestContext, selector: &str) -> [bool; 4] {
    let icon = drawn(cx, "menu-editor icon 1").center();
    let from = drawn(cx, selector).center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    for at in [from + point(px(8.), px(-2.)), icon] {
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
    }
    let marks = [
        "menu-editor-drop-caret",
        "menu-editor-swap",
        "menu-editor-icons-refused",
        "menu-editor-drop-line",
    ]
    .map(|mark| cx.debug_bounds(mark).is_some());
    cx.simulate_mouse_up(icon, MouseButton::Left, Modifiers::none());
    refresh(cx);
    marks
}

/// #2013, #2350: what is dragged over the icon row shows where it goes, with the insertion mark
/// every reordered list has, never a bar along a cell's edge. A submenu, and an item without an
/// icon, can't go there: no mark, and the row says so.
#[gpui::test]
fn the_icon_row_marks_where_a_row_goes_and_says_what_it_does_not_take(cx: &mut TestAppContext) {
    use crate::menu_rows::{Place, Row, remember};
    let plain = Row {
        text: "Weigh it".to_owned(),
        submenu: false,
        enabled: true,
        access: None,
        icon: None,
        apart: false,
    };
    remember(".txt", None, vec![Place::Row(plain)], true);
    let cx = menu_order_page(cx);
    change(cx, |st| st.expand_more_options = true);
    refresh(cx);
    for refused in ["menu-editor entry open_with", "menu-editor item Weigh it"] {
        let marks = drag_onto_the_icon_row(cx, refused);
        assert_eq!(marks, [false, false, true, false], "{refused}");
        assert!(settings(cx).menu_layout.is_empty(), "{refused}");
        assert!(settings(cx).menu_pinned.is_empty(), "{refused}");
        assert!(cx.debug_bounds("menu-editor-icons-refused").is_none());
    }
    let marks = drag_onto_the_icon_row(cx, "menu-editor icon 0");
    assert_eq!(marks, [true, false, false, false], "a button of the row");
    let marks = drag_onto_the_icon_row(cx, "menu-editor entry shelf");
    assert_eq!(marks, [true, false, false, false]);
    let mut buttons = four_buttons().to_vec();
    buttons.insert(1, t!("menu.add_to_shelf").into_owned());
    assert_eq!(button_labels(cx), buttons);
    assert!(
        cx.debug_bounds("menu-editor entry shelf").is_none(),
        "no row too"
    );
}

/// #2350: the icon row is one line: when it is full, what is let go on a button takes its place, and
/// the button is a row where that was.
#[gpui::test]
fn a_full_icon_row_swaps_the_button_it_is_let_go_on(cx: &mut TestAppContext) {
    let cx = menu_order_page(cx);
    let free = crate::explorer::icon_row_holds() - crate::menu_layout::BUTTONS.len();
    change(cx, move |st| {
        let keys = ["pin", "reveal", "copy_path", "relative_path", "archive"];
        st.menu_layout = layout_with_buttons(&keys[..free]);
    });
    refresh(cx);
    let mut buttons = button_labels(cx);
    assert_eq!(buttons.len(), crate::explorer::icon_row_holds());
    let rows = menu_stops(cx);
    let marks = drag_onto_the_icon_row(cx, "menu-editor entry shelf");
    assert_eq!(marks, [false, true, false, false]);
    let shelf = t!("menu.add_to_shelf").into_owned();
    let out = std::mem::replace(&mut buttons[1], shelf.clone());
    assert_eq!(button_labels(cx), buttons);
    let at = rows.iter().position(|(_, label)| *label == shelf).unwrap();
    assert_eq!(menu_stops(cx)[at].1, out, "in its place");
}

/// Opening a menu doesn't work the layout out again: the plan is made once per change of the
/// setting, however many menus open (#1431, never slower).
#[gpui::test]
fn menus_open_with_the_plan_made_once(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("docs"), file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    change(cx, |st| st.menu_layout = layout_first("properties"));
    right_click(&view, cx, Some(1));
    cx.simulate_keystrokes("escape");
    let made = crate::menu_layout::plans_made();
    for _ in 0..20 {
        right_click(&view, cx, Some(0));
        cx.simulate_keystrokes("escape");
        right_click(&view, cx, Some(1));
        cx.simulate_keystrokes("escape");
    }
    assert_eq!(crate::menu_layout::plans_made(), made, "none made again");
}

/// The menus follow the layout set in Settings: an entry moved to the top comes first in a
/// folder's and a file's menu, in Open's group, and the lines are the layout's. Unknown tokens
/// are ignored and entries turned off stay off (#263, #1431).
#[gpui::test]
fn the_menu_follows_the_order_set_in_settings(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("docs"), file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    let properties = t!("menu.properties").into_owned();
    let open = t!("menu.open").into_owned();
    change(cx, |st| st.menu_layout = layout_first("properties"));

    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert_eq!(
        labels[..4],
        [
            properties.clone(),
            open.clone(),
            t!("menu.open_in_new_tab").into_owned(),
            "—".to_owned()
        ]
    );
    assert_eq!(
        labels.iter().filter(|l| **l == properties).count(),
        1,
        "{labels:?}"
    );
    assert!(
        labels.last().is_some_and(|l| l.starts_with('[')),
        "{labels:?}"
    );
    cx.simulate_keystrokes("escape");

    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    // A file can be a favorite too (#348), in the layout's group of its own.
    assert_eq!(
        labels[..4],
        [
            properties.clone(),
            open.clone(),
            "—".to_owned(),
            t!("sidebar.add_favorite").into_owned()
        ]
    );
    cx.simulate_keystrokes("escape");

    change(cx, |st| {
        st.menu_layout.insert(0, "from a later version".into());
        st.menu_hidden = vec!["properties".into()];
    });
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert_eq!(labels.first(), Some(&open));
    assert!(!labels.contains(&properties), "{labels:?}");
    cx.simulate_keystrokes("escape");
}

/// Buttons the layout takes out of the icon row are rows of their own where it puts them; the
/// icon row keeps the others in the layout's order (#1431).
#[gpui::test]
fn buttons_taken_out_of_the_icon_row_are_rows(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\b", vec![dir("docs"), file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\b");
    wait_until(cx, &view, "load", loaded(r"C:\b"));
    let mut layout: Vec<String> = crate::menu_layout::DEFAULT
        .iter()
        .copied()
        .filter(|t| !["icon:copy", "icon:rename", "icon:delete"].contains(t))
        .map(ToString::to_string)
        .collect();
    layout.insert(0, "icon:copy".into());
    let open = layout.iter().position(|t| t == "open").unwrap();
    layout.insert(open, "rename".into());
    let properties = layout.iter().position(|t| t == "properties").unwrap();
    layout.insert(properties + 1, "delete".into());
    change(cx, move |st| st.menu_layout = layout);
    let (copy, cut) = (t!("menu.copy"), t!("menu.cut"));

    // a.txt, a file.
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert_eq!(labels.first(), Some(&t!("menu.rename").into_owned()));
    let at = labels
        .iter()
        .position(|l| *l == t!("menu.properties"))
        .unwrap();
    assert_eq!(labels[at + 1], t!("menu.delete"), "{labels:?}");
    assert_eq!(labels.last(), Some(&format!("[{copy} {cut}]")));
    cx.simulate_keystrokes("escape");

    // docs, a folder.
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert_eq!(labels.last(), Some(&format!("[{copy} {cut}]")));
    assert_eq!(
        labels.iter().filter(|l| **l == t!("menu.delete")).count(),
        1,
        "{labels:?}"
    );
}

/// #2350: the icon row has the four it is built with, with their names, until another command is
/// put there: icons only then, in every menu of files, folders and several of them, and the command
/// is no row too. The empty space's menu, built without an icon row, has one with it. Turned off,
/// it isn't in the row any more and the names are back.
#[gpui::test]
fn another_command_in_the_icon_row_takes_the_names_away(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\b", vec![dir("docs"), file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\b");
    wait_until(cx, &view, "load", loaded(r"C:\b"));
    let row = |added: &[&str]| -> Vec<(String, bool)> {
        let added = added.iter().map(|key| t!(*key).into_owned());
        added
            .chain(four_buttons())
            .map(|name| (name, true))
            .collect()
    };
    let copy_path = t!("menu.copy_path").into_owned();
    let new_folder = t!("menu.new_folder").into_owned();
    for item in [0, 1] {
        right_click(&view, cx, Some(item));
        assert_eq!(icon_buttons(&view, cx), (false, row(&[])));
        cx.simulate_keystrokes("escape");
    }

    change(cx, |st| {
        st.menu_layout = layout_with_buttons(&["copy_path", "new_folder"]);
    });
    // docs, a folder, and a.txt, which has no New folder.
    let folder: &[&str] = &["menu.copy_path", "menu.new_folder"];
    for (item, added) in [(0, folder), (1, &folder[..1])] {
        right_click(&view, cx, Some(item));
        assert_eq!(icon_buttons(&view, cx), (true, row(added)));
        let labels = menu_labels(&view, cx).unwrap();
        assert!(!labels.contains(&copy_path), "{labels:?}");
        assert!(!labels.contains(&new_folder), "{labels:?}");
        cx.simulate_keystrokes("escape");
    }
    // Both.
    cx.simulate_keystrokes("ctrl-a");
    right_click(&view, cx, Some(0));
    assert_eq!(icon_buttons(&view, cx), (true, row(&folder[..1])));
    cx.simulate_keystrokes("escape");
    // The empty space.
    right_click(&view, cx, None);
    assert_eq!(
        icon_buttons(&view, cx),
        (true, vec![(copy_path.clone(), true)])
    );
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&copy_path), "{labels:?}");
    cx.simulate_keystrokes("escape");

    change(cx, |st| {
        st.menu_hidden = vec!["copy_path".into(), "new_folder".into()];
    });
    right_click(&view, cx, Some(0));
    assert_eq!(icon_buttons(&view, cx), (false, row(&[])));
    cx.simulate_keystrokes("escape");
    right_click(&view, cx, None);
    assert!(icon_buttons(&view, cx).1.is_empty(), "no icon row again");
}

pub(super) fn wait_more_options(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    wait_until(cx, view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
}

/// Index of the top-level row labeled `label`.
pub(super) fn row_of(view: &Entity<Explorer>, cx: &mut VisualTestContext, label: &str) -> usize {
    let labels = menu_labels(view, cx).unwrap_or_default();
    labels
        .iter()
        .position(|l| l == label)
        .unwrap_or_else(|| panic!("{label} in {labels:?}"))
}

pub(super) fn wait_level(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    level: usize,
    want: &[&str],
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while labels_at(view, cx, level) != want {
        assert!(
            Instant::now() < deadline,
            "level {level}: {:?}",
            labels_at(view, cx, level)
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A whole Windows submenu under "More options" has a pin button, as its commands do; pinned, it
/// shows right above "More options" as a submenu, and its rows run in the Windows menu. It is
/// there again in the next menu, and unpinning takes it away (#88).
#[gpui::test]
fn a_whole_windows_submenu_can_be_pinned(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    let more = format!("{} ›", t!("menu.more_options"));

    right_click(&view, cx, Some(0));
    wait_more_options(&view, cx);
    highlight(cx, &t!("menu.more_options"));
    cx.simulate_keystrokes("right");
    let rows = labels_at(&view, cx, 1);
    let send_to = rows.iter().position(|l| l == "Send to ›").unwrap();
    let pin = view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .and_then(|m| m.pin_at(1, send_to))
    });
    assert_eq!(pin.as_deref(), Some("Send to"));

    // Its pin button.
    view.update(cx, |v, cx| v.toggle_shell_pin("Send to", cx));
    cx.simulate_keystrokes("escape");
    let at = row_of(&view, cx, &more) - 1;
    assert_eq!(menu_labels(&view, cx).unwrap()[at], "Send to ›");
    highlight(cx, "Send to");
    cx.simulate_keystrokes("right");
    assert_eq!(labels_at(&view, cx, 1), ["Desktop", "Mail recipient"]);
    let session = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().shell_state().1
        })
        .unwrap();
    cx.simulate_keystrokes("down enter");
    wait_shell("ran the pinned submenu's command", || {
        !shell.shell_invoked.lock().is_empty()
    });
    assert_eq!(*shell.shell_invoked.lock(), [(session, 3)]);
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));

    right_click(&view, cx, Some(0));
    wait_more_options(&view, cx);
    let at = row_of(&view, cx, &more) - 1;
    assert_eq!(menu_labels(&view, cx).unwrap()[at], "Send to ›");
    view.update(cx, |v, cx| v.toggle_shell_pin("Send to", cx));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&"Send to ›".to_owned()), "{labels:?}");
    assert!(settings(cx).menu_pinned.is_empty());
    cx.simulate_keystrokes("escape");
}

/// A pinned command the layout places among Arke's rows is drawn there, not above "More options",
/// and works as a pinned command does (#1431).
#[gpui::test]
fn a_pinned_command_is_drawn_where_the_layout_puts_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    let mut layout: Vec<String> = crate::menu_layout::DEFAULT
        .iter()
        .map(ToString::to_string)
        .collect();
    let open = layout.iter().position(|t| t == "open").unwrap();
    layout.insert(open + 1, "pin:Send to".into());
    change(cx, move |st| {
        st.menu_pinned = vec!["Send to".into()];
        st.menu_layout = layout;
    });
    let more = format!("{} ›", t!("menu.more_options"));

    right_click(&view, cx, Some(0));
    wait_more_options(&view, cx);
    let open = row_of(&view, cx, &t!("menu.open"));
    let labels = menu_labels(&view, cx).unwrap();
    assert_eq!(labels[open + 1], "Send to ›", "{labels:?}");
    assert_eq!(
        labels.iter().filter(|l| *l == "Send to ›").count(),
        1,
        "{labels:?}"
    );
    assert_ne!(labels[row_of(&view, cx, &more) - 1], "Send to ›");
    highlight(cx, "Send to");
    cx.simulate_keystrokes("right");
    assert_eq!(labels_at(&view, cx, 1), ["Desktop", "Mail recipient"]);
}

/// A pinned submenu that Windows fills only when it is opened fills as it opens up top, once: the
/// same submenu under "More options" isn't asked again. The keyboard, already in it, gets its
/// first row as it comes in (#88).
#[gpui::test]
fn a_pinned_submenu_filled_on_opening_fills_once(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1)]);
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
    let (open_gate, gate) = flume::unbounded();
    *shell.fill_gate.lock() = Some(gate);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    change(cx, |st| st.menu_pinned = vec!["Give access to".into()]);
    let more = format!("{} ›", t!("menu.more_options"));

    right_click(&view, cx, None);
    wait_more_options(&view, cx);
    let at = row_of(&view, cx, "Give access to ›");
    assert_eq!(at + 1, row_of(&view, cx, &more));
    assert!(
        shell.submenus_filled.lock().is_empty(),
        "nothing fills before it opens"
    );
    highlight(cx, "Give access to");
    cx.simulate_keystrokes("right");
    assert_eq!(labels_at(&view, cx, 1), [t!("menu.loading").into_owned()]);
    let _ = open_gate.send(());
    wait_level(&view, cx, 1, &["Remove access"]);
    let session = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().shell_state().1
        })
        .unwrap();
    assert_eq!(*shell.submenus_filled.lock(), [(session, 0)]);

    // Under "More options" it is filled already.
    cx.simulate_keystrokes("left");
    highlight(cx, &t!("menu.more_options"));
    cx.simulate_keystrokes("right");
    highlight(cx, "Give access to");
    cx.simulate_keystrokes("right");
    assert_eq!(labels_at(&view, cx, 2), ["Remove access"]);
    cx.run_until_parked();
    assert_eq!(shell.submenus_filled.lock().len(), 1);
    cx.simulate_keystrokes("left left");

    // Back up top: the keyboard goes in and the first row runs in the Windows menu.
    highlight(cx, "Give access to");
    cx.simulate_keystrokes("right enter");
    wait_shell("ran the pinned submenu's command", || {
        !shell.shell_invoked.lock().is_empty()
    });
    assert_eq!(*shell.shell_invoked.lock(), [(session, 30)]);
}

/// Settings › Context menu with the "Open with" programs `programs`, with a screen reader
/// connected.
fn menu_rows_page<'a>(cx: &'a mut TestAppContext, programs: &[&str]) -> &'a mut VisualTestContext {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(size(px(1400.), px(3000.)));
    screen::connect(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.context_menu"));
    let programs: Vec<PathBuf> = programs.iter().map(PathBuf::from).collect();
    change(cx, move |st| st.open_with_extra = programs);
    refresh(cx);
    cx
}

/// What a screen reader reads as focused.
pub(super) fn reads(cx: &mut VisualTestContext) -> Option<String> {
    refresh(cx);
    screen::Screen::read(cx)
        .focused()
        .map(|n| n.label().to_owned())
}

/// Puts the keyboard on the row drawn as `selector`, as a click on it does.
pub(super) fn on_row(cx: &mut VisualTestContext, selector: &str) {
    let row = drawn(cx, selector);
    cx.simulate_click(row.center(), Modifiers::none());
    refresh(cx);
}

/// Delete on an "Open with" program's row removes it, as its Remove button does, and the
/// keyboard goes on to the next row (the one before after the last), and to the page once none
/// is left (#836).
#[gpui::test]
fn delete_removes_the_row_the_keyboard_is_on(cx: &mut TestAppContext) {
    let (one, two, three) = (
        r"C:\tools\one.exe",
        r"C:\tools\two.exe",
        r"C:\tools\three.exe",
    );
    let cx = menu_rows_page(cx, &[one, two, three]);
    let name = |exe: &str| crate::explorer::app_name(Path::new(exe));
    on_row(cx, &format!("openwith-row {one}"));
    assert_eq!(reads(cx), Some(name(one)));
    cx.simulate_keystrokes("delete");
    assert_eq!(
        settings(cx).open_with_extra,
        [PathBuf::from(two), PathBuf::from(three)]
    );
    assert_eq!(reads(cx), Some(name(two)), "on to the next program");

    on_row(cx, &format!("openwith-row {three}"));
    cx.simulate_keystrokes("delete");
    assert_eq!(settings(cx).open_with_extra, [PathBuf::from(two)]);
    assert_eq!(reads(cx), Some(name(two)), "the last gone: the one before");
    cx.simulate_keystrokes("delete");
    assert!(settings(cx).open_with_extra.is_empty());
    refresh(cx);
    assert!(
        cx.update(|window, cx| window.focused(cx).is_some()),
        "the keyboard stays on the page"
    );
}
