// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The same presses, keys and rectangles do the same in every list of items: a folder's rows, the
//! column view's current column, search results and the Recycle Bin (docs/architecture.md, "Lists
//! of items"), and the settings about items change them all. What is selected is read as a screen
//! reader does. A list that comes to do any of it in a way of its own fails here.

use gpui::{Modifiers, MouseButton, Pixels, Point, TouchPhase, point, px};

use super::screen::{self, Screen};
use super::touch::{swipe, touch};
use super::*;
use crate::explorer::{InvertSelection, ViewMode};
use crate::settings::Density;

const NAMES: [&str; 5] = ["f0_x.txt", "f1_x.txt", "f2_x.txt", "f3_x.txt", "f4_x.txt"];

/// A list with [`NAMES`] in it, from the top.
struct List {
    what: &'static str,
    /// Where its first row starts.
    origin: Point<Pixels>,
    row: Pixels,
}

impl List {
    /// On the name of row `ix`.
    fn on(&self, ix: usize) -> Point<Pixels> {
        self.origin + point(px(60.), self.row * (ix as f32 + 0.5))
    }

    /// In the empty space under the rows.
    fn blank(&self) -> Point<Pixels> {
        self.origin + point(px(200.), self.row * (NAMES.len() as f32 + 2.5))
    }

    /// Drags a rectangle from the empty space to row `ix`.
    fn drag_up_to(&self, cx: &mut VisualTestContext, ix: usize, held: Modifiers) {
        let to = self.on(ix);
        cx.simulate_mouse_down(self.blank(), MouseButton::Left, held);
        cx.simulate_mouse_move(to, Some(MouseButton::Left), held);
        cx.simulate_mouse_up(to, MouseButton::Left, held);
    }

    /// The rows selected are these.
    #[track_caller]
    fn expect(&self, cx: &mut VisualTestContext, rows: &[usize], after: &str) {
        cx.run_until_parked();
        let screen = Screen::read(cx);
        let selected: Vec<usize> = NAMES
            .iter()
            .enumerate()
            .filter(|(_, name)| {
                screen
                    .with_role("ListBoxOption")
                    .any(|n| n.label().starts_with(**name) && n.selected() == Some(true))
            })
            .map(|(ix, _)| ix)
            .collect();
        assert_eq!(selected, rows, "{}, after {after}", self.what);
    }
}

/// What every list does.
fn selects_like_every_list(list: &List, cx: &mut VisualTestContext) {
    let (none, ctrl, shift) = (Modifiers::none(), Modifiers::control(), Modifiers::shift());

    // The press selects, not its release. In a selection of several it may start a drag of them
    // all, so there the release does.
    cx.simulate_mouse_down(list.on(1), MouseButton::Left, none);
    list.expect(cx, &[1], "a press");
    cx.simulate_mouse_up(list.on(1), MouseButton::Left, none);
    list.expect(cx, &[1], "its release");
    cx.simulate_click(list.on(3), ctrl);
    list.expect(cx, &[1, 3], "Ctrl+click");
    cx.simulate_mouse_down(list.on(1), MouseButton::Left, none);
    list.expect(cx, &[1, 3], "a press on one of two");
    cx.simulate_mouse_up(list.on(1), MouseButton::Left, none);
    list.expect(cx, &[1], "its release");
    cx.simulate_click(list.on(3), shift);
    list.expect(cx, &[1, 2, 3], "Shift+click");
    cx.simulate_click(list.on(2), ctrl);
    list.expect(cx, &[1, 3], "Ctrl+click on a selected one");

    // Keys, from the row last clicked.
    cx.simulate_keystrokes("down");
    list.expect(cx, &[3], "Down");
    cx.simulate_keystrokes("shift-up shift-up");
    list.expect(cx, &[1, 2, 3], "Shift+Up twice");
    cx.simulate_keystrokes("shift-end");
    list.expect(cx, &[3, 4], "Shift+End, from where Shift started");
    cx.simulate_keystrokes("home");
    list.expect(cx, &[0], "Home");
    cx.simulate_keystrokes("ctrl-down ctrl-down");
    list.expect(cx, &[0], "Ctrl+Down only takes the cursor along");
    cx.simulate_keystrokes("ctrl-space");
    list.expect(cx, &[0, 2], "Ctrl+Space");
    cx.simulate_keystrokes("ctrl-end shift-pageup");
    list.expect(cx, &[0, 1, 2], "Shift+Page Up from the last one picked");
    cx.simulate_keystrokes("pagedown down");
    list.expect(cx, &[4], "Page Down, and Down at the end");
    cx.dispatch_action(InvertSelection);
    list.expect(cx, &[0, 1, 2, 3], "Invert selection");
    cx.simulate_keystrokes("ctrl-a");
    list.expect(cx, &[0, 1, 2, 3, 4], "Ctrl+A");

    // Rectangles.
    cx.simulate_click(list.blank(), none);
    list.expect(cx, &[], "a click beside the items");
    list.drag_up_to(cx, 3, none);
    list.expect(cx, &[3, 4], "a rectangle");
    list.drag_up_to(cx, 2, ctrl);
    list.expect(cx, &[2], "a rectangle with Ctrl, which flips");
    list.drag_up_to(cx, 4, none);
    list.expect(cx, &[4], "a rectangle, which starts over");

    // A finger, down on an item that isn't selected: with nothing to scroll it draws one too.
    let (from, to) = (list.on(3), list.on(1));
    touch(cx, 1, TouchPhase::Started, from);
    swipe(cx, 1, from, to - from, 6);
    touch(cx, 1, TouchPhase::Ended, to);
    list.expect(cx, &[1, 2, 3], "a finger's rectangle");
}

