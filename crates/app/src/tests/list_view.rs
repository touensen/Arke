// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The List view (#364), as File Explorer's List: small icons and names running down a column and
//! on into the next, the list scrolling sideways (the vertical wheel too), Left and Right between
//! the columns, only the columns in view drawn, the marquee, dragging, and the view remembered per
//! folder and offered as the default.

use super::*;
use crate::explorer::ViewMode;
use crate::settings::SettingsStore;
use gpui::{Bounds, Modifiers, MouseButton, Pixels, ScrollDelta, ScrollEvent, point, px};

/// Where row `ix` of the list is drawn, if it is.
fn row(cx: &mut VisualTestContext, ix: usize) -> Option<Bounds<Pixels>> {
    // Selectors are static strings; the few leaked in a test are harmless.
    let selector: &'static str = Box::leak(format!("row-{ix}").into_boxed_str());
    cx.debug_bounds(selector)
}

fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} not drawn"))
}

/// A folder of `names` in a window 1000 by 600 px, switched to the List view.
fn open_list(
    cx: &mut TestAppContext,
    names: Vec<String>,
) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\l", names.iter().map(|n| file(n, 1)).collect());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\l");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\l"));
    cx.simulate_resize(gpui::size(px(1000.), px(600.)));
    cx.run_until_parked();
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::List, cx));
    cx.run_until_parked();
    // The first frame lays the columns out for the size the list had; it asks for another once
    // it sees the size it is drawn at. A real window draws that frame at once; here it is drawn
    // before the test looks, so the rows drawn and the keys' geometry agree.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::List);
    (view, cx)
}

/// `n` files named f00000.txt, f00001.txt..., in that order.
fn numbered(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("f{i:05}.txt")).collect()
}

/// How many rows the first column holds: the rows drawn at its left edge.
fn rows_per_column(cx: &mut VisualTestContext) -> usize {
    let first = row(cx, 0).expect("the first item is drawn");
    let mut rows = 1;
    while row(cx, rows).is_some_and(|b| (b.left() - first.left()).abs() < px(0.5)) {
        rows += 1;
    }
    rows
}

fn cursor(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<usize> {
    view.update(cx, |v, _| v.cursor)
}

#[gpui::test]
fn items_run_down_a_column_then_on_into_the_next(cx: &mut TestAppContext) {
    let (view, cx) = open_list(cx, numbered(300));
    let rows = rows_per_column(cx);
    assert!(rows >= 2, "a column holds several rows: {rows}");
    let first = row(cx, 0).expect("drawn");
    let second = row(cx, 1).expect("drawn");
    assert!(
        (second.left() - first.left()).abs() < px(0.5) && second.top() > first.top(),
        "the second item is under the first"
    );
    let next = row(cx, rows).expect("the next column is drawn");
    assert!(
        next.left() > first.right(),
        "the next column is to the right"
    );
    assert!(
        (next.top() - first.top()).abs() < px(0.5),
        "and starts at the top"
    );
    // Small icons and names: one row's height, no Details cells beside the name.
    assert!((first.size.height - view.update(cx, |v, _| v.row_height())).abs() < px(0.5));
    assert!(
        cx.debug_bounds("list-flow").is_some(),
        "the List view draws its own scrolling area"
    );
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    assert!(
        row(cx, rows - 1).expect("drawn").bottom() <= list.bottom(),
        "a column ends inside the list"
    );
    assert_eq!(
        view.update(cx, |v, _| v.list_scroll_for_test()),
        point(px(0.), px(0.))
    );
}

/// Only the columns in view are drawn (and one beside them), wherever the list is scrolled.
#[gpui::test]
fn only_the_columns_in_view_are_drawn(cx: &mut TestAppContext) {
    let (view, cx) = open_list(cx, numbered(20_000));
    let rows = rows_per_column(cx);
    assert!(row(cx, 0).is_some());
    assert!(row(cx, rows * 40).is_none(), "far columns aren't drawn");
    assert!(row(cx, 19_999).is_none());
    let first = drawn(cx, "name:f00000.txt").center();
    cx.simulate_click(first, Modifiers::none());
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert_eq!(cursor(&view, cx), Some(19_999));
    assert!(row(cx, 19_999).is_some(), "the last item is scrolled to");
    assert!(row(cx, 0).is_none(), "the first column is gone");
    let scrolled = view.update(cx, |v, _| v.list_scroll_for_test());
    let max = view.update(cx, |v, _| v.list_scroll_max_for_test());
    assert!(scrolled.x < px(0.), "scrolled sideways: {scrolled:?}");
    assert!(
        (scrolled.x + max.x).abs() < px(0.5),
        "to its end: {scrolled:?} of {max:?}"
    );
    assert_eq!(scrolled.y, px(0.), "never down");
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(cursor(&view, cx), Some(0));
    assert!(row(cx, 0).is_some());
    assert_eq!(view.update(cx, |v, _| v.list_scroll_for_test()).x, px(0.));
}

/// A mouse wheel set in Windows to scroll one screen at a time does that, in the list's rows and
/// sideways in its columns, and doesn't jump to the end (#2660).
#[gpui::test]
fn a_wheel_set_to_a_screen_at_a_time_scrolls_one(cx: &mut TestAppContext) {
    let (view, cx) = open_list(cx, numbered(6000));
    let turn = |cx: &mut VisualTestContext, notches: f32| {
        let list = view.update(cx, |v, _| v.list_bounds_for_test());
        cx.simulate_event(ScrollEvent {
            position: list.center(),
            delta: ScrollDelta::Lines(point(0., -notches * u32::MAX as f32)),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
        (list, view.update(cx, |v, _| v.list_scroll_for_test()))
    };
    let within = |moved: Pixels, page: Pixels| moved > page * 0.8 && moved <= page;

    let (list, scrolled) = turn(cx, 1.);
    assert!(within(-scrolled.x, list.size.width), "{scrolled:?}");
    turn(cx, -1.);

    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Details, cx));
    cx.run_until_parked();
    let (list, one) = turn(cx, 1.);
    assert!(within(-one.y, list.size.height), "{one:?} of {list:?}");
    // A wheel that turns by less than a notch scrolls that much of a screen.
    let (_, half) = turn(cx, 0.5);
    let more = one.y - half.y;
    assert!((more + one.y * 0.5).abs() < px(1.), "{one:?} then {half:?}");
}

/// The vertical mouse wheel scrolls the columns sideways, as in File Explorer.
#[gpui::test]
fn the_wheel_scrolls_sideways(cx: &mut TestAppContext) {
    let (view, cx) = open_list(cx, numbered(600));
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    cx.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    let scrolled = view.update(cx, |v, _| v.list_scroll_for_test());
    assert!(
        scrolled.x < px(0.),
        "down the wheel is on to the right: {scrolled:?}"
    );
    assert_eq!(scrolled.y, px(0.));
    cx.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(400.))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.list_scroll_for_test()),
        point(px(0.), px(0.)),
        "up the wheel back to the start, no further"
    );
}

