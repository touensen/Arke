// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the column view's columns (`explorer/columns.rs`): sizing them (dragging a
//! divider, the minimum width, fitting a column to its longest name, saving the widths), drops on
//! the parent column, the drives at a drive root, and the parent column's live listing.

use gpui::{Modifiers, MouseButton, Pixels, Point, ScrollDelta, ScrollEvent, point, px};

use super::*;
use crate::prefs::ViewColumn;
use crate::settings::{ColumnViewWidths, SettingsStore};

const LONG: &str = "a folder with a rather long name that never fits";

/// `C:\m\one` in the column view, in a window wide enough for the preview. In a workspace, so the
/// pane sits beside the sidebar as in the app (the widths add up to the window's).
fn open_columns(
    cx: &mut TestAppContext,
    current: Vec<Entry>,
) -> (Entity<Explorer>, &mut VisualTestContext) {
    open_columns_with(cx, current, true)
}

/// [`open_columns`] with the preview switched `preview` on or off (the one setting behind the
/// Preview button, which also controls the column view's last column).
fn open_columns_with(
    cx: &mut TestAppContext,
    current: Vec<Entry>,
    preview: bool,
) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("one"), dir(LONG), file("b.txt", 1)]);
    let inner = current.iter().any(|e| &*e.name == "inner");
    fs.insert_dir(r"C:\m\one", current);
    if inner {
        fs.insert_dir(r"C:\m\one\inner", vec![]);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\m\one");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    set_preview(cx, preview);
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names().len() == 3
    });
    (view, cx)
}

fn set_preview(cx: &mut VisualTestContext, on: bool) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.preview_pane = on, cx));
    });
    cx.run_until_parked();
}

fn preview_setting(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.preview_pane)
}

fn saved(cx: &mut VisualTestContext) -> ColumnViewWidths {
    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .column_view_widths
            .clone()
    })
}