/// What the settings and the resting mouse do in every list, whose first rows are [`NAMES`]: check
/// boxes, the row density, names without their extension, the tip on an item, and pointing to
/// select.
fn shows_items_like_every_list(list: &List, cx: &mut VisualTestContext) {
    let none = Modifiers::none();
    let away = |cx: &mut VisualTestContext| {
        cx.simulate_click(list.blank(), none);
        list.expect(cx, &[], "a click beside the items");
    };
    let rest_on = |cx: &mut VisualTestContext, at: Point<Pixels>| {
        cx.simulate_mouse_move(at, None, none);
        cx.executor().advance_clock(Duration::from_secs(1));
        kit::draw(cx);
    };

    // The tip, where the mouse rests; it selects nothing while a click doesn't open.
    away(cx);
    rest_on(cx, list.on(2));
    assert!(cx.debug_bounds("hover-tip").is_some(), "{}", list.what);
    list.expect(cx, &[], "the mouse resting on an item");
    rest_on(cx, list.blank());
    assert!(cx.debug_bounds("hover-tip").is_none(), "{}", list.what);

    // Check boxes pick one after another without a key, in rows of the density chosen.
    kit::change(cx, |s| {
        s.show_checkboxes = true;
        s.density = Density::Compact;
    });
    kit::draw(cx);
    let boxes = ["item-check-0", "item-check-1", "item-check-3"];
    let boxes = boxes.map(|selector| kit::bounds(cx, selector).center());
    let row = boxes[1].y - boxes[0].y;
    assert_eq!(row, crate::theme::h_row_compact(), "{}", list.what);
    cx.simulate_click(boxes[1], none);
    cx.simulate_click(boxes[2], none);
    list.expect(cx, &[1, 3], "two check boxes");
    cx.simulate_click(boxes[1], none);
    list.expect(cx, &[3], "one of them again");
    // Beside a box and up to the row's edges is still the box (#2739).
    let edge = row / 2. - px(2.);
    cx.simulate_click(boxes[1] + point(px(-16.), edge), none);
    list.expect(cx, &[1, 3], "below and left of a box, in its row");
    cx.simulate_click(boxes[1] + point(px(12.), -edge), none);
    list.expect(cx, &[3], "above and right of it");
    cx.simulate_keystrokes("shift-down");
    list.expect(cx, &[1, 2], "Shift+Down from the box last pressed");
    kit::change(cx, |s| {
        s.show_checkboxes = false;
        s.density = Density::Standard;
    });

    // Resting on an item selects it while a click opens.
    away(cx);
    kit::change(cx, |s| s.single_click = true);
    rest_on(cx, list.on(3));
    list.expect(cx, &[3], "the mouse resting while a click opens");
    kit::change(cx, |s| s.single_click = false);

    let extensions = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let screen = Screen::read(cx);
        let mut items = screen.with_role("ListBoxOption");
        items.any(|item| item.label().starts_with(NAMES[0]))
    };
    assert!(extensions(cx), "{}", list.what);
    kit::change(cx, |s| s.show_extensions = false);
    assert!(!extensions(cx), "{}", list.what);
    kit::change(cx, |s| s.show_extensions = true);
}

