// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a finger on a touch screen (#378). The Windows platform reports touch contacts as
//! GPUI touch events; these tests send the same events.

use gpui::{
    GestureTuning, Modifiers, MouseButton, Pixels, Point, TouchEvent, TouchId, TouchPhase, point,
    px,
};

use super::*;

pub(super) fn touch(cx: &mut VisualTestContext, id: u64, phase: TouchPhase, at: Point<Pixels>) {
    cx.simulate_event(TouchEvent {
        id: TouchId(id),
        phase,
        position: at,
        predicted_position: None,
        force: None,
    });
}

/// Moves touch `id` from `from` by `by`, in `steps` events.
pub(super) fn swipe(
    cx: &mut VisualTestContext,
    id: u64,
    from: Point<Pixels>,
    by: Point<Pixels>,
    steps: u32,
) {
    for step in 1..=steps {
        let part = step as f32 / steps as f32;
        touch(
            cx,
            id,
            TouchPhase::Moved,
            from + point(by.x * part, by.y * part),
        );
    }
}

/// Keeps the finger still for the long press time.
fn hold(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(GestureTuning::default().long_press_duration + Duration::from_millis(1));
    cx.run_until_parked();
}

/// Waits long enough that the finger counts as stopped, so lifting it doesn't fling.
fn stop_finger() {
    std::thread::sleep(Duration::from_millis(60));
}

fn scroll_y(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> f32 {
    view.update(cx, |v, _| f32::from(v.list_scroll_for_test().y))
}

fn many_files(cx: &mut TestAppContext, count: usize) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", count);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.run_until_parked();
    (view, cx)
}

#[gpui::test]
fn a_finger_drag_scrolls_the_list_and_draws_no_marquee(cx: &mut TestAppContext) {
    let (view, cx) = many_files(cx, 300);
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 8.5);
    touch(cx, 1, TouchPhase::Started, start);
    swipe(cx, 1, start, point(px(3.), px(-200.)), 10);
    stop_finger();
    touch(cx, 1, TouchPhase::Ended, start + point(px(3.), px(-200.)));
    let y = scroll_y(&view, cx);
    assert!((y + 200.).abs() < 1., "the list follows the finger: {y}");
    assert!(
        view.update(cx, |v, _| selected_names(v)).is_empty(),
        "no press, no marquee"
    );
    cx.update(|_, cx| assert!(!cx.has_active_drag(), "no file drag"));

    // Back down, past the top: the list stops at its start.
    touch(cx, 2, TouchPhase::Started, start);
    swipe(cx, 2, start, point(px(0.), px(300.)), 10);
    stop_finger();
    touch(cx, 2, TouchPhase::Ended, start + point(px(0.), px(300.)));
    assert!(scroll_y(&view, cx).abs() < 0.5, "stopped at the top");
}

#[gpui::test]
fn a_tap_selects_and_a_double_tap_opens(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("sub"), file("a.txt", 1)]);
    let sub = Path::new(r"C:\t").join("sub");
    fs.insert_dir(&sub, vec![file("inside.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_a = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    touch(cx, 1, TouchPhase::Started, on_a);
    touch(cx, 1, TouchPhase::Ended, on_a);
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);

    let on_sub = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    for id in [2, 3] {
        touch(cx, id, TouchPhase::Started, on_sub);
        touch(cx, id, TouchPhase::Ended, on_sub);
    }
    wait_until(cx, &view, "sub opened", loaded(&sub.to_string_lossy()));
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn holding_then_dragging_moves_files(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\t\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_a = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    let on_sub = point(bounds.left() + px(200.), bounds.top() + row * 0.5);

    touch(cx, 1, TouchPhase::Started, on_a);
    hold(cx);
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt"],
        "the hold presses the item"
    );
    touch(cx, 1, TouchPhase::Moved, on_a + point(px(30.), px(4.)));
    cx.update(|_, cx| {
        assert!(cx.has_active_drag(), "moving after the hold drags the file");
        assert!(cx.has_global::<crate::touch_hold::TouchPress>());
    });
    assert!(scroll_y(&view, cx).abs() < 0.5, "and doesn't scroll");
    touch(cx, 1, TouchPhase::Moved, on_sub);
    touch(cx, 1, TouchPhase::Ended, on_sub);
    cx.run_until_parked();
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\t\a.txt")],
            dest: PathBuf::from(r"C:\t\sub"),
        }]
    );
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::touch_hold::TouchPress>());
    });
}