/// The middle of the parent column's divider (on its right border).
fn parent_divider(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Point<Pixels> {
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    point(parent_column(cx).right(), list.top() + px(200.))
}

/// Where the parent's column is drawn: after the levels beside it.
fn parent_column(cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
    redraw(cx);
    cx.debug_bounds("parent-column").expect("the parent column")
}

/// The preview's edge, which is the current column's divider: where the list ends, 3 px in.
fn preview_edge(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Point<Pixels> {
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    point(list.right() + px(3.), list.top() + px(200.))
}

/// Press at `at`, move `dx` sideways (past the drag threshold first), and stop there without
/// releasing.
fn drag_by(cx: &mut VisualTestContext, at: Point<Pixels>, dx: Pixels) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    let sign = if dx < px(0.) { -1. } else { 1. };
    cx.simulate_mouse_move(
        point(at.x + px(20.) * sign, at.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(point(at.x + dx, at.y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn release(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn double_click(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
}

/// What the test text system draws a name as: every character 0.6 em wide at 14 px.
fn text_w(name: &str) -> Pixels {
    px(f32::from(u16::try_from(name.chars().count()).unwrap()) * 14. * 0.6)
}

/// Dragging the parent column's divider sizes the column, saved on release for every folder;
/// it never gets narrower than the minimum, and rows right next to it still take clicks.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dragging_the_parent_divider_sizes_and_saves_it(cx: &mut TestAppContext) {
    let (view, cx) = open_columns(cx, vec![file("x.txt", 1), file("y.txt", 1)]);
    let before = parent_column(cx);
    let grab = parent_divider(&view, cx);
    drag_by(cx, grab, px(100.));
    assert!(
        (parent_column(cx).left() - before.left()).abs() < px(0.5),
        "its left edge stays, the levels beside it make way"
    );
    assert_eq!(
        crate::prefs::view_column_width(ViewColumn::Parent),
        Some(px(340.)),
        "the divider follows the cursor"
    );
    assert_eq!(
        saved(cx).parent,
        None,
        "saved on release, not on every move"
    );
    release(cx, point(grab.x + px(100.), grab.y));
    assert_eq!(saved(cx).parent, Some(340));
    assert_eq!(saved(cx).current, None, "the current column still fills");

    // A row starts just right of the divider and still takes the click.
    let (list, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let first_row = point(
        parent_column(cx).right() + crate::theme::list_inset() + px(8.),
        list.top() + crate::theme::s_4() + row / 2.,
    );
    cx.simulate_click(first_row, Modifiers::none());
    wait_until(cx, &view, "row selected", |v| {
        selected_names(v) == ["x.txt"]
    });

    // Dragged far to the left: the minimum.
    let grab = parent_divider(&view, cx);
    drag_by(cx, grab, px(-500.));
    release(cx, point(grab.x - px(500.), grab.y));
    assert_eq!(saved(cx).parent, Some(160));
    assert_eq!(
        crate::prefs::view_column_width(ViewColumn::Parent),
        Some(px(160.))
    );
}

/// In the column view the preview's edge is the current column's divider: dragging it sizes
/// that column (the preview takes the rest) without touching the preview pane's own width.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dragging_the_preview_edge_sizes_the_current_column(cx: &mut TestAppContext) {
    let (view, cx) = open_columns(cx, vec![file("x.txt", 1)]);
    let width_before = view.update(cx, |v, _| v.list_bounds_for_test()).size.width - px(240.);
    let grab = preview_edge(&view, cx);
    drag_by(cx, grab, px(-150.));
    release(cx, point(grab.x - px(150.), grab.y));
    let want = width_before - px(150.);
    assert_eq!(
        crate::prefs::view_column_width(ViewColumn::Current),
        Some(want)
    );
    assert_eq!(saved(cx).current, Some(f32::from(want) as u16));
    let preview_width =
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.preview_width);
    assert_eq!(
        preview_width, None,
        "the preview pane's own width stays automatic"
    );
    // The column comes out exactly that wide; the preview fills the rest.
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    assert_eq!(list.size.width - px(240.), want);
    let (shown, preview) = view.update(cx, |v, _| v.fit_for_test());
    assert!(shown);
    let paper = view.update(cx, |v, _| v.widths_for_test()).0;
    assert_eq!(px(preview), paper - px(4.) - px(240.) - want);

    // Too narrow: the minimum.
    let grab = preview_edge(&view, cx);
    drag_by(cx, grab, px(-900.));
    release(cx, point(grab.x - px(900.), grab.y));
    assert_eq!(saved(cx).current, Some(160));
}

/// Which of the current column's first `rows` rows say their whole name in the tip when the
/// pointer rests on them.
fn name_tips(view: &Entity<Explorer>, cx: &mut VisualTestContext, rows: usize) -> Vec<bool> {
    let rest = |cx: &mut VisualTestContext, at: Point<Pixels>| {
        cx.simulate_mouse_move(at, None, Modifiers::none());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    (0..rows)
        .map(|ix| {
            let row: &'static str = format!("row-{ix}").leak();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let bounds = cx
                .debug_bounds(row)
                .unwrap_or_else(|| panic!("{row} should be drawn"));
            // Off the rows first, into the column's blank part, so the tip shown is this row's.
            rest(cx, point(bounds.center().x, bounds.bottom() + px(200.)));
            assert!(cx.debug_bounds("hover-tip").is_none());
            rest(cx, bounds.center());
            assert!(cx.debug_bounds("hover-tip").is_some(), "{row}");
            // The name, the type, the size.
            view.update(cx, |v, _| v.hover_info_lines().unwrap().len() == 3)
        })
        .collect()
}

/// Double-clicking a divider fits its column to the longest name in it, between 160 and 600 px,
/// and saves it. Names cut off before that have the whole name in the tip.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn double_clicking_a_divider_fits_the_column(cx: &mut TestAppContext) {
    let longest = "x".repeat(120);
    let (view, cx) = open_columns(
        cx,
        vec![file("a.txt", 1), file(&format!("{longest}.txt"), 1)],
    );
    assert_eq!(
        name_tips(&view, cx, 2),
        [false, true],
        "only the cut-off name"
    );

    // Parent: the border, the margins beside the row (the list's inset on both sides), the row's
    // padding, the icon and its gap, the name, the folder arrow with its gap, and a little air.
    let at = parent_divider(&view, cx);
    double_click(cx, at);
    let before = crate::theme::list_inset() * 2. + px(1. + 16. + 16. + 8.);
    let want = (before + text_w(LONG) + px(8. + 12. + 4.)).ceil();
    assert_eq!(
        crate::prefs::view_column_width(ViewColumn::Parent),
        Some(want)
    );
    assert_eq!(saved(cx).parent, Some(f32::from(want) as u16));

    // Current: the name is wider than the fit allows, so the column stops at 600 px.
    let at = preview_edge(&view, cx);
    double_click(cx, at);
    assert_eq!(
        crate::prefs::view_column_width(ViewColumn::Current),
        Some(px(600.))
    );
    assert_eq!(saved(cx).current, Some(600));
    assert_eq!(
        view.update(cx, |v, _| v.list_bounds_for_test()).size.width - want,
        px(600.)
    );
}

/// A name cut off by a narrow column has a tooltip until the column is fitted to it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_fitted_column_shows_its_names_whole(cx: &mut TestAppContext) {
    let name = "a name of thirty characters ok";
    let (view, cx) = open_columns(cx, vec![file("a.txt", 1), file(name, 1)]);
    // Narrow the current column so the longer name is cut off.
    let grab = preview_edge(&view, cx);
    let width = view.update(cx, |v, _| v.list_bounds_for_test()).size.width - px(240.);
    let dx = px(160.) - width;
    drag_by(cx, grab, dx);
    release(cx, point(grab.x + dx, grab.y));
    assert_eq!(saved(cx).current, Some(160));
    assert_eq!(
        name_tips(&view, cx, 2),
        [true, false],
        "the long name sorts first"
    );
    let at = preview_edge(&view, cx);
    double_click(cx, at);
    // The row's chrome: the list's left inset (#448) plus 112 px of right padding, gutter, row
    // padding, icon and folder arrow.
    let want = (crate::theme::list_inset() + px(112.) + text_w(name) + px(4.)).ceil();
    assert!(want > px(160.), "{want:?}");
    assert_eq!(
        crate::prefs::view_column_width(ViewColumn::Current),
        Some(want)
    );
    assert_eq!(name_tips(&view, cx, 2), [false, false]);
}

/// Short names fit the column at its minimum.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn fitting_short_names_keeps_the_minimum(cx: &mut TestAppContext) {
    let (view, cx) = open_columns(cx, vec![file("a", 1), file("b", 1)]);
    let at = preview_edge(&view, cx);
    double_click(cx, at);
    assert_eq!(saved(cx).current, Some(160));
    assert_eq!(
        view.update(cx, |v, _| v.list_bounds_for_test()).size.width - px(240.),
        px(160.)
    );
}

/// The parent column's width is shared by every pane: one made wide in a big window doesn't
/// squeeze the current folder's column to nothing once the window is smaller.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_wide_parent_column_gives_way_in_a_smaller_window(cx: &mut TestAppContext) {
    let (view, cx) = open_columns(cx, vec![file("x.txt", 1)]);
    cx.update(|_, cx| crate::prefs::set_view_column_width(ViewColumn::Parent, Some(px(900.)), cx));
    cx.simulate_resize(gpui::size(px(1000.), px(800.)));
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    let name = cx
        .debug_bounds("name:x.txt")
        .expect("the current column's row is drawn");
    assert!(
        name.left() < list.right() - px(40.),
        "room left for the current column: {name:?} in {list:?}"
    );
    cx.update(|_, cx| crate::prefs::set_view_column_width(ViewColumn::Parent, None, cx));
}

/// Parent column drop setup: `C:\m` holds `aaa`, `one` (the current folder, with `x.txt` and
/// `y.txt`) and `b.txt`; the column view is open.
fn drop_columns(
    cx: &mut TestAppContext,
) -> (
    Arc<FakeShell>,
    Entity<Explorer>,
    Entity<Workspace>,
    &mut VisualTestContext,
) {
    let (_fs, shell, view, ws, cx) = drop_columns_fs(cx);
    (shell, view, ws, cx)
}

/// [`drop_columns`], with its file system.
fn drop_columns_fs(
    cx: &mut TestAppContext,
) -> (
    Arc<FakeFs>,
    Arc<FakeShell>,
    Entity<Explorer>,
    Entity<Workspace>,
    &mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("aaa"), dir("one"), file("b.txt", 1)]);
    fs.insert_dir(r"C:\m\aaa", vec![]);
    fs.insert_dir(r"C:\m\one", vec![file("x.txt", 1), file("y.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m\one");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names().len() == 3
    });
    cx.run_until_parked();
    (fs, shell, view, ws, cx)
}

