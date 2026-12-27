// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The tip below the pointer that rests on an item (#865): what it says, when it comes and goes,
//! and that it is the only one.

use arke_core::format::format_size;
use gpui::{
    Bounds, Modifiers, MouseButton, Pixels, Point, ScrollDelta, ScrollEvent, point, px, size,
};

use super::status_chip::status_rows;
use super::*;
use crate::explorer::ViewMode;
use crate::tags::TagStore;

const DIR: &str = r"C:\hover";
/// Longer than any tile, and than the Name column of a narrow window.
const LONG: &str = "the minutes of the meeting about the plans for the garden, second draft.txt";

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} drawn"))
}

fn open(cx: &mut TestAppContext, files: Vec<Entry>) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, files);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1200.), px(650.)));
    settle(cx);
    (view, cx)
}

fn move_to(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, None::<MouseButton>, Modifiers::none());
    settle(cx);
}

fn wait(cx: &mut VisualTestContext, time: Duration) {
    cx.executor().advance_clock(time);
    settle(cx);
}

/// The mouse goes to `at` and rests there for as long as the tip takes.
fn rest(cx: &mut VisualTestContext, at: Point<Pixels>) {
    move_to(cx, at);
    wait(cx, Duration::from_secs(1));
}

fn lines(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> Option<Vec<String>> {
    view.update(cx, |v, _| v.hover_info_lines())
}

fn shown(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("hover-tip").is_some()
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn it_says_what_the_mouse_rests_on(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, vec![file("notes.txt", 12), file("tool.exe", 2048)]);
    super::screen::connect(cx);
    let heard = |cx: &mut VisualTestContext| -> Vec<String> {
        let screen = super::screen::Screen::read(cx);
        let tips = screen.with_role("Tooltip");
        tips.map(|tip| tip.label().to_owned()).collect()
    };
    assert!(heard(cx).is_empty());
    let tool = bounds(cx, "name:tool.exe").center();
    move_to(cx, tool);
    assert!(!shown(cx), "not yet");
    rest(cx, tool);
    wait_until(cx, &view, "the version", |v| {
        v.hover_info_lines()
            .is_some_and(|lines| lines[0].contains("7.2.0.1"))
    });
    let said = lines(cx, &view).unwrap();
    assert_eq!(said.len(), 2, "the list shows the name: {said:?}");
    assert!(said[0].ends_with(" · A tool · 7.2.0.1"), "{said:?}");
    assert!(said[1].starts_with(&format_size(2048)), "{said:?}");
    settle(cx);
    let tip = bounds(cx, "hover-tip");
    assert!(tip.top() > tool.y && tip.left() >= tool.x, "{tip:?}");
    // Told to a screen reader as a tooltip, which it reads if it is set to (#2694), and not as
    // news of the list.
    assert_eq!(heard(cx), [said.join("\n")]);
    assert_eq!(status_rows(cx), ["2 items"]);

    // Another item: from the start again.
    let notes = bounds(cx, "name:notes.txt").center();
    move_to(cx, notes);
    assert!(!shown(cx));
    wait(cx, Duration::from_secs(1));
    let said = lines(cx, &view).unwrap();
    assert!(said[1].starts_with(&format_size(12)), "{said:?}");

    let below = point(notes.x, bounds(cx, "status-row").top() - px(20.));
    move_to(cx, below);
    assert_eq!(lines(cx, &view), None);
    assert!(!shown(cx));

    // It doesn't need the row under the list.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.status_chip = false, cx));
    });
    rest(cx, notes);
    assert!(shown(cx));
}

/// A press, the wheel and a key send it away, and it stays away until the mouse has been
/// elsewhere. The press does what it does without it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn it_is_never_in_the_way(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, vec![file("a.txt", 1), file("b.txt", 1)]);
    let at = bounds(cx, "row-0").center();
    let away = point(at.x, bounds(cx, "status-row").top() - px(20.));

    rest(cx, at);
    assert!(shown(cx));
    cx.simulate_click(at, Modifiers::none());
    settle(cx);
    assert!(!shown(cx));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
    rest(cx, at + point(px(2.), px(0.)));
    assert!(!shown(cx), "still on the item pressed");

    move_to(cx, away);
    rest(cx, at);
    assert!(shown(cx));
    cx.simulate_keystrokes("down");
    settle(cx);
    assert!(!shown(cx));

    move_to(cx, away);
    rest(cx, at);
    assert!(shown(cx));
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Lines(point(0., -1.)),
        ..ScrollEvent::default()
    });
    settle(cx);
    assert!(!shown(cx));

    // Pressed before it came: it doesn't come.
    move_to(cx, away);
    move_to(cx, at);
    cx.simulate_click(at, Modifiers::none());
    wait(cx, Duration::from_secs(2));
    assert!(!shown(cx));
}

