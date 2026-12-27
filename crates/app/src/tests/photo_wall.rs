// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the photo wall (#289, `explorer/photos.rs`): a folder is laid out at its
//! pictures' own shapes, and the keyboard, clicks, Ctrl+wheel and the timeline work on it.

use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollEvent, point, px};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::*;
use crate::explorer::ViewMode;

/// Shapes of the pictures, in name order: landscape, portrait, 2:1, 1:2, square...
const SHAPES: [(u32, u32); 12] = [
    (400, 300),
    (300, 400),
    (400, 200),
    (200, 400),
    (300, 300),
    (400, 300),
    (300, 400),
    (400, 300),
    (200, 400),
    (400, 200),
    (300, 300),
    (400, 300),
];

/// `C:\wall`: a folder, then twelve pictures taken a day apart in December 2026, named in that
/// order.
fn wall_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let mut entries = vec![dir("albums")];
    for i in 0..SHAPES.len() {
        let name = format!("2026-12-{:02}.png", i + 1);
        let (entry, bytes) = picture(i, i + 1, &name);
        entries.push(entry);
        fs.set_content(format!(r"C:\wall\{name}"), bytes);
    }
    fs.insert_dir(r"C:\wall", entries);
    fs
}

/// A picture of shape `SHAPES[shape]` taken on `day` December 2026, named `name`, and its bytes.
fn picture(shape: usize, day: usize, name: &str) -> (Entry, Vec<u8>) {
    let (w, h) = SHAPES[shape % SHAPES.len()];
    let days = arke_core::time::days_from_civil(2026, 12, i64::try_from(day).unwrap());
    let secs = u64::try_from(days * 86_400 + 12 * 3600).unwrap();
    let bytes = png_bytes(w, h);
    let entry = Entry::new(
        name,
        EntryKind::File,
        bytes.len() as u64,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
        0,
    );
    (entry, bytes)
}

/// Adds picture `name` (as [`picture`]) to `C:\wall`.
fn add_picture(fs: &FakeFs, shape: usize, day: usize, name: &str) {
    let (entry, bytes) = picture(shape, day, name);
    fs.set_content(format!(r"C:\wall\{name}"), bytes);
    fs.add_entry(std::path::Path::new(r"C:\wall"), entry);
}

/// Every item's cell, by name.
fn cells_by_name(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
) -> std::collections::HashMap<String, crate::explorer::photos::layout::Cell> {
    let names: Vec<String> = view.update(cx, |v, _| {
        v.view()
            .map_or_default(|list| list.iter().map(|e| e.name.to_string()).collect())
    });
    names.into_iter().zip(cells(view, cx)).collect()
}

/// F5, then waits until the list has `len` items and `known` pictures' headers have been read
/// (those of pictures that went are kept).
fn refresh_to(view: &Entity<Explorer>, cx: &mut VisualTestContext, len: usize, known: usize) {
    cx.simulate_keystrokes("f5");
    wait_until(cx, view, "the change", |v| {
        v.view().is_some_and(|l| l.len() == len) && v.photo_headers_known_for_test() >= known
    });
    redraw(cx);
}