/// Centre of the current column's first row (`x.txt`).
fn x_txt_row(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Point<Pixels> {
    let (list, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    point(
        parent_column(cx).right() + px(60.),
        list.top() + px(4.) + row * 0.5,
    )
}

fn centre(cx: &mut VisualTestContext, selector: &'static str) -> Point<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} drawn"))
        .center()
}

/// Drags from `from` to `to` and releases there holding `modifiers`.
fn drag_and_drop(
    cx: &mut VisualTestContext,
    from: Point<Pixels>,
    to: Point<Pixels>,
    modifiers: Modifiers,
) {
    cx.simulate_mouse_down(from, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(from + point(px(30.), px(4.)), MouseButton::Left, modifiers);
    cx.simulate_mouse_move(to, MouseButton::Left, modifiers);
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the drag started");
    cx.simulate_mouse_up(to, MouseButton::Left, modifiers);
    cx.run_until_parked();
}

/// A file dragged from the current column and held near the bottom of a long parent column
/// scrolls that column, so its folders out of view can be dropped on, as the current column
/// scrolls at its edges.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drag_at_the_parent_columns_edge_scrolls_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let mut parents = vec![dir("one")];
    parents.extend((0..80).map(|i| dir(&format!("zz{i:02}"))));
    fs.insert_dir(r"C:\m", parents);
    fs.insert_dir(r"C:\m\one", vec![file("x.txt", 1), file("y.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m\one");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names().len() == 81
    });
    cx.run_until_parked();
    let before = view.update(cx, |v, _| v.parent_column_scrolled());
    assert_eq!(before, Some(px(0.)), "the current folder is first");

    let from = x_txt_row(&view, cx);
    let column = cx.debug_bounds("parent-column").expect("column drawn");
    let near_bottom = point(column.center().x, column.bottom() - px(3.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from + point(px(30.), px(4.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(near_bottom, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        near_bottom + point(px(1.), px(0.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the drag started");
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
    }
    let after = view.update(cx, |v, _| v.parent_column_scrolled());
    assert!(
        after.is_some_and(|down| down > px(0.)),
        "scrolled down: {after:?}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "nothing was dropped");
}

/// #430: a folder in the parent column takes drops like a folder row in the list: same volume
/// moves, Ctrl copies, and the current folder (where the items already are) takes none.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dropping_on_a_parent_column_folder_moves_or_copies_into_it(cx: &mut TestAppContext) {
    let (shell, view, _ws, cx) = drop_columns(cx);
    let from = x_txt_row(&view, cx);
    let aaa = centre(cx, "parent-row-0");
    drag_and_drop(cx, from, aaa, Modifiers::none());
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\m\one\x.txt")],
            dest: PathBuf::from(r"C:\m\aaa"),
        }]
    );
    let from = x_txt_row(&view, cx);
    let aaa = centre(cx, "parent-row-0");
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::none()
    };
    drag_and_drop(cx, from, aaa, ctrl);
    wait_shell_in(cx, "the copy", || shell.ops().len() == 2);
    assert!(
        matches!(&shell.ops()[1], FileOp::Copy { dest, .. } if dest == Path::new(r"C:\m\aaa")),
        "{:?}",
        shell.ops()
    );
    // The current folder's own row: the items are there already, so nothing happens.
    let from = x_txt_row(&view, cx);
    let one = centre(cx, "parent-row-1");
    drag_and_drop(cx, from, one, Modifiers::none());
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(shell.ops().len(), 2, "{:?}", shell.ops());
}

/// #525: an item of the parent column drags like a list row's: let go on the current column's
/// empty space, a folder there moves into the folder shown, and the drag card names it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_parent_column_row_drags_like_a_list_row(cx: &mut TestAppContext) {
    let (shell, view, _ws, cx) = drop_columns(cx);
    let aaa = centre(cx, "parent-row-0");
    let row = view.update(cx, |v, _| v.row_height());
    let blank = x_txt_row(&view, cx) + point(px(0.), row * 6.);
    cx.simulate_mouse_down(aaa, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        aaa + point(px(30.), px(4.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(blank, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the drag started");
    // Above the parent are the drives and C:\.
    let carried = cx.update(|_, cx| {
        crate::explorer::DraggedFiles::from_level(view.downgrade(), 2, 0).paths(cx)
    });
    assert_eq!(carried, [PathBuf::from(r"C:\m\aaa")]);
    cx.simulate_mouse_up(blank, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\m\aaa")],
            dest: PathBuf::from(r"C:\m\one"),
        }]
    );
}

/// #430: the empty space of the parent column takes drops for the folder it shows, and so does a
/// file row in it (like the list's background under a file).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dropping_on_parent_column_empty_space_goes_to_its_folder(cx: &mut TestAppContext) {
    let (shell, view, _ws, cx) = drop_columns(cx);
    let column = cx.debug_bounds("parent-column").expect("column drawn");
    let empty = point(column.left() + px(60.), column.bottom() - px(40.));
    let from = x_txt_row(&view, cx);
    drag_and_drop(cx, from, empty, Modifiers::none());
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\m\one\x.txt")],
            dest: PathBuf::from(r"C:\m"),
        }]
    );
    let from = x_txt_row(&view, cx);
    let file_row = centre(cx, "parent-row-2");
    drag_and_drop(cx, from, file_row, Modifiers::none());
    wait_shell_in(cx, "the second move", || shell.ops().len() == 2);
    assert!(
        matches!(&shell.ops()[1], FileOp::Move { dest, .. } if dest == Path::new(r"C:\m")),
        "{:?}",
        shell.ops()
    );
}

/// Starts dragging `x.txt` (no drop yet).
fn start_drag(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Point<Pixels> {
    let from = x_txt_row(view, cx);
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    let moved = from + point(px(30.), px(4.));
    cx.simulate_mouse_move(moved, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        moved + point(px(30.), px(0.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the drag started");
    moved + point(px(30.), px(0.))
}

/// The pointer rests on the path bar's "…" (as far as the spring is concerned): `action`'s
/// countdown starts, and runs out when `wait`.
fn hover_more(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    action: crate::spring::Action,
    wait: bool,
) {
    cx.update(|window, cx| {
        crate::spring::hover_at(
            "crumb-more".into(),
            action,
            crate::spring::Target::Explorer(view.downgrade()),
            true,
            point(px(10.), px(10.)),
            window,
            cx,
        );
    });
    if wait {
        cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    }
    cx.run_until_parked();
}

fn levels() -> crate::spring::Action {
    crate::spring::Action::Levels(vec![("aaa".to_owned(), PathBuf::from(r"C:\m\aaa"))])
}

fn menu_open(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.path_popup_for_test().is_some())
}

/// #430: a drag held on the "…" lists the hidden levels in the pane after the spring delay (not
/// before), and a drop on a level moves into that folder like a drop on a breadcrumb.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn hovering_the_more_button_in_a_drag_lists_levels_to_drop_on(cx: &mut TestAppContext) {
    let (shell, view, _ws, cx) = drop_columns(cx);
    start_drag(&view, cx);
    hover_more(&view, cx, levels(), false);
    assert!(!menu_open(&view, cx), "not before the delay");
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    cx.run_until_parked();
    assert!(menu_open(&view, cx), "opens after the delay");
    let row = centre(cx, "path-drop-row-0");
    cx.simulate_mouse_move(row, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(row, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\m\one\x.txt")],
            dest: PathBuf::from(r"C:\m\aaa"),
        }]
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(!menu_open(&view, cx), "closed once the drag ended");
}

/// #430: the list closes when the drag is cancelled, with nothing moved.
#[gpui::test]
fn the_levels_list_closes_when_the_drag_is_cancelled(cx: &mut TestAppContext) {
    let (shell, view, _ws, cx) = drop_columns(cx);
    start_drag(&view, cx);
    hover_more(&view, cx, levels(), true);
    assert!(menu_open(&view, cx));
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| {
        assert!(!cx.has_active_drag(), "Esc ended the drag");
        window.refresh();
    });
    cx.run_until_parked();
    assert!(!menu_open(&view, cx), "closed with the drag");
    assert!(shell.ops().is_empty(), "{:?}", shell.ops());
}

/// #430: a pinned tab keeps its folder, so a drag over a segment starts no countdown there, but
/// the "…" list opens no folder and still comes up.
#[gpui::test]
fn a_pinned_tab_blocks_navigation_but_not_the_levels_list(cx: &mut TestAppContext) {
    let (_shell, view, ws, cx) = drop_columns(cx);
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    cx.run_until_parked();
    start_drag(&view, cx);
    hover_more(
        &view,
        cx,
        crate::spring::Action::Open(PathBuf::from(r"C:\m\aaa")),
        false,
    );
    assert_eq!(cx.update(|_, cx| crate::spring::pending_key(cx)), None);
    hover_more(&view, cx, levels(), true);
    assert!(menu_open(&view, cx), "the list opens on a pinned tab");
    assert_eq!(
        view.update(cx, |v, _| v.display_path().map(Path::to_path_buf)),
        Some(PathBuf::from(r"C:\m\one")),
        "and the folder stays"
    );
}

/// Draws the window again, so debug bounds follow the latest state.
fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drive(label: &str, root: &str, remote: bool) -> Place {
    Place {
        label: label.into(),
        path: PathBuf::from(root),
        kind: PlaceKind::Drive {
            remote,
            space: None,
        },
    }
}

/// Copies and moves land on the fake file system too, and its watchers hear of them.
fn ops_on_fake_fs(fs: &Arc<FakeFs>, shell: &FakeShell) {
    let fs = Arc::clone(fs);
    *shell.on_op.lock() = Some(Box::new(move |op| {
        let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = op else {
            return;
        };
        for source in sources {
            let name = source.file_name().unwrap().to_str().unwrap();
            if matches!(op, FileOp::Move { .. }) {
                let from = source.parent().unwrap();
                fs.remove(from, name);
                fs.emit_changed(from, &[name]);
            }
            fs.add_file(dest, name, 1);
            fs.emit_changed(dest, &[name]);
        }
    }));
}

/// #523: a drive root has no parent, so the parent column lists the computer's drives (mapped
/// ones too), the current one marked. Clicking another drive goes there and stays in the column
/// view.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_root_lists_the_drives(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![file("c.txt", 1)]);
    fs.insert_dir(r"C:\Users", vec![file("u.txt", 1)]);
    fs.insert_dir(r"D:\", vec![file("d.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().extend([
        drive("Local Disk (C:)", r"C:\", false),
        drive("Data (D:)", r"D:\", false),
        drive("Share (Z:)", r"Z:\", true),
    ]);
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\")(v) && v.places.len() == 4
    });
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    cx.dispatch_action(crate::explorer::ViewColumns);
    redraw(cx);
    let roots = vec![
        PathBuf::from(r"C:\"),
        PathBuf::from(r"D:\"),
        PathBuf::from(r"Z:\"),
    ];
    assert_eq!(
        view.update(cx, |v, _| v.parent_column_drives()),
        Some((roots.clone(), Some(0)))
    );
    assert_eq!(
        view.update(cx, |v, _| v.parent_column_lists()),
        None,
        "no folder listed or watched"
    );
    let d = centre(cx, "parent-drive-1");
    cx.simulate_click(d, Modifiers::none());
    wait_until(cx, &view, "on D:", loaded(r"D:\"));
    redraw(cx);
    view.update(cx, |v, _| {
        assert_eq!(
            v.view_mode,
            crate::explorer::ViewMode::Columns,
            "still the column view"
        );
        assert_eq!(v.parent_column_drives(), Some((roots, Some(1))));
    });
    // In a folder of the drive, the column lists the drive again.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\"), NavKind::New, cx);
    });
    wait_until(cx, &view, "on C:", loaded(r"C:\"));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\Users"), NavKind::New, cx);
    });
    wait_until(cx, &view, "in Users", loaded(r"C:\Users"));
    wait_until(cx, &view, "the drive listed", |v| {
        v.parent_column_drives().is_none() && v.parent_column_names() == ["Users", "c.txt"]
    });
}

/// A parent folder that can't be listed says why in the column instead of staying empty, and is
/// listed again on the next navigation.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_failed_parent_listing_shows_why_and_is_retried(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    // `C:\m\one` alone: its parent can't be listed.
    fs.add_entry(Path::new(r"C:\m\one"), file("x.txt", 1));
    let (ws, cx) = setup_workspace(cx, Arc::clone(&fs), r"C:\m\one");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "the failure", |v| {
        v.parent_column_error().is_some()
    });
    redraw(cx);
    assert!(
        cx.debug_bounds("parent-column-error").is_some(),
        "the column says why"
    );
    assert!(view.update(cx, |v, _| v.parent_column_names().is_empty()));

    // It can be listed now: going to another folder in it tries again.
    fs.insert_dir(r"C:\m", vec![dir("one"), dir("two")]);
    fs.add_entry(Path::new(r"C:\m\two"), file("y.txt", 1));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\m\two"), NavKind::New, cx);
    });
    wait_until(cx, &view, "two", loaded(r"C:\m\two"));
    wait_until(cx, &view, "listed after the retry", |v| {
        v.parent_column_names() == ["one", "two"]
    });
    assert_eq!(view.update(cx, |v, _| v.parent_column_error()), None);
    redraw(cx);
    assert!(cx.debug_bounds("parent-column-error").is_none());
    assert!(
        cx.debug_bounds("parent-row-1").is_some(),
        "the rows are back"
    );
}