/// Up and Down go through the list's order, on into the next column; Left and Right to the item
/// beside in the column before or after. A screen reader hears the item the keyboard is on.
#[gpui::test]
fn the_arrows_move_down_the_columns_and_across_them(cx: &mut TestAppContext) {
    let (view, cx) = open_list(cx, numbered(300));
    let rows = rows_per_column(cx);
    screen::connect(cx);
    let first = drawn(cx, "name:f00000.txt").center();
    cx.simulate_click(first, Modifiers::none());
    assert_eq!(cursor(&view, cx), Some(0));
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(&view, cx), Some(1));
    cx.simulate_keystrokes("right");
    assert_eq!(
        cursor(&view, cx),
        Some(1 + rows),
        "the item beside, in the next column"
    );
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 1);
    let heard = screen::Screen::read(cx)
        .focused()
        .map_or_else(String::new, |n| n.label().to_owned());
    assert!(
        heard.starts_with(&format!("f{:05}", 1 + rows)),
        "the screen reader is on it: {heard:?}"
    );
    cx.simulate_keystrokes("left");
    assert_eq!(cursor(&view, cx), Some(1));
    cx.simulate_keystrokes("left");
    assert_eq!(
        cursor(&view, cx),
        Some(1),
        "nothing before the first column"
    );
    // The last item of a column, then Down: the first of the next.
    for _ in 1..rows - 1 {
        cx.simulate_keystrokes("down");
    }
    assert_eq!(cursor(&view, cx), Some(rows - 1));
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(&view, cx), Some(rows));
    // Shift+Right selects from there to the item beside.
    cx.simulate_keystrokes("shift-right");
    assert_eq!(cursor(&view, cx), Some(2 * rows));
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)).len(),
        rows + 1,
        "the items in between too"
    );
}