/// The wall shown and every picture's header read, drawn once more with them.
fn open_wall(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let (view, cx) = setup(cx, wall_fs(), Arc::new(FakeShell::default()), r"C:\wall");
    wait_until(cx, &view, "load", loaded(r"C:\wall"));
    cx.simulate_keystrokes("ctrl-shift-9");
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::Photos);
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == SHAPES.len()
    });
    redraw(cx);
    (view, cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn cells(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
) -> Vec<crate::explorer::photos::layout::Cell> {
    view.update(cx, |v, _| v.photo_cells_for_test())
        .expect("the wall is laid out")
        .1
}

/// Each picture keeps its own shape (nothing cropped), the folder is a square tile, nothing
/// overlaps, and the pictures are drawn.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_wall_lays_a_folder_out_at_its_pictures_shapes(cx: &mut TestAppContext) {
    let (view, cx) = open_wall(cx);
    let (cols, _) = view
        .update(cx, |v, _| v.photo_cells_for_test())
        .expect("laid out");
    assert!(cols >= 2, "{cols} columns");
    let cells = cells(&view, cx);
    let names: Vec<String> = view.update(cx, |v, _| {
        v.view()
            .map_or_default(|list| list.iter().map(|e| e.name.to_string()).collect())
    });
    assert_eq!(cells.len(), names.len());
    let cell = |name: &str| cells[names.iter().position(|n| n == name).unwrap()];
    let portrait = cell("2026-12-02.png");
    assert!(
        (portrait.h / portrait.w - 4. / 3.).abs() < 0.01,
        "{portrait:?}"
    );
    let wide = cell("2026-12-03.png");
    assert!((wide.h / wide.w - 0.5).abs() < 0.01, "{wide:?}");
    let folder = cell("albums");
    assert!((folder.h - folder.w).abs() < 0.01, "{folder:?}");
    for (i, a) in cells.iter().enumerate() {
        for b in &cells[i + 1..] {
            let apart =
                a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y;
            assert!(apart, "{a:?} and {b:?} overlap");
        }
    }
    assert!(cx.debug_bounds("photo-0").is_some(), "the folder is drawn");
    assert!(cx.debug_bounds("photo-1").is_some(), "a picture is drawn");
}

/// Up and Down stay in the column, Left and Right go through the folder's order, Home and End to
/// the ends, Shift extends, a click picks.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_keyboard_and_clicks_select_on_the_wall(cx: &mut TestAppContext) {
    let (view, cx) = open_wall(cx);
    let cells = cells(&view, cx);
    let cursor = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.cursor);
    // The first picture with another under it, however many columns the window fits.
    let from = (0..cells.len())
        .find(|&i| {
            cells
                .iter()
                .any(|c| (c.x - cells[i].x).abs() < 0.5 && c.y > cells[i].y)
        })
        .expect("a column with two pictures");
    cx.simulate_keystrokes("home");
    assert_eq!(cursor(cx), Some(0));
    for _ in 0..from {
        cx.simulate_keystrokes("right");
    }
    assert_eq!(cursor(cx), Some(from));
    cx.simulate_keystrokes("down");
    let below = cursor(cx).unwrap();
    assert_ne!(below, from, "a picture under it: {cells:?}");
    assert_eq!(cells[below].x, cells[from].x, "in the same column");
    assert!(cells[below].y > cells[from].y);
    cx.simulate_keystrokes("up");
    assert_eq!(cursor(cx), Some(from), "and back up");
    cx.simulate_keystrokes("end");
    assert_eq!(cursor(cx), Some(SHAPES.len()));
    // From the last up to the picture above it, in the folder's order.
    cx.simulate_keystrokes("shift-up");
    assert!(view.update(cx, |v, _| v.selection.len()) >= 2);
    cx.simulate_keystrokes("home");
    redraw(cx);
    let bounds = cx.debug_bounds("photo-1").expect("drawn");
    cx.simulate_click(bounds.center(), Modifiers::none());
    assert_eq!(cursor(cx), Some(1));
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 1);
}

/// A picture dragged onto the folder's tile moves into it, as in the other views.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_picture_dragged_onto_the_folder_moves_in(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, wall_fs(), Arc::clone(&shell), r"C:\wall");
    wait_until(cx, &view, "load", loaded(r"C:\wall"));
    cx.simulate_keystrokes("ctrl-shift-9");
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == SHAPES.len()
    });
    redraw(cx);
    let from = cx.debug_bounds("photo-1").expect("a picture").center();
    let to = cx.debug_bounds("photo-0").expect("the folder").center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from + point(px(30.), px(4.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the drag started");
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Move {
            sources: vec![std::path::PathBuf::from(r"C:\wall\2026-12-01.png")],
            dest: std::path::PathBuf::from(r"C:\wall\albums"),
        }
    );
}