/// #524 (#430): an item moved into the parent column's folder shows up there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drop_into_the_parent_column_shows_up_in_it(cx: &mut TestAppContext) {
    let (fs, shell, view, _ws, cx) = drop_columns_fs(cx);
    ops_on_fake_fs(&fs, &shell);
    wait_watcher(&fs, Path::new(r"C:\m"));
    let column = cx.debug_bounds("parent-column").expect("column drawn");
    let empty = point(column.left() + px(60.), column.bottom() - px(40.));
    let from = x_txt_row(&view, cx);
    drag_and_drop(cx, from, empty, Modifiers::none());
    wait_until(cx, &view, "the moved file in the parent column", |v| {
        v.parent_column_names() == ["aaa", "one", "b.txt", "x.txt"]
    });
}

/// #524: the parent column follows changes other programs make in its folder; leaving the column
/// view stops watching it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_parent_column_follows_its_watcher(cx: &mut TestAppContext) {
    let (fs, _shell, view, _ws, cx) = drop_columns_fs(cx);
    let parent = Path::new(r"C:\m");
    wait_watcher(&fs, parent);
    fs.add_file(parent, "new.txt", 1);
    fs.emit_changed(parent, &["new.txt"]);
    wait_until(cx, &view, "watcher delta", |v| {
        v.parent_column_names() == ["aaa", "one", "b.txt", "new.txt"]
    });
    fs.remove(parent, "b.txt");
    fs.emit_changed(parent, &["b.txt"]);
    wait_until(cx, &view, "watcher removal", |v| {
        v.parent_column_names() == ["aaa", "one", "new.txt"]
    });

    cx.dispatch_action(crate::explorer::ViewDetails);
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.parent_column_lists()), None);
    wait_shell_in(cx, "the parent's watch stopped", || {
        fs.watcher_count(parent) == 0
    });
}