/// A finger's drag is handed to Windows drag and drop when it leaves the window, as the mouse's is
/// (#1621): the platform tells Windows' drag loop where the finger is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_held_drag_is_handed_to_windows_when_it_leaves_the_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_a = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    touch(cx, 1, TouchPhase::Started, on_a);
    hold(cx);
    touch(cx, 1, TouchPhase::Moved, on_a + point(px(30.), px(4.)));
    // The drag image is built in the background.
    wait_for_drag_image(cx);
    touch(cx, 1, TouchPhase::Moved, point(px(-20.), on_a.y));
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\t\a.txt")]]
    );
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag(), "Arke's own drag ended");
        assert!(
            !cx.has_global::<crate::touch_hold::TouchPress>(),
            "and the next drag is not a finger's"
        );
    });
    assert!(shell.ops().is_empty(), "nothing moved inside Arke");
}

#[gpui::test]
fn holding_in_place_opens_the_context_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1), file("b.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_b = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    touch(cx, 1, TouchPhase::Started, on_b);
    hold(cx);
    touch(cx, 1, TouchPhase::Ended, on_b);
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.context_menu.open.is_some()));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["b.txt"]);
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::touch_hold::TouchPress>());
    });
}

/// The grid scrolls and selects the same way.
#[gpui::test]
fn the_icons_grid_scrolls_and_taps_too(cx: &mut TestAppContext) {
    let (view, cx) = many_files(cx, 400);
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // A tap focuses the list, so the view switch reaches it.
    let first_row = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    touch(cx, 1, TouchPhase::Started, first_row);
    touch(cx, 1, TouchPhase::Ended, first_row);
    cx.dispatch_action(crate::explorer::ViewIcons);
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.view_mode),
        crate::explorer::ViewMode::Icons
    );
    let (tile, grid_left) = view.update(cx, |v, _| (v.tile(), v.measured.grid_left));
    let second = point(
        bounds.left() + grid_left + tile.w * 1.5,
        bounds.top() + crate::theme::s_4() + tile.h * 0.5,
    );
    touch(cx, 2, TouchPhase::Started, second);
    touch(cx, 2, TouchPhase::Ended, second);
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["file_000001.txt"]
    );

    let start = point(bounds.left() + px(60.), bounds.top() + tile.h * 2.5);
    touch(cx, 3, TouchPhase::Started, start);
    swipe(cx, 3, start, point(px(0.), px(-150.)), 6);
    stop_finger();
    touch(cx, 3, TouchPhase::Ended, start + point(px(0.), px(-150.)));
    let y = scroll_y(&view, cx);
    assert!((y + 150.).abs() < 1., "the grid follows the finger: {y}");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["file_000001.txt"],
        "a drag doesn't change the selection"
    );
}

/// Sideways isn't a way this list scrolls: a swipe that way selects the item under the finger and
/// goes neither back nor down the list, however long the list is (#2409).
#[gpui::test]
fn a_sideways_swipe_selects_in_a_list_that_scrolls(cx: &mut TestAppContext) {
    let (view, cx) = many_files(cx, 300);
    let (bounds, row, max) = view.update(cx, |v, _| {
        (
            v.list_bounds_for_test(),
            v.row_height(),
            v.list_scroll_max_for_test(),
        )
    });
    assert!(max.y > px(0.5) && max.x <= px(0.5), "only down: {max:?}");
    for by in [px(150.), px(-150.)] {
        for (id, at) in [(1, 2.5), (2, 5.5)] {
            let start = point(bounds.left() + px(200.), bounds.top() + row * at);
            touch(cx, id, TouchPhase::Started, start);
            swipe(cx, id, start, point(by, px(2.)), 6);
            cx.update(|_, cx| assert!(!cx.has_active_drag(), "it wasn't selected"));
            touch(cx, id, TouchPhase::Ended, start + point(by, px(2.)));
            cx.run_until_parked();
            let picked = format!("file_{:06}.txt", at as usize);
            assert_eq!(view.update(cx, |v, _| selected_names(v)), [picked.as_str()]);
        }
    }
    assert!(scroll_y(&view, cx).abs() < 0.5, "nothing scrolled");
    cx.update(|_, cx| assert!(!cx.has_global::<crate::touch_hold::TouchPress>()));

    // Down the list it scrolls, on a selected item too.
    let on_picked = point(bounds.left() + px(60.), bounds.top() + row * 5.5);
    touch(cx, 3, TouchPhase::Started, on_picked);
    swipe(cx, 3, on_picked, point(px(0.), px(-100.)), 6);
    cx.update(|_, cx| assert!(!cx.has_active_drag(), "no drag"));
    stop_finger();
    touch(
        cx,
        3,
        TouchPhase::Ended,
        on_picked + point(px(0.), px(-100.)),
    );
    let y = scroll_y(&view, cx);
    assert!((y + 100.).abs() < 1., "the list follows the finger: {y}");
}