/// The picture last picked stays on screen, where it was, when the wall gets narrower (a pane
/// opened beside it, the window made smaller) and its columns change.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_picked_picture_stays_put_when_the_columns_change(cx: &mut TestAppContext) {
    let (view, cx) = open_wall(cx);
    cx.simulate_resize(gpui::size(px(1400.), px(420.)));
    redraw(cx);
    cx.simulate_keystrokes("end");
    redraw(cx);
    let last = SHAPES.len();
    let place = |cx: &mut VisualTestContext| {
        let top = view.update(cx, |v, _| v.photo_scroll_top());
        let cell = cells(&view, cx)[last];
        (cell.y - top, cell.bottom() - top)
    };
    let (before, _) = place(cx);
    cx.simulate_resize(gpui::size(px(700.), px(420.)));
    redraw(cx);
    let (after, bottom) = place(cx);
    assert!(
        (after - before).abs() < 1.,
        "the same place on screen: {before} then {after}"
    );
    assert!(after >= 0. && bottom > 0., "on screen: {after}..{bottom}");
}

/// A picture deleted from a wall of one row: the ones before it stay and the ones after close the
/// gap (#1148). The delete undone, one renamed in place and one added at the end: the others stay
/// where they were, and the one put back or renamed is where it was.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn only_the_column_that_changed_moves(cx: &mut TestAppContext) {
    let fs = wall_fs();
    let (view, cx) = setup(
        cx,
        Arc::clone(&fs),
        Arc::new(FakeShell::default()),
        r"C:\wall",
    );
    wait_until(cx, &view, "load", loaded(r"C:\wall"));
    cx.simulate_keystrokes("ctrl-shift-9");
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == SHAPES.len()
    });
    redraw(cx);
    let dir = std::path::Path::new(r"C:\wall");
    let start = cells_by_name(&view, cx);
    let full = SHAPES.len() + 1;
    let stays =
        |before: &std::collections::HashMap<String, crate::explorer::photos::layout::Cell>,
         after: &std::collections::HashMap<String, crate::explorer::photos::layout::Cell>,
         what: &str| {
            for (name, now) in after {
                if let Some(was) = before.get(name) {
                    assert_eq!(was, now, "{what}: {name} stays");
                }
            }
        };

    // Deleted.
    let gone = start["2026-12-05.png"];
    fs.remove(dir, "2026-12-05.png");
    refresh_to(&view, cx, full - 1, SHAPES.len());
    let deleted = cells_by_name(&view, cx);
    for (name, now) in &deleted {
        if name.as_str() < "2026-12-05" {
            assert_eq!(&start[name], now, "{name} is before it");
        }
    }
    assert!(
        deleted
            .values()
            .any(|c| (c.x - gone.x).abs() < 0.5 && (c.y - gone.y).abs() < 0.5),
        "its place is taken"
    );

    // Put back: everything as it was.
    add_picture(&fs, 4, 5, "2026-12-05.png");
    refresh_to(&view, cx, full, SHAPES.len());
    assert_eq!(cells_by_name(&view, cx), start, "undone");

    // Renamed, still between the same neighbors: it keeps its place, nothing else moves.
    fs.remove(dir, "2026-12-07.png");
    add_picture(&fs, 6, 7, "2026-12-07 edited.png");
    refresh_to(&view, cx, full, SHAPES.len() + 1);
    let renamed = cells_by_name(&view, cx);
    assert_eq!(renamed["2026-12-07 edited.png"], start["2026-12-07.png"]);
    stays(&start, &renamed, "a rename");

    // One more at the end: the others don't move.
    add_picture(&fs, 0, 31, "2026-12-31.png");
    refresh_to(&view, cx, full + 1, SHAPES.len() + 2);
    let added = cells_by_name(&view, cx);
    stays(&renamed, &added, "one added at the end");
}