/// #524: F5 lists the parent column's folder again, picking up what no watcher reported.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f5_relists_the_parent_column(cx: &mut TestAppContext) {
    let (fs, _shell, view, _ws, cx) = drop_columns_fs(cx);
    fs.add_file(Path::new(r"C:\m"), "quiet.txt", 1);
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.parent_column_names()),
        ["aaa", "one", "b.txt"]
    );
    cx.simulate_keystrokes("f5");
    wait_until(cx, &view, "relisted", |v| {
        v.parent_column_names() == ["aaa", "one", "b.txt", "quiet.txt"]
    });
}

/// #524: showing or hiding hidden items, and another sort, apply to the parent column too.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_parent_column_follows_hidden_items_and_the_sort(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let secret = Entry::new("secret", EntryKind::Dir, 0, None, FILE_ATTRIBUTE_HIDDEN);
    fs.insert_dir(r"C:\m", vec![dir("one"), secret, file("b.txt", 1)]);
    fs.insert_dir(r"C:\m\one", vec![file("x.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\m\one");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names() == ["one", "b.txt"]
    });
    cx.simulate_keystrokes("ctrl-h");
    wait_until(cx, &view, "hidden items shown", |v| {
        v.parent_column_names() == ["one", "secret", "b.txt"]
    });
    cx.simulate_keystrokes("ctrl-h");
    wait_until(cx, &view, "hidden items hidden again", |v| {
        v.parent_column_names() == ["one", "b.txt"]
    });
    // Name descending, folders before files (File Explorer): the files come first.
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Name, false, false), cx);
    });
    wait_until(cx, &view, "resorted", |v| {
        v.parent_column_names() == ["b.txt", "one"]
    });
}

/// `FILE_ATTRIBUTE_HIDDEN`.
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;

/// #649: the Preview button also controls the column view's last column. Off leaves the parent
/// and the current folder, and the list takes the room; on brings the preview back, and there
/// is only ever the one.
#[gpui::test]
fn the_preview_toggle_controls_the_column_views_last_column(cx: &mut TestAppContext) {
    let (view, cx) = open_columns(cx, vec![dir("inner"), file("x.txt", 1)]);
    assert!(view.update(cx, |v, _| v.fit_for_test().0), "preview column");
    assert!(cx.debug_bounds("preview-pane").is_some());
    assert!(cx.debug_bounds("parent-column").is_some());
    let narrow = view.update(cx, |v, _| v.list_bounds_for_test()).size.width;

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.preview_pane = false, cx));
    });
    cx.run_until_parked();
    assert!(!preview_setting(cx));
    assert!(!view.update(cx, |v, _| v.fit_for_test().0), "no preview");
    assert!(cx.debug_bounds("preview-pane").is_none());
    assert!(cx.debug_bounds("parent-column").is_some(), "parent stays");
    let wide = view.update(cx, |v, _| v.list_bounds_for_test()).size.width;
    assert!(
        wide > narrow,
        "the current column takes the room: {wide:?} vs {narrow:?}"
    );

    set_preview(cx, true);
    assert!(preview_setting(cx));
    assert!(view.update(cx, |v, _| v.fit_for_test().0));
    assert!(cx.debug_bounds("preview-pane").is_some());
}

/// #649: with the preview off, the column view opens with two columns, and Right still enters a
/// folder (Left goes back up).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_column_view_works_with_two_columns(cx: &mut TestAppContext) {
    let (view, cx) = open_columns_with(cx, vec![dir("inner"), file("x.txt", 1)], false);
    assert!(!view.update(cx, |v, _| v.fit_for_test().0));
    assert!(cx.debug_bounds("preview-pane").is_none());
    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    wait_until(cx, &view, "enter the folder", loaded(r"C:\m\one\inner"));
    cx.simulate_keystrokes("left");
    wait_until(cx, &view, "back up", loaded(r"C:\m\one"));
}

/// #649: the toggle's state is the setting, so it persists and the Preview button (which draws
/// from the same setting) shows it in the column view as anywhere else.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_preview_button_shows_the_setting_in_column_view(cx: &mut TestAppContext) {
    let (view, cx) = open_columns_with(cx, vec![file("x.txt", 1)], false);
    assert!(!preview_setting(cx));
    assert!(!view.update(cx, |v, _| v.display.preview_pane));
    set_preview(cx, true);
    assert!(view.update(cx, |v, _| v.display.preview_pane));
    assert!(cx.debug_bounds("preview-pane").is_some());
    set_preview(cx, false);
    assert!(!view.update(cx, |v, _| v.display.preview_pane));
    assert!(cx.debug_bounds("preview-pane").is_none());
}

/// #797: a rectangle dragged from empty space in the current column selects the rows it reaches
/// into, in that column only; a press in the parent column starts none.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_column_view_selects_with_a_marquee(cx: &mut TestAppContext) {
    let (view, cx) = open_columns(
        cx,
        vec![
            file("a.txt", 1),
            file("b.txt", 1),
            file("c.txt", 1),
            file("d.txt", 1),
        ],
    );
    let none = Modifiers::none();
    let (list, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let parent = parent_column(cx);
    let top = list.top() + crate::theme::s_4();
    let x = parent.right() + px(120.);
    // From empty space below the four rows up to the middle of the second one: rows 2 to 4.
    let start = point(x, top + row * 6.5);
    let end = point(x + px(30.), top + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(end, MouseButton::Left, none);
    let names = view.update(cx, |v, _| selected_names(v));
    assert_eq!(names.len(), 3, "{names:?}");
    // The box may reach over the parent column; it still selects only the current one's rows.
    let across = point(list.left() + px(20.), top + row * 0.5);
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(across, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(across, MouseButton::Left, none);
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 4);
    // A press in the parent column's empty space starts no marquee and clears nothing.
    let in_parent = point(parent.left() + px(20.), top + row * 6.5);
    cx.simulate_mouse_down(in_parent, MouseButton::Left, none);
    assert!(!view.update(cx, |v, _| v.marquee_started_for_test()));
    cx.simulate_mouse_up(in_parent, MouseButton::Left, none);
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 4);
}

// ───────────────────────── The columns above the parent (#247) ─────────────────────────

/// `C:\a\b\c\d` in the column view: every level above holds the next one and `other`, `d` four
/// files; two drives. The columns left of the parent's are `ancestor-1-…` (`C:\a\b`),
/// `ancestor-2-…` (`C:\a`), `ancestor-3-…` (`C:\`) and `ancestor-4-…` (the drives). The list has
/// room for the parent's column beside the current one, not for a level more.
fn open_deep(
    cx: &mut TestAppContext,
) -> (
    Arc<FakeFs>,
    Arc<FakeShell>,
    Entity<Explorer>,
    &mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("a"), dir("other")]);
    fs.insert_dir(r"C:\a", vec![dir("b"), dir("other")]);
    fs.insert_dir(r"C:\a\other", vec![file("o.txt", 1)]);
    fs.insert_dir(r"C:\a\b", vec![dir("c"), dir("other")]);
    fs.insert_dir(r"C:\a\b\c", vec![dir("d"), dir("other")]);
    fs.insert_dir(
        r"C:\a\b\c\d",
        ["w.txt", "x.txt", "y.txt", "z.txt"]
            .map(|n| file(n, 1))
            .into(),
    );
    fs.insert_dir(r"D:\", vec![file("d.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().extend([
        drive("Local Disk (C:)", r"C:\", false),
        drive("Data (D:)", r"D:\", false),
    ]);
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\a\b\c\d");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\a\b\c\d")(v) && v.places.len() >= 2
    });
    set_preview(cx, false);
    list_wide(cx, px(760.));
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names() == ["d", "other"]
    });
    redraw(cx);
    (fs, shell, view, cx)
}