/// A box drawn from the blank beside the column selects the items it reaches, and from the blank
/// after a short name too (#917); a press on a name drags the item.
#[gpui::test]
fn the_marquee_and_dragging_work_in_the_columns(cx: &mut TestAppContext) {
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    let (view, cx) = open_list(cx, names.iter().map(|n| (*n).to_owned()).collect());
    let row_h = view.update(cx, |v, _| v.row_height());
    // Five items: one column, blank to its right.
    let first = row(cx, 0).expect("drawn");
    let from = point(first.right() + px(40.), first.center().y);
    let to = drawn(cx, "name:c.txt").center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from - point(px(8.), px(0.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_active_drag()));
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt", "c.txt"]
    );
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 3);

    // From the blank after the short name "e.txt", inside its row, up two rows.
    let e = drawn(cx, "name:e.txt");
    assert!(e.right() + px(20.) < row(cx, 4).expect("drawn").right());
    let from = point(e.right() + px(20.), e.center().y);
    let up = from - point(px(0.), row_h * 2.);
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from - point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_active_drag()), "a box, no drag");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["c.txt", "d.txt", "e.txt"]
    );
    cx.simulate_mouse_up(up, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    // A press on a name and a move drags the item.
    let b = drawn(cx, "name:b.txt").center();
    cx.simulate_click(b, Modifiers::none());
    cx.simulate_mouse_down(b, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        b + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.simulate_mouse_move(
        b + point(px(30.), row_h * 2.),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the file drags");
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(
        b + point(px(30.), row_h * 2.),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
}

/// A name longer than the list is wide is cut off: its column stops at the list's width (#1736).
/// The columns of short names beside it stay narrow, but not narrower than a short name needs.
#[gpui::test]
fn a_long_name_doesnt_widen_the_columns_without_end(cx: &mut TestAppContext) {
    let mut names = numbered(40);
    names.push(format!("z{}.txt", "long name ".repeat(40)));
    let (view, cx) = open_list(cx, names);
    let rows = rows_per_column(cx);
    let first = row(cx, 0).expect("drawn");
    let next = row(cx, rows).expect("drawn");
    let long = row(cx, 40).expect("the long name's column is drawn");
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    assert!(
        long.size.width <= list.size.width,
        "the column stops at the list's width: {:?} of {:?}",
        long.size.width,
        list.size.width
    );
    let pitch = next.left() - first.left();
    assert!(
        pitch < long.size.width,
        "the short names' columns stay narrow: {pitch:?}"
    );
    assert!(first.size.width > px(100.), "{:?}", first.size.width);
}

/// How wide `text` is drawn in a row's font.
fn text_width(cx: &mut VisualTestContext, text: &str) -> Pixels {
    cx.update(|window, _| {
        let run = gpui::TextRun {
            len: text.len(),
            font: crate::theme::ui_font_at(gpui::FontWeight::NORMAL),
            color: gpui::Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(
                gpui::SharedString::from(text.to_owned()),
                crate::theme::fs_14(),
                &[run],
                None,
            )
            .width
    })
}

/// Each column is as wide as its own longest name, as File Explorer sizes them (#1736): a long name
/// that fits in the list shows whole, and the columns of short names beside it stay narrow.
#[gpui::test]
fn each_column_is_as_wide_as_its_own_longest_name(cx: &mut TestAppContext) {
    let long = format!("a {}.txt", "long name ".repeat(4));
    let mut names = vec![long.clone()];
    names.extend(numbered(80));
    let (_view, cx) = open_list(cx, names);
    let rows = rows_per_column(cx);
    let first = row(cx, 0).expect("drawn");
    let second = row(cx, rows).expect("the second column is drawn");
    let third = row(cx, 2 * rows).expect("the third column is drawn");
    let wide = second.left() - first.left();
    let narrow = third.left() - second.left();
    assert!(
        wide > narrow,
        "the long name's column is the wider: {wide:?}, {narrow:?}"
    );
    let whole = text_width(cx, &long);
    let shown: &'static str = Box::leak(format!("name:{long}").into_boxed_str());
    assert!(
        drawn(cx, shown).size.width >= whole - px(0.5),
        "the long name shows whole: {:?} of {whole:?}",
        drawn(cx, shown).size.width
    );
}

/// F2 renames the item in place, its box in the item's own column.
#[gpui::test]
fn f2_renames_in_the_column(cx: &mut TestAppContext) {
    let (view, cx) = open_list(cx, numbered(40));
    let first = drawn(cx, "name:f00000.txt").center();
    cx.simulate_click(first, Modifiers::none());
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.renaming.as_ref().map(|r| r.name.to_string())),
        Some("f00000.txt".to_owned())
    );
    let shown = drawn(cx, "rename-box");
    let first = row(cx, 0).expect("drawn");
    assert!(
        shown.left() >= first.left() && shown.right() <= first.right() + px(0.5),
        "the box {shown:?} is in its row {first:?}"
    );
    assert_eq!(shown.size.height, crate::theme::s_24(), "one line");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
}

/// Ctrl+Shift+5 shows the List view, as in File Explorer; the folder remembers it, and it can be
/// the default view of folders that remember none.
#[gpui::test]
fn the_list_view_is_remembered_and_can_be_the_default(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("x.txt", 1)]);
    fs.insert_dir(r"C:\b", vec![file("y.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    let mode = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.view_mode);
    cx.simulate_keystrokes("ctrl-shift-5");
    assert_eq!(mode(cx), ViewMode::List);
    let remembered = cx.update(|_, cx| {
        crate::folder_views::FolderViewStore::global(cx)
            .read(cx)
            .peek(Path::new(r"C:\a"))
            .map(|f| f.view)
    });
    assert_eq!(remembered, Some(ViewMode::List));

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load b", loaded(r"C:\b"));
    assert_eq!(mode(cx), ViewMode::Details, "B has no view of its own");
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back to a", loaded(r"C:\a"));
    assert_eq!(mode(cx), ViewMode::List);

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load b", loaded(r"C:\b"));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.default_view = ViewMode::List, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(mode(cx), ViewMode::List, "B follows the default");
    assert_eq!(
        serde_json::to_value(ViewMode::List).ok(),
        Some(serde_json::Value::String("list".to_owned())),
        "stored by name"
    );
}