/// The menu of every list's items: the right press picks what it is for, letting go opens it, and
/// it has the keyboard until it closes.
fn opens_its_menu_like_every_list(list: &List, cx: &mut VisualTestContext) {
    let (none, ctrl) = (Modifiers::none(), Modifiers::control());
    let open = |cx: &mut VisualTestContext| side_menus::labels(cx).is_some();

    cx.simulate_click(list.on(1), none);
    cx.simulate_click(list.on(2), ctrl);
    cx.simulate_mouse_down(list.on(3), MouseButton::Right, none);
    list.expect(cx, &[3], "a right press on another item");
    assert!(!open(cx), "{}: a menu before the release", list.what);
    cx.simulate_mouse_up(list.on(3), MouseButton::Right, none);
    assert!(open(cx), "{}: no menu after the release", list.what);

    // The list's keys are nobody's until it closes (#2428).
    cx.simulate_keystrokes("ctrl-a shift-down ctrl-space");
    list.expect(cx, &[3], "the list's keys in its menu");
    assert!(open(cx), "{}: a key of the list closed its menu", list.what);
    cx.simulate_keystrokes("escape");
    assert!(!open(cx), "{}: Esc closes the menu", list.what);
    cx.simulate_keystrokes("up");
    list.expect(cx, &[2], "Up, once the list has the keys again");

    // One of several selected: the menu is for them all. A press outside closes it, and is a press
    // like any other.
    cx.simulate_click(list.on(1), ctrl);
    kit::right_click_at(cx, list.on(2));
    list.expect(cx, &[1, 2], "a right click on one of several");
    assert!(open(cx), "{}: no menu for several", list.what);
    cx.simulate_click(list.on(4), none);
    list.expect(cx, &[4], "a click beside the menu");
    assert!(!open(cx), "{}: a click beside the menu", list.what);
}

/// What every list does whose keys aren't a search box's: typing goes to the item named so.
fn typing_goes_to_a_name(list: &List, shell: &FakeShell, cx: &mut VisualTestContext) {
    let beeps = || shell.beeps.load(Ordering::Relaxed);
    let before = beeps();
    cx.simulate_click(list.blank(), Modifiers::none());
    cx.simulate_keystrokes("f 3");
    list.expect(cx, &[3], "the start of a name");
    assert_eq!(beeps(), before, "{}: each key matched", list.what);
    cx.simulate_keystrokes("q");
    list.expect(cx, &[3], "a key no name has there");
    assert_eq!(beeps(), before + 1, "{}: which it says", list.what);
}

/// A folder with [`NAMES`] in it, open and loaded, in a whole window: that is what follows a
/// finger.
fn open_folder<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("p")]);
    fs.insert_dir(r"C:\p", NAMES.map(|n| file(n, 1)).into());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(shell), r"C:\p");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    screen::connect(cx);
    cx.run_until_parked();
    (view, cx)
}

/// The list `view` draws, whose rows start `left` from its left edge.
fn list_of(
    what: &'static str,
    view: &Entity<Explorer>,
    left: Pixels,
    cx: &mut VisualTestContext,
) -> List {
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    List {
        what,
        origin: bounds.origin + point(left, px(0.)),
        row,
    }
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_selects_like_every_list(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = open_folder(cx, &shell);
    let list = list_of("a folder", &view, px(0.), cx);
    shows_items_like_every_list(&list, cx);
    opens_its_menu_like_every_list(&list, cx);
    selects_like_every_list(&list, cx);
    typing_goes_to_a_name(&list, &shell, cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_current_column_selects_like_every_list(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = open_folder(cx, &shell);
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Columns, cx));
    wait_until(cx, &view, "the parent's column", |v| {
        v.view_mode == ViewMode::Columns
    });
    let all = list_of("the current column", &view, px(0.), cx);
    let parent = wait_drawn(cx, "parent-column");
    let left = parent.right() - all.origin.x;
    let list = list_of("the current column", &view, left, cx);
    shows_items_like_every_list(&list, cx);
    opens_its_menu_like_every_list(&list, cx);
    selects_like_every_list(&list, cx);
    typing_goes_to_a_name(&list, &shell, cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_results_select_like_every_list(cx: &mut TestAppContext) {
    let (view, cx) = open_folder(cx, &Arc::default());
    cx.dispatch_action(FocusSearch);
    // Exactly this: no "Similar results" row, which the keys stop at too.
    cx.simulate_input("'_x");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 5);
    view.update(cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Name, cx);
    });
    cx.run_until_parked();
    let list = list_of("search results", &view, px(0.), cx);
    shows_items_like_every_list(&list, cx);
    opens_its_menu_like_every_list(&list, cx);
    selects_like_every_list(&list, cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_recycle_bin_selects_like_every_list(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = open_recycle_page(cx, &shell, &NAMES);
    let bounds = wait_drawn(cx, "recycle-list");
    let list = List {
        what: "the Recycle Bin",
        origin: bounds.origin,
        row: crate::theme::h_row(),
    };
    shows_items_like_every_list(&list, cx);
    opens_its_menu_like_every_list(&list, cx);
    selects_like_every_list(&list, cx);
    typing_goes_to_a_name(&list, &shell, cx);
}

/// Where what is drawn as `selector` is.
fn wait_drawn(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Bounds<Pixels> {
    wait_screen(cx, selector, |cx| cx.debug_bounds(selector).is_some());
    cx.debug_bounds(selector).expect("just seen")
}