/// Sizes the window so that the list and the preview, if on, are `width` wide together.
fn list_wide(cx: &mut VisualTestContext, width: Pixels) {
    let window = crate::theme::sidebar_width() + width + px(4.);
    cx.simulate_resize(gpui::size(window, px(800.)));
    redraw(cx);
}

/// One notch of the wheel sideways over the list: `by` above zero is toward the drives.
fn wheel_sideways(view: &Entity<Explorer>, cx: &mut VisualTestContext, by: f32) {
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    cx.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Lines(point(by, 0.)),
        ..ScrollEvent::default()
    });
    redraw(cx);
}

/// Scrolls the columns toward the drives until the one drawn as `column` is whole in view.
fn bring_in(view: &Entity<Explorer>, cx: &mut VisualTestContext, column: &'static str) {
    let left = view.update(cx, |v, _| v.list_bounds_for_test()).left();
    for _ in 0..200 {
        if cx
            .debug_bounds(column)
            .is_some_and(|b| b.left() >= left - px(0.5))
        {
            return;
        }
        wheel_sideways(view, cx, 1.);
    }
    panic!("{column} never came into view");
}

/// Waits until `selector` is drawn (a column's rows come once its folder is listed).
fn wait_drawn(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Bounds<Pixels> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        redraw(cx);
        if let Some(bounds) = cx.debug_bounds(selector) {
            return bounds;
        }
        assert!(Instant::now() < deadline, "{selector} isn't drawn");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The parent's column starts at the list's left edge: the columns show their end.
fn at_the_end(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    cx.debug_bounds("parent-column")
        .is_some_and(|b| (b.left() - list.left()).abs() < px(0.5))
}

/// #1836: the levels above stay in view as far as they fit whole, the current folder on the right
/// of them with a roomy column, and the preview stays where it is from one folder to the next.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_levels_above_stay_in_view_where_they_fit(cx: &mut TestAppContext) {
    let (_fs, _shell, view, cx) = open_deep(cx);
    set_preview(cx, true);
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    redraw(cx);
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    let preview = cx.debug_bounds("preview-pane").expect("the preview").left();
    let columns = |cx: &mut VisualTestContext| {
        ["ancestor-2-column", "ancestor-1-column", "parent-column"]
            .map(|name| wait_drawn(cx, name).left() - list.left())
    };
    assert_eq!(columns(cx), [px(0.), px(240.), px(480.)]);
    assert!(cx.debug_bounds("ancestor-3-column").is_none());
    let row = cx.debug_bounds("row-0").expect("the current column's rows");
    assert!(row.left() > list.left() + px(720.) && row.right() <= list.right());
    assert!(list.right() - (list.left() + px(720.)) >= px(240.), "roomy");

    // The two levels that didn't fit are scrolled to as before, and an arrow key comes back.
    bring_in(&view, cx, "ancestor-4-column");
    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.simulate_keystrokes("down");
    redraw(cx);
    assert_eq!(columns(cx), [px(0.), px(240.), px(480.)]);

    // Up a folder: the same places, a level less before them.
    cx.simulate_keystrokes("left");
    wait_until(cx, &view, "up", loaded(r"C:\a\b\c"));
    redraw(cx);
    assert_eq!(columns(cx), [px(0.), px(240.), px(480.)]);
    assert_eq!(
        cx.debug_bounds("preview-pane").map(|p| p.left()),
        Some(preview)
    );

    // A window with room for one level less drops the topmost, not the current folder.
    cx.simulate_resize(gpui::size(px(1560.), px(800.)));
    redraw(cx);
    assert!(cx.debug_bounds("ancestor-2-column").is_none());
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    assert_eq!(parent_column(cx).left() - list.left(), px(240.));
}

/// The levels above stay beside an empty folder as beside any other, and a click there leaves it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_levels_above_stay_beside_an_empty_folder(cx: &mut TestAppContext) {
    let (fs, _shell, view, cx) = open_deep(cx);
    fs.insert_dir(r"C:\a\b\c\other", Vec::new());
    let before = parent_column(cx);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\a\b\c\other"), NavKind::New, cx);
    });
    wait_until(cx, &view, "the empty folder", loaded(r"C:\a\b\c\other"));
    redraw(cx);
    assert_eq!(parent_column(cx), before);
    let d = centre(cx, "parent-row-0");
    cx.simulate_click(d, Modifiers::none());
    wait_until(cx, &view, "out of it", loaded(r"C:\a\b\c\d"));
}

/// In a list with no room for more than the parent, a deep folder opens on the parent and the
/// current folder and lists no more: the levels above are listed once they come on screen, each
/// then, one by one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_levels_above_the_parent_are_listed_as_they_come_in(cx: &mut TestAppContext) {
    let (fs, _shell, view, cx) = open_deep(cx);
    set_preview(cx, true);
    list_wide(cx, px(900.));
    let above = [r"C:\a\b", r"C:\a", r"C:\"].map(Path::new);
    let listed = || above.map(|dir| fs.listings_of(dir));
    assert!(at_the_end(&view, cx), "the parent is the first column");
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    let parent = cx.debug_bounds("parent-column").expect("drawn");
    assert_eq!(parent.size.width, px(240.));
    let row = cx.debug_bounds("row-0").expect("the current column's rows");
    assert!(row.left() > parent.right() && row.right() <= list.right());
    assert!(cx.debug_bounds("preview-pane").is_some());
    assert!(cx.debug_bounds("ancestor-1-column").is_none());
    assert_eq!(listed(), [0, 0, 0], "nothing above the parent");

    // The first bit of the next level on screen: that level is listed, the ones above aren't.
    wheel_sideways(&view, cx, 1.);
    wait_drawn(cx, "ancestor-1-row-1");
    assert_eq!(listed(), [1, 0, 0]);
    // The preview stays where it was.
    assert!(
        cx.debug_bounds("preview-pane")
            .is_some_and(|p| p.left() >= list.right())
    );

    // Back at the end, the levels that were there are still watched, and not listed again.
    wheel_sideways(&view, cx, -100.);
    assert!(at_the_end(&view, cx));
    wheel_sideways(&view, cx, 1.);
    wait_drawn(cx, "ancestor-1-row-1");
    assert_eq!(listed(), [1, 0, 0]);
}