/// Sorted another way and back, the wall is laid out anew in the list's order: the wall from
/// before, patched around a picture that came into the middle, doesn't return.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sorting_back_lays_the_wall_out_in_order(cx: &mut TestAppContext) {
    let fs = wall_fs();
    let (view, cx) = setup(
        cx,
        Arc::clone(&fs),
        Arc::new(FakeShell::default()),
        r"C:\wall",
    );
    wait_until(cx, &view, "load", loaded(r"C:\wall"));
    cx.simulate_keystrokes("ctrl-shift-9");
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == SHAPES.len()
    });
    redraw(cx);
    add_picture(&fs, 0, 2, "2026-12-01 b.png");
    refresh_to(&view, cx, SHAPES.len() + 2, SHAPES.len() + 1);
    let patched = cells(&view, cx);

    for (ascending, first) in [(false, "2026-12-12"), (true, "2026-12-01")] {
        sort_by_name(&view, cx, ascending, first);
    }
    let (cols, back) = view
        .update(cx, |v, _| v.photo_cells_for_test())
        .expect("laid out");
    assert_ne!(back, patched, "laid out anew");
    for pair in back[..cols].windows(2) {
        assert!(
            pair[0].x < pair[1].x && (pair[0].y - pair[1].y).abs() < 0.5,
            "the first row runs in the list's order: {pair:?}"
        );
    }
}

/// A folder whose shapes were read while it was open looks the same after sorting it another way
/// and back (#1545).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_wall_is_the_same_sorted_another_way_and_back(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, wall_fs(), Arc::new(FakeShell::default()), r"C:\wall");
    wait_until(cx, &view, "load", loaded(r"C:\wall"));
    cx.simulate_keystrokes("ctrl-shift-9");
    // Listed again before its headers are in, which must not settle the first screen.
    cx.simulate_keystrokes("f5");
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == SHAPES.len()
    });
    redraw(cx);
    let opened = cells(&view, cx);
    for (ascending, first) in [(false, "2026-12-12"), (true, "2026-12-01")] {
        sort_by_name(&view, cx, ascending, first);
    }
    assert_eq!(cells(&view, cx), opened);
}

/// Sorts `C:\wall` by name, and waits until picture `first` is the first one.
fn sort_by_name(view: &Entity<Explorer>, cx: &mut VisualTestContext, ascending: bool, first: &str) {
    view.update(cx, |v, cx| {
        let sort = arke_core::SortSpec::by(arke_core::SortColumn::Name, ascending, false);
        v.set_sort(sort, cx);
    });
    wait_until(cx, view, "sorted", |v| {
        v.view().is_some_and(|l| {
            l.iter()
                .find(|e| &*e.name != "albums")
                .is_some_and(|e| e.name.starts_with(first))
        })
    });
    redraw(cx);
}

/// Many pictures at once at the end (an import), with a document sorted after them: they go
/// on from the last one and nothing on the wall moves.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn many_pictures_at_the_end_leave_the_wall_alone(cx: &mut TestAppContext) {
    let fs = wall_fs();
    fs.add_entry(std::path::Path::new(r"C:\wall"), file("zz notes.txt", 1));
    let (view, cx) = setup(
        cx,
        Arc::clone(&fs),
        Arc::new(FakeShell::default()),
        r"C:\wall",
    );
    wait_until(cx, &view, "load", loaded(r"C:\wall"));
    cx.simulate_keystrokes("ctrl-shift-9");
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == SHAPES.len()
    });
    redraw(cx);
    let start = cells_by_name(&view, cx);
    let more = 30;
    for i in 0..more {
        add_picture(&fs, i, 20, &format!("2026-12-20 {i:02}.png"));
    }
    let len = SHAPES.len() + 2 + more;
    refresh_to(&view, cx, len, SHAPES.len() + more);
    let after = cells_by_name(&view, cx);
    for (name, was) in &start {
        assert_eq!(was, &after[name], "{name} stays");
    }
}