/// A mouse on its way along a row isn't resting, however long the way is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_moving_mouse_shows_nothing(cx: &mut TestAppContext) {
    let (_view, cx) = open(cx, vec![file("a.txt", 1)]);
    let row = bounds(cx, "row-0");
    for step in 1..=8_u8 {
        let x = row.left() + px(20. * f32::from(step));
        move_to(cx, point(x, row.center().y));
        wait(cx, Duration::from_millis(400));
        assert!(!shown(cx), "step {step}");
    }
    wait(cx, Duration::from_secs(1));
    assert!(shown(cx), "now it rests");
    // Where it is by now, and it stays there.
    let tip = bounds(cx, "hover-tip");
    assert!(tip.left() >= row.left() + px(160.));
    move_to(cx, point(row.left() + px(60.), row.center().y));
    assert_eq!(bounds(cx, "hover-tip"), tip);
}

/// The name only where the view cuts it off, and the tags by name, all in the one tip.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn it_tells_what_the_view_leaves_out(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, vec![file("a.txt", 1), file(LONG, 1)]);
    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| {
            let tag = store.make_tag("Garden", None, cx).unwrap();
            store.set(&[Path::new(DIR).join(LONG)], tag, true, cx);
        });
    });
    settle(cx);
    // Of the item drawn as `row`.
    let said_of = |cx: &mut VisualTestContext, row: &'static str| {
        let at = bounds(cx, row).center();
        rest(cx, at);
        assert!(shown(cx), "{row}");
        lines(cx, &view).unwrap()
    };
    assert_eq!(said_of(cx, "row-0").len(), 2);
    // The columns of List are as wide as their names.
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::List, cx));
    settle(cx);
    let said = said_of(cx, "row-1");
    assert_eq!(said.len(), 3, "{said:?}");
    assert_eq!(said[2], "Garden");

    for mode in [
        ViewMode::Details,
        ViewMode::Icons,
        ViewMode::Photos,
        ViewMode::Columns,
    ] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        cx.simulate_resize(size(px(700.), px(650.)));
        settle(cx);
        let row = if mode == ViewMode::Photos {
            "photo-1"
        } else if mode == ViewMode::Icons {
            "tile-visual-1"
        } else {
            "row-1"
        };
        let said = said_of(cx, row);
        assert_eq!(said.len(), 4, "{mode:?}: {said:?}");
        assert_eq!((said[0].as_str(), said[3].as_str()), (LONG, "Garden"));
    }
}

/// Another view or folder under a mouse that doesn't move (a command from outside) has no tip of
/// what was there before.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn it_goes_with_the_view_and_the_folder(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, vec![dir("in"), file("a.txt", 1)]);
    let at = bounds(cx, "row-1").center();
    rest(cx, at);
    assert!(shown(cx));
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Icons, cx));
    settle(cx);
    assert!(!shown(cx), "another view");

    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Details, cx));
    settle(cx);
    let away = point(at.x, bounds(cx, "status-row").top() - px(20.));
    move_to(cx, away);
    rest(cx, at);
    assert!(shown(cx));
    let up = std::path::PathBuf::from(r"C:\");
    view.update(cx, |v, cx| v.navigate(up, NavKind::New, cx));
    settle(cx);
    wait_until(cx, &view, "another folder", |v| {
        v.hover_info_lines().is_none()
    });
    settle(cx);
    assert!(!shown(cx), "another folder");
}

/// The columns before the current one have it too.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_columns_beside_the_folder_have_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![dir("one"), file("beside.txt", 12)]);
    fs.insert_dir(format!(r"{DIR}\one"), vec![file("x.txt", 1)]);
    let inner = format!(r"{DIR}\one");
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), &inner);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&inner));
    cx.simulate_resize(size(px(1600.), px(650.)));
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Columns, cx));
    wait_until(cx, &view, "the column beside it", |v| {
        v.parent_column_names().len() == 2
    });
    settle(cx);
    let at = bounds(cx, "parent-row-1").center();
    rest(cx, at);
    let said = lines(cx, &view).unwrap();
    assert!(said[1].starts_with(&format_size(12)), "{said:?}");
    assert!(shown(cx));
}

/// At the bottom of the window it is above the pointer, whole.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn it_stays_inside_the_window(cx: &mut TestAppContext) {
    let files = (0..60).map(|n| file(&format!("{n:02}.txt"), 1)).collect();
    let (view, cx) = open(cx, files);
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    let lowest = (0..60)
        .filter_map(|ix| cx.debug_bounds(format!("row-{ix}").leak()))
        .filter(|row| row.bottom() <= list.bottom())
        .last()
        .expect("rows");
    let at = lowest.center();
    rest(cx, at);
    let tip = bounds(cx, "hover-tip");
    assert!(tip.bottom() < at.y, "{tip:?} above {at:?}");
}