/// Scrolled to its start, the view shows every level of the path, the drives first, each with the
/// folder gone into marked; a screen reader finds a list named after each.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_level_of_the_path_has_a_column(cx: &mut TestAppContext) {
    let (_fs, _shell, view, cx) = open_deep(cx);
    list_wide(cx, px(1300.));
    bring_in(&view, cx, "ancestor-4-column");
    wait_drawn(cx, "ancestor-4-drive-1");
    let mut last = px(-1.);
    for (column, row) in [
        ("ancestor-4-column", "ancestor-4-drive-0"),
        ("ancestor-3-column", "ancestor-3-row-0"),
        ("ancestor-2-column", "ancestor-2-row-0"),
        ("ancestor-1-column", "ancestor-1-row-0"),
    ] {
        wait_drawn(cx, row);
        let bounds = cx.debug_bounds(column).expect("drawn");
        assert!(bounds.left() > last, "{column} is right of the one above");
        last = bounds.left();
    }
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let lists = screen.labels("ListBox");
    for name in [r"C:\", "a", "b", "c", "d"] {
        assert!(lists.iter().any(|l| l == name), "{name}: {lists:?}");
    }
    let marked: Vec<&str> = screen
        .with_role("ListBoxOption")
        .filter(|n| n.selected() == Some(true))
        .map(|n| n.label())
        .collect();
    for name in ["a", "b", "c", "d"] {
        assert!(marked.contains(&name), "{name}: {marked:?}");
    }
}

/// A click on a folder two levels up goes there, in the column view still, with that level as the
/// parent and the ones above it kept as they are; the levels below are let go of.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_click_levels_up_goes_there_and_keeps_the_levels_above(cx: &mut TestAppContext) {
    let (fs, _shell, view, cx) = open_deep(cx);
    let (a, b, c) = (
        Path::new(r"C:\a"),
        Path::new(r"C:\a\b"),
        Path::new(r"C:\a\b\c"),
    );
    bring_in(&view, cx, "ancestor-3-column");
    wait_drawn(cx, "ancestor-3-row-1");
    let other = wait_drawn(cx, "ancestor-2-row-1").center();
    cx.simulate_click(other, Modifiers::none());
    wait_until(cx, &view, "there", loaded(r"C:\a\other"));
    redraw(cx);
    view.update(cx, |v, _| {
        assert_eq!(v.view_mode, crate::explorer::ViewMode::Columns);
        assert_eq!(v.parent_column_names(), ["b", "other"]);
    });
    assert!(at_the_end(&view, cx), "the folder gone to is in view");
    assert_eq!(fs.listings_of(a), 1, "the column that was there");
    wait_shell_in(cx, "the levels below let go of", || {
        fs.watcher_count(b) == 0 && fs.watcher_count(c) == 0
    });
    wheel_sideways(&view, cx, 1.);
    wait_drawn(cx, "ancestor-1-row-1");
    assert_eq!(fs.listings_of(Path::new(r"C:\")), 1, "nor this one again");
}

/// Left goes up into a column that is there already, and the view follows the keyboard: an arrow
/// key brings the current column back when the levels above were scrolled to.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_keyboard_brings_the_current_column_back(cx: &mut TestAppContext) {
    let (fs, _shell, view, cx) = open_deep(cx);
    view.update(cx, |v, cx| v.select_index(0, cx));
    redraw(cx);
    bring_in(&view, cx, "ancestor-1-column");
    wait_drawn(cx, "ancestor-1-row-1");
    cx.simulate_keystrokes("down");
    redraw(cx);
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(1));
    assert!(at_the_end(&view, cx), "back with the arrow key");

    bring_in(&view, cx, "ancestor-1-column");
    cx.simulate_keystrokes("left");
    wait_until(cx, &view, "up", loaded(r"C:\a\b\c"));
    redraw(cx);
    assert!(at_the_end(&view, cx), "and after going up");
    assert_eq!(
        view.update(cx, |v, _| v.parent_column_names()),
        ["c", "other"]
    );
    assert_eq!(fs.listings_of(Path::new(r"C:\a\b")), 1, "listed already");
}

/// Files go into a folder two levels above the parent and come out of it as with the parent's
/// column.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_second_level_above_drags_and_takes_drops(cx: &mut TestAppContext) {
    let (_fs, shell, view, cx) = open_deep(cx);
    list_wide(cx, px(1300.));
    bring_in(&view, cx, "ancestor-2-column");
    let other = wait_drawn(cx, "ancestor-2-row-1").center();
    let x = centre(cx, "name:x.txt");
    drag_and_drop(cx, x, other, Modifiers::none());
    wait_shell_in(cx, "the move in", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a\b\c\d\x.txt")],
            dest: PathBuf::from(r"C:\a\other"),
        }]
    );

    redraw(cx);
    let other = centre(cx, "ancestor-2-row-1");
    let row = view.update(cx, |v, _| v.row_height());
    let blank = centre(cx, "name:z.txt") + point(px(0.), row * 4.);
    drag_and_drop(cx, other, blank, Modifiers::none());
    wait_shell_in(cx, "the move out", || shell.ops().len() == 2);
    assert_eq!(
        shell.ops()[1],
        FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a\other")],
            dest: PathBuf::from(r"C:\a\b\c\d"),
        }
    );
}

/// With the levels above scrolled to, a rectangle drawn in the current column selects the rows
/// under it there, and a press in the parent's column still starts none.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_marquee_counts_the_sideways_scroll(cx: &mut TestAppContext) {
    let (_fs, _shell, view, cx) = open_deep(cx);
    bring_in(&view, cx, "ancestor-1-column");
    let none = Modifiers::none();
    let row = view.update(cx, |v, _| v.row_height());
    let (first, second) = (centre(cx, "name:w.txt"), centre(cx, "name:x.txt"));
    let start = point(first.x + px(120.), first.y + row * 6.);
    let end = point(second.x + px(150.), second.y);
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(end, MouseButton::Left, none);
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["x.txt", "y.txt", "z.txt"]
    );
    // Blank space of the parent's column, right of where that column sits at the end.
    let parent = cx.debug_bounds("parent-column").expect("drawn");
    let in_parent = point(parent.center().x, start.y);
    cx.simulate_mouse_down(in_parent, MouseButton::Left, none);
    assert!(!view.update(cx, |v, _| v.marquee_started_for_test()));
    cx.simulate_mouse_up(in_parent, MouseButton::Left, none);
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 3);
}

/// The divider of a level above the parent sizes all of them, its own column staying put under
/// the pointer.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_divider_above_the_parent_sizes_every_level(cx: &mut TestAppContext) {
    let (_fs, _shell, view, cx) = open_deep(cx);
    bring_in(&view, cx, "ancestor-2-column");
    let before = cx.debug_bounds("ancestor-1-column").expect("drawn");
    let grab = point(before.right() - px(1.), before.top() + px(200.));
    drag_by(cx, grab, px(60.));
    release(cx, point(grab.x + px(60.), grab.y));
    assert_eq!(saved(cx).parent, Some(300));
    redraw(cx);
    let after = cx.debug_bounds("ancestor-1-column").expect("drawn");
    assert!((after.left() - before.left()).abs() < px(1.), "{after:?}");
    assert_eq!(after.size.width, px(300.));
}