/// A swipe on what is selected drags all of it at once, with no hold first (#2409).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_swipe_on_the_selection_moves_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\t",
        vec![dir("sub"), file("a.txt", 1), file("b.txt", 1)],
    );
    fs.insert_dir(r"C:\t\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let spot = |x: f32, at: f32| point(bounds.left() + px(x), bounds.top() + row * at);

    // The list is short: up and down draws a marquee too, from an item that isn't selected.
    let (on_b, on_a) = (spot(60., 2.5), spot(90., 1.4));
    touch(cx, 1, TouchPhase::Started, on_b);
    swipe(cx, 1, on_b, on_a - on_b, 6);
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    touch(cx, 1, TouchPhase::Ended, on_a);
    cx.run_until_parked();
    let mut picked = view.update(cx, |v, _| selected_names(v));
    picked.sort();
    assert_eq!(picked, ["a.txt", "b.txt"]);

    let on_sub = spot(200., 0.5);
    touch(cx, 2, TouchPhase::Started, on_a);
    swipe(cx, 2, on_a, on_sub - on_a, 6);
    cx.update(|_, cx| assert!(cx.has_active_drag(), "the files are dragged"));
    touch(cx, 2, TouchPhase::Ended, on_sub);
    cx.run_until_parked();
    wait_shell("move", || !shell.ops().is_empty());
    let ops = shell.ops();
    let [FileOp::Move { sources, dest }] = ops.as_slice() else {
        panic!("one move: {ops:?}");
    };
    let mut sources = sources.clone();
    sources.sort();
    assert_eq!(
        sources,
        [PathBuf::from(r"C:\t\a.txt"), PathBuf::from(r"C:\t\b.txt")]
    );
    assert_eq!(dest, Path::new(r"C:\t\sub"));
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::touch_hold::TouchPress>());
    });
}

/// The List view scrolls sideways: there a finger scrolls that way, and up or down selects.
#[gpui::test]
fn in_the_list_view_the_finger_selects_up_and_down(cx: &mut TestAppContext) {
    let (view, cx) = many_files(cx, 400);
    view.update(cx, |v, cx| {
        v.pick_view_mode(crate::explorer::ViewMode::List, cx);
    });
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(300.), bounds.top() + row * 1.5);
    touch(cx, 1, TouchPhase::Started, start);
    swipe(cx, 1, start, point(px(-120.), px(0.)), 6);
    stop_finger();
    touch(cx, 1, TouchPhase::Ended, start + point(px(-120.), px(0.)));
    let x = view.update(cx, |v, _| f32::from(v.list_scroll_for_test().x));
    assert!((x + 120.).abs() < 1., "it follows the finger: {x}");
    assert!(view.update(cx, |v, _| selected_names(v)).is_empty());

    touch(cx, 2, TouchPhase::Started, start);
    swipe(cx, 2, start, point(px(0.), row * 2.), 6);
    touch(cx, 2, TouchPhase::Ended, start + point(px(0.), row * 2.));
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 3);
    let after = view.update(cx, |v, _| f32::from(v.list_scroll_for_test().x));
    assert!((after - x).abs() < 0.5, "and nothing scrolled");
}

/// A finger moving sideways outside a list goes neither back nor forward: that is a touchpad's
/// swipe, whose events look the same (#2409).
#[gpui::test]
fn a_finger_never_goes_back(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("sub")]);
    let sub = Path::new(r"C:\t").join("sub");
    fs.insert_dir(&sub, vec![file("inside.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    view.update(cx, |v, cx| v.navigate(sub.clone(), NavKind::New, cx));
    wait_until(cx, &view, "sub", loaded(&sub.to_string_lossy()));
    cx.run_until_parked();
    let bounds = view.update(cx, |v, _| v.list_bounds_for_test());
    // On the sidebar.
    let start = point(bounds.left() - px(150.), bounds.top() + px(120.));
    touch(cx, 1, TouchPhase::Started, start);
    swipe(cx, 1, start, point(px(140.), px(0.)), 10);
    stop_finger();
    touch(cx, 1, TouchPhase::Ended, start + point(px(140.), px(0.)));
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.current_path().map(Path::to_path_buf)),
        Some(sub)
    );
}