/// Pictures whose names don't follow their days: in the timeline's place the bar offers to sort
/// by date, and doing so brings the timeline.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn pictures_out_of_time_order_offer_to_sort_by_date(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let mut entries = Vec::new();
    for i in 0..12 {
        let name = format!("{}.png", char::from(b'a' + u8::try_from(i).unwrap()));
        // Days 1, 2, 3, 1, 2, 3...: the names go back and forth in time.
        let (entry, bytes) = picture(i, i % 3 + 1, &name);
        fs.set_content(format!(r"C:\mixed\{name}"), bytes);
        entries.push(entry);
    }
    fs.insert_dir(r"C:\mixed", entries);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\mixed");
    wait_until(cx, &view, "load", loaded(r"C:\mixed"));
    cx.simulate_keystrokes("ctrl-shift-9");
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == 12
    });
    redraw(cx);
    assert!(cx.debug_bounds("photo-period").is_none(), "no timeline");
    let offer = cx
        .debug_bounds("photo-sort-by-date")
        .expect("the offer to sort by date");
    cx.simulate_click(offer.center(), Modifiers::none());
    wait_until(cx, &view, "sorted by date", |v| {
        v.sort.column == arke_core::SortColumn::Modified
    });
    redraw(cx);
    redraw(cx);
    assert!(cx.debug_bounds("photo-period").is_some(), "the timeline");
}

/// A picture whose tile doesn't have its shape (a strip taller than a tile may be) is drawn
/// inside its tile, letterboxed, not at its own shape spilling over the tiles under it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_picture_stays_inside_its_tile(cx: &mut TestAppContext) {
    // 3:10, past the 1:3 a tile may take; its thumbnail still wide enough not to pass for an icon.
    picture_fills_its_tile(cx, 600, 2000);
}

/// #962: the whole picture is in its tile, not the top left corner of its thumbnail at the
/// thumbnail's own size.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_wide_picture_is_shown_whole(cx: &mut TestAppContext) {
    picture_fills_its_tile(cx, 2560, 1600);
}

/// A picture of `w` by `h` pixels, alone in a folder, is laid out over exactly its tile.
fn picture_fills_its_tile(cx: &mut TestAppContext, w: u32, h: u32) {
    let fs = FakeFs::new();
    let bytes = png_bytes(w, h);
    fs.set_content(r"C:\strip\strip.png", bytes.clone());
    fs.insert_dir(r"C:\strip", vec![file("strip.png", bytes.len() as u64)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\strip");
    wait_until(cx, &view, "load", loaded(r"C:\strip"));
    cx.simulate_keystrokes("ctrl-shift-9");
    wait_until(cx, &view, "header", |v| {
        v.photo_headers_known_for_test() == 1
    });
    // The thumbnail is decoded in the background.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let picture = loop {
        redraw(cx);
        if let Some(bounds) = cx.debug_bounds("photo-0-picture") {
            break bounds;
        }
        if std::time::Instant::now() >= deadline {
            let tile = cx.debug_bounds("photo-0");
            let cells = view.update(cx, |v, _| v.photo_cells_for_test());
            panic!("the picture is drawn: tile {tile:?}, cells {cells:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let tile = cx.debug_bounds("photo-0").expect("the tile");
    let off = [
        picture.left() - tile.left(),
        picture.top() - tile.top(),
        picture.right() - tile.right(),
        picture.bottom() - tile.bottom(),
    ];
    assert!(
        off.iter().all(|d| d.abs() <= px(0.5)),
        "the picture {picture:?} is as large as its tile {tile:?}"
    );
}

/// In Quick Look over the wall, Up and Down go to the previous and next item in the list, as the
/// hint says, not to the picture under in the same column.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn quick_look_on_the_wall_goes_through_the_list(cx: &mut TestAppContext) {
    let (view, cx) = open_wall(cx);
    let cursor = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.cursor);
    cx.simulate_keystrokes("home right right");
    assert_eq!(cursor(cx), Some(2));
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open), "Quick Look");
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(cx), Some(3), "the next one");
    cx.simulate_keystrokes("up up");
    assert_eq!(cursor(cx), Some(1), "back through the list");
}

