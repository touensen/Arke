// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the details columns' labels in Settings › Browsing (#2229): they show the order
//! the details header has, a click still shows or hides a column, and a label is moved by dragging
//! it or with the keyboard, the header following at once.

use gpui::{Bounds, Modifiers, MouseButton, Pixels, Point, point, px, size};

use super::tests_columns::{header_names, header_read};
use super::*;
use crate::prefs::Col;
use crate::settings::SettingsStore;

fn redraw(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// A window on `C:\s` whose columns are app-wide (folder views off, so a header's drag saves the
/// order every folder has), tall enough for all of Settings › Browsing, with a screen reader
/// connected.
fn window(cx: &mut TestAppContext) -> &mut VisualTestContext {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(size(px(1400.), px(3000.)));
    screen::connect(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.remember_folder_views = false, cx);
        });
    });
    redraw(cx);
    cx
}

/// Opens Settings › Browsing.
fn open_browsing(cx: &mut VisualTestContext) {
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_browsing"));
    redraw(cx);
}

/// Where `col`'s label is drawn.
fn label(cx: &mut VisualTestContext, col: Col) -> Bounds<Pixels> {
    let selector: &'static str = format!("col-chip {}", col.key()).leak();
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// The labels as they are drawn, line by line and left to right.
fn label_order(cx: &mut VisualTestContext) -> Vec<Col> {
    let mut drawn: Vec<(Col, (f32, f32))> = Col::MOVABLE
        .into_iter()
        .map(|col| {
            let at = label(cx, col);
            (col, (f32::from(at.top()), f32::from(at.left())))
        })
        .collect();
    drawn.sort_by(|(_, a), (_, b)| a.partial_cmp(b).expect("a place on the page"));
    drawn.into_iter().map(|(col, _)| col).collect()
}

/// The order the settings hold, which the header draws.
fn saved_order(cx: &mut VisualTestContext) -> [Col; Col::MOVABLE.len()] {
    crate::prefs::parse_order(&settings(cx).column_order)
}

/// Drags from `from` to `to` as the mouse does: a little first, so it is a drag.
fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from + point(px(-12.), px(0.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    redraw(cx);
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    redraw(cx);
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    redraw(cx);
}

/// What a screen reader was told last: one of the page's status lines reads `text`.
fn told(cx: &mut VisualTestContext, text: &str) -> bool {
    screen::Screen::read(cx)
        .with_role("Status")
        .any(|n| n.label() == text)
}

/// What a screen reader reads as focused.
fn reads(cx: &mut VisualTestContext) -> Option<String> {
    redraw(cx);
    screen::Screen::read(cx)
        .focused()
        .map(|n| n.label().to_owned())
}

/// A header dragged to another place moves its column's label there in Settings too: the labels
/// show the order the header has.
#[gpui::test]
fn the_labels_show_the_order_a_dragged_header_saved(cx: &mut TestAppContext) {
    let cx = window(cx);
    assert_eq!(
        header_read(cx),
        header_names(&[Col::Name, Col::Modified, Col::Type, Col::Size])
    );
    let (from, to) = (
        cx.debug_bounds("details-header-size")
            .expect("Size's header"),
        cx.debug_bounds("details-header-modified")
            .expect("Modified's header"),
    );
    drag(cx, from.center(), to.center());
    assert_eq!(
        header_read(cx),
        header_names(&[Col::Name, Col::Size, Col::Modified, Col::Type])
    );
    assert_eq!(saved_order(cx)[..2], [Col::Size, Col::Modified]);

    open_browsing(cx);
    assert_eq!(label_order(cx), saved_order(cx));
}

/// A label dragged onto the near half of another goes before it, onto the far half after it; the
/// header has the new order at once. Let go where it already is, nothing changes.
#[gpui::test]
fn dragging_a_label_reorders_the_header(cx: &mut TestAppContext) {
    let cx = window(cx);
    open_browsing(cx);
    assert_eq!(label_order(cx), Col::MOVABLE);

    let (size, modified) = (label(cx, Col::Size), label(cx, Col::Modified));
    let near = point(modified.left() + px(4.), modified.center().y);
    drag(cx, size.center(), near);
    let order = saved_order(cx);
    assert_eq!(order[..2], [Col::Size, Col::Modified], "before Modified");
    assert_eq!(label_order(cx), order);
    assert_eq!(crate::prefs::order(), order, "the header's order");
    assert!(settings(cx).show_size, "a drag doesn't show or hide it");

    let (created, kind) = (label(cx, Col::Created), label(cx, Col::Type));
    let far = point(kind.right() - px(4.), kind.center().y);
    drag(cx, created.center(), far);
    let order = saved_order(cx);
    assert_eq!(
        order[..4],
        [Col::Size, Col::Modified, Col::Type, Col::Created],
        "after Type"
    );
    assert_eq!(label_order(cx), order);

    let created = label(cx, Col::Created);
    drag(
        cx,
        created.center(),
        created.center() + point(px(2.), px(0.)),
    );
    assert_eq!(saved_order(cx), order, "where it was");

    // Back in the folder, the header reads the same order.
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert_eq!(
        header_read(cx),
        header_names(&[Col::Name, Col::Size, Col::Modified, Col::Type])
    );
}

/// A click on a label still shows or hides its column, and leaves the order alone.
#[gpui::test]
fn clicking_a_label_still_shows_or_hides_its_column(cx: &mut TestAppContext) {
    let cx = window(cx);
    open_browsing(cx);
    assert!(!settings(cx).show_extension);
    let extension = label(cx, Col::Extension);
    cx.simulate_click(extension.center(), Modifiers::none());
    redraw(cx);
    assert!(settings(cx).show_extension, "shown");
    assert!(settings(cx).column_order.is_empty(), "the order as it was");
    assert_eq!(label_order(cx), Col::MOVABLE);
    let extension = label(cx, Col::Extension);
    cx.simulate_click(extension.center(), Modifiers::none());
    redraw(cx);
    assert!(!settings(cx).show_extension, "hidden again");
}

/// From the keyboard, Alt with Left or Right moves the label one place, Shift+Alt with Home or End
/// to an end; the keyboard stays on it, and a screen reader is told its new place.
#[gpui::test]
fn a_label_moves_with_the_keyboard(cx: &mut TestAppContext) {
    let cx = window(cx);
    open_browsing(cx);
    let count = Col::MOVABLE.len();
    let name = Col::Size.label().into_owned();
    // The keyboard onto Size's label, which the click shows and hides again.
    for _ in 0..2 {
        let size = label(cx, Col::Size);
        cx.simulate_click(size.center(), Modifiers::none());
        redraw(cx);
    }
    assert!(settings(cx).show_size);
    assert_eq!(reads(cx).as_deref(), Some(name.as_str()));

    cx.simulate_keystrokes("alt-left");
    redraw(cx);
    let order = saved_order(cx);
    assert_eq!(
        order[count - 2..],
        [Col::Size, Col::Bitrate],
        "one place left"
    );
    assert_eq!(label_order(cx), order);
    assert!(told(
        cx,
        &crate::key_reorder::position_text(count - 2, count)
    ));
    assert_eq!(reads(cx).as_deref(), Some(name.as_str()), "still on Size");

    cx.simulate_keystrokes("alt-shift-home");
    redraw(cx);
    assert_eq!(saved_order(cx)[0], Col::Size, "first");
    assert_eq!(crate::prefs::order()[0], Col::Size, "the header's first");
    assert!(told(cx, &crate::key_reorder::position_text(0, count)));

    cx.simulate_keystrokes("alt-right");
    redraw(cx);
    assert_eq!(saved_order(cx)[..2], [Col::Modified, Col::Size]);
    assert!(told(cx, &crate::key_reorder::position_text(1, count)));

    cx.simulate_keystrokes("alt-end");
    redraw(cx);
    assert_eq!(saved_order(cx), Col::MOVABLE, "last, where it began");
    assert_eq!(reads(cx).as_deref(), Some(name.as_str()));
}