/// The mouse works as before: a drag from empty space draws a marquee, on an item it drags.
#[gpui::test]
fn the_mouse_still_draws_a_marquee(cx: &mut TestAppContext) {
    let (view, cx) = many_files(cx, 6);
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    assert!(
        bounds.size.height > row * 8.,
        "need empty space below the rows: {bounds:?}"
    );
    let x = bounds.left() + px(200.);
    let blank = point(x, bounds.top() + row * 6.5);
    let up_to = point(x + px(40.), bounds.top() + row * 2.5);

    // A finger over the same space does the same: there is nothing to scroll here.
    touch(cx, 1, TouchPhase::Started, blank);
    swipe(cx, 1, blank, up_to - blank, 8);
    touch(cx, 1, TouchPhase::Ended, up_to);
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 4);

    cx.simulate_mouse_down(blank, MouseButton::Left, Modifiers::none());
    assert!(view.update(cx, |v, _| selected_names(v)).is_empty());
    cx.simulate_mouse_move(up_to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(up_to, MouseButton::Left, Modifiers::none());
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 4);
    assert!(scroll_y(&view, cx).abs() < 0.5);

    let on_first = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    cx.simulate_mouse_down(on_first, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        on_first + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.update(|_, cx| assert!(cx.has_active_drag(), "a mouse drag on an item drags it"));
    cx.simulate_mouse_up(
        on_first + point(px(30.), px(4.)),
        MouseButton::Left,
        Modifiers::none(),
    );
}

/// A flick glides on after the finger lifts, slowing down, until another touch stops it. GPUI's
/// recognizer runs the glide on frames (`Window::on_next_frame`), by its own clock, which the
/// test moves by hand: how fast the finger moved and how long each frame took don't depend on
/// the machine.
#[gpui::test]
fn a_flick_glides_on_slowing_down_until_a_touch_stops_it(cx: &mut TestAppContext) {
    const FRAME: Duration = Duration::from_millis(60);
    let (view, cx) = many_files(cx, 2000);
    let bounds = view.update(cx, |v, _| v.list_bounds_for_test());
    let start = point(bounds.left() + px(60.), bounds.bottom() - px(40.));
    // From here on the recognizer's clock only moves when the test moves it.
    gpui::advance_gesture_clock(Duration::ZERO);
    touch(cx, 1, TouchPhase::Started, start);
    for step in 1..=8 {
        gpui::advance_gesture_clock(Duration::from_millis(4));
        touch(
            cx,
            1,
            TouchPhase::Moved,
            start - point(px(0.), px(25. * step as f32)),
        );
    }
    touch(cx, 1, TouchPhase::Ended, start - point(px(0.), px(200.)));
    let mut last = scroll_y(&view, cx);
    assert!((last + 200.).abs() < 1., "while the finger is down: {last}");

    // Each frame glides by the time since the last; the speed drops from frame to frame.
    let mut speeds = Vec::new();
    for _ in 0..3 {
        gpui::advance_gesture_clock(FRAME);
        let callbacks = cx.update(gpui::Window::simulate_next_frame);
        cx.run_until_parked();
        assert!(callbacks > 0, "the glide asks for the next frame");
        let y = scroll_y(&view, cx);
        speeds.push((last - y) / FRAME.as_secs_f32());
        last = y;
    }
    assert!(speeds[0] > 50., "it glides on: {speeds:?}");
    assert!(speeds[1] > 0., "{speeds:?}");
    assert!(speeds[2] < speeds[0] * 0.95, "and slows down: {speeds:?}");

    // A touch stops it, without a tap.
    let catch = point(bounds.left() + px(60.), bounds.top() + px(100.));
    touch(cx, 2, TouchPhase::Started, catch);
    touch(cx, 2, TouchPhase::Ended, catch);
    let stopped = scroll_y(&view, cx);
    gpui::advance_gesture_clock(Duration::from_millis(30));
    cx.update(gpui::Window::simulate_next_frame);
    cx.run_until_parked();
    gpui::advance_gesture_clock(Duration::from_millis(30));
    cx.update(gpui::Window::simulate_next_frame);
    cx.run_until_parked();
    let y = scroll_y(&view, cx);
    assert!(
        (y - stopped).abs() < 0.5,
        "stopped where it was caught: {y} {stopped}"
    );
    assert!(view.update(cx, |v, _| selected_names(v)).is_empty());
}