/// Animations on for one test, off again after it (even if it fails).
struct Motion;

impl Motion {
    fn on() -> Self {
        crate::motion::force_for_test(true);
        Self
    }
}

impl Drop for Motion {
    fn drop(&mut self) {
        crate::motion::force_for_test(false);
    }
}

/// A picture gone (deleted here or elsewhere): the ones after it slide up to their new places
/// rather than jump; one coming back fades in. Sorted anew, the wall is simply drawn.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_pictures_slide_when_one_goes(cx: &mut TestAppContext) {
    let _motion = Motion::on();
    let fs = wall_fs();
    let (view, cx) = setup(
        cx,
        Arc::clone(&fs),
        Arc::new(FakeShell::default()),
        r"C:\wall",
    );
    wait_until(cx, &view, "load", loaded(r"C:\wall"));
    cx.simulate_keystrokes("ctrl-shift-9");
    wait_until(cx, &view, "headers", |v| {
        v.photo_headers_known_for_test() == SHAPES.len()
    });
    redraw(cx);
    assert_eq!(view.update(cx, |v, _| v.photo_moves_for_test()), (0, 0));

    fs.remove(std::path::Path::new(r"C:\wall"), "2026-12-02.png");
    cx.simulate_keystrokes("f5");
    wait_until(cx, &view, "one gone", |v| {
        v.view().is_some_and(|l| l.len() == SHAPES.len())
    });
    redraw(cx);
    let (slides, appear) = view.update(cx, |v, _| v.photo_moves_for_test());
    assert!(slides > 0, "the ones after it slide");
    assert_eq!(appear, 0, "nothing came");
}

/// Ctrl+wheel makes the pictures bigger and the wall stays the wall.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_wheel_sizes_the_pictures(cx: &mut TestAppContext) {
    let (view, cx) = open_wall(cx);
    let before = view.update(cx, |v, _| v.icons.size);
    let width = cells(&view, cx)[1].w;
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    cx.simulate_event(ScrollEvent {
        position: list.origin + point(px(80.), px(120.)),
        // Six notches: from large icons' 176 px columns to 448 px ones.
        delta: ScrollDelta::Lines(point(0., 6.)),
        modifiers: Modifiers::control(),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::Photos);
    assert!(view.update(cx, |v, _| v.icons.size) > before);
    assert!(cells(&view, cx)[1].w > width, "wider columns");
}

/// The pictures run through December: the timeline bar shows, its period opens the jump list,
/// and Esc closes it without touching the selection.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_timeline_opens_its_jump_list(cx: &mut TestAppContext) {
    let (view, cx) = open_wall(cx);
    assert!(
        cx.debug_bounds("photo-timeline").is_some(),
        "a timeline over the wall"
    );
    cx.simulate_keystrokes("home");
    let period = cx.debug_bounds("photo-period").expect("the period");
    cx.simulate_click(period.center(), Modifiers::none());
    redraw(cx);
    assert!(cx.debug_bounds("photo-jump").is_some(), "the jump list");
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 1, "kept");
    let december = cx
        .debug_bounds("photo-month-2026-12")
        .expect("December has pictures");
    cx.simulate_click(december.center(), Modifiers::none());
    redraw(cx);
    assert!(
        cx.debug_bounds("photo-jump").is_none(),
        "closed by the jump"
    );
    cx.simulate_click(period.center(), Modifiers::none());
    redraw(cx);
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("photo-jump").is_none(), "closed by Esc");
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 1, "still kept");
}