/// In a folder of a drive, the drives are the column above the drive's: a click on another one
/// goes there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_drives_are_the_first_level(cx: &mut TestAppContext) {
    let (_fs, _shell, view, cx) = open_deep(cx);
    bring_in(&view, cx, "ancestor-4-column");
    let data = wait_drawn(cx, "ancestor-4-drive-1").center();
    cx.simulate_click(data, Modifiers::none());
    wait_until(cx, &view, "on D:", loaded(r"D:\"));
    redraw(cx);
    view.update(cx, |v, _| {
        assert_eq!(v.view_mode, crate::explorer::ViewMode::Columns);
        assert!(v.parent_column_drives().is_some(), "the drives beside it");
    });
}

/// A divider that comes under the pointer while the columns scroll doesn't stop them: the wheel
/// goes through it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_wheel_goes_through_a_divider(cx: &mut TestAppContext) {
    let (_fs, _shell, view, cx) = open_deep(cx);
    let on_divider = parent_divider(&view, cx);
    let hit = cx
        .debug_bounds("parent-column-resize")
        .expect("the divider");
    assert!(hit.contains(&on_divider));
    cx.simulate_event(ScrollEvent {
        position: on_divider,
        delta: ScrollDelta::Lines(point(1., 0.)),
        ..ScrollEvent::default()
    });
    redraw(cx);
    assert!(!at_the_end(&view, cx), "the columns moved");
}

/// The rows of all columns line up, at every density: the same height from the same top. A row of
/// a level above fills its column between the margins the current column's rows have, however
/// short its name, so the folder arrows stand in one line.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_rows_of_all_columns_line_up(cx: &mut TestAppContext) {
    use crate::settings::Density;
    let (_fs, _shell, view, cx) = open_deep(cx);
    let drawn = |cx: &mut VisualTestContext, selector: &'static str| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} isn't drawn"))
    };
    for density in [Density::Standard, Density::Compact, Density::Comfortable] {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.density = density, cx));
        });
        redraw(cx);
        bring_in(&view, cx, "ancestor-1-column");
        wait_drawn(cx, "ancestor-1-row-1");
        for (column, rows) in [
            ("parent-column", ["parent-row-0", "parent-row-1"]),
            (
                "ancestor-1-column",
                ["ancestor-1-row-0", "ancestor-1-row-1"],
            ),
        ] {
            let column = drawn(cx, column);
            for (selector, middle) in rows.into_iter().zip(["row-0", "row-1"]) {
                let (row, middle) = (drawn(cx, selector), drawn(cx, middle));
                assert!(
                    (row.top() - middle.top()).abs() < px(0.5),
                    "{density:?}: {selector} {row:?}, beside it {middle:?}"
                );
                assert_eq!(row.size.height, middle.size.height, "{density:?}");
                let left = row.left() - column.left();
                assert!(
                    (left - crate::theme::list_inset()).abs() < px(1.),
                    "{left:?}"
                );
                // As much on the right, and the column's border.
                let right = column.right() - row.right() - px(1.);
                assert!((right - left).abs() < px(1.), "{selector}: {right:?}");
            }
        }
    }
}

/// Leaving the column view stops watching every level that was on screen.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn leaving_the_column_view_drops_every_watch(cx: &mut TestAppContext) {
    let (fs, _shell, view, cx) = open_deep(cx);
    bring_in(&view, cx, "ancestor-3-column");
    let levels = [r"C:\a\b\c", r"C:\a\b", r"C:\a", r"C:\"].map(Path::new);
    for dir in levels {
        wait_watcher(&fs, dir);
    }
    cx.dispatch_action(crate::explorer::ViewDetails);
    wait_shell_in(cx, "the watches stopped", || {
        levels.iter().all(|dir| fs.watcher_count(dir) == 0)
    });
}

/// #2593: a right click on an item left of the current column opens that item's menu, whose
/// commands act on it, and the folder shown stays.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_level_row_has_its_items_menu(cx: &mut TestAppContext) {
    let (shell, view, _ws, cx) = drop_columns(cx);
    let menu = |cx: &mut VisualTestContext, row: &str| {
        super::side_menus::right_click(cx, row);
        let labels = menu_labels(&view, cx).expect("the menu is open");
        let delete = t!("menu.delete");
        assert!(
            labels.iter().any(|label| label.contains(&*delete)),
            "the folder's menu: {labels:?}"
        );
    };
    menu(cx, "parent-row-2");
    run_command(&view, cx, MenuCommand::Copy);
    wait_shell_in(cx, "copied", || shell.clipboard().is_some());
    let copied = shell.clipboard().unwrap();
    assert_eq!(copied.paths, [PathBuf::from(r"C:\m\b.txt")]);

    menu(cx, "parent-row-0");
    run_command(&view, cx, MenuCommand::Delete);
    wait_shell_in(cx, "deleted", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\m\aaa")],
            recycle: true,
        }]
    );
    let here = view.update(cx, |v, _| v.current_path().map(Path::to_path_buf));
    assert_eq!(here, Some(PathBuf::from(r"C:\m\one")));
}

/// #2593: Rename on such an item edits its name where it is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_level_row_is_renamed_in_its_column(cx: &mut TestAppContext) {
    let (shell, view, _ws, cx) = drop_columns(cx);
    super::side_menus::right_click(cx, "parent-row-2");
    run_command(&view, cx, MenuCommand::Rename);
    redraw(cx);
    let input = cx.debug_bounds("rename-box").expect("the name is edited");
    let row = cx.debug_bounds("parent-row-2").expect("drawn");
    assert!(row.contains(&input.center()), "{input:?} in {row:?}");
    cx.simulate_input("c");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "renamed", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\m\b.txt"),
            new_name: "c.txt".into(),
        }]
    );
}

/// #2593: the keyboard is for the folder clicked left of the current column, a level further up
/// too, until something is selected in the current one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_keyboard_is_for_the_level_row_clicked(cx: &mut TestAppContext) {
    let (fs, shell, view, cx) = open_deep(cx);
    fs.insert_dir(r"C:\a\b\c\other", vec![file("o.txt", 1)]);
    let copied = |cx: &mut VisualTestContext, path: &str| {
        cx.simulate_keystrokes("ctrl-c");
        wait_shell_in(cx, path, || {
            shell
                .clipboard()
                .is_some_and(|c| c.paths == [PathBuf::from(path)])
        });
    };
    let other = centre(cx, "parent-row-1");
    cx.simulate_click(other, Modifiers::none());
    wait_until(cx, &view, "beside it", loaded(r"C:\a\b\c\other"));
    redraw(cx);
    copied(cx, r"C:\a\b\c\other");

    // Up to a folder above: the one clicked, not the one it was left by.
    bring_in(&view, cx, "ancestor-1-column");
    let c = wait_drawn(cx, "ancestor-1-row-0").center();
    cx.simulate_click(c, Modifiers::none());
    wait_until(cx, &view, "above", loaded(r"C:\a\b\c"));
    redraw(cx);
    copied(cx, r"C:\a\b\c");

    view.update(cx, |v, cx| v.select_index(0, cx));
    redraw(cx);
    copied(cx, r"C:\a\b\c\d");
}
