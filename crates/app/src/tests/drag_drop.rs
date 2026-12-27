// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: dragging and dropping, inside Arke and out to Windows.

use super::*;

use crate::explorer::drop_policy::{Allowed, Choice, Offers, Role, Target, Transfer};

/// A folder row of the list, as a place to let go on.
const ROW: Target = Target::Folder(Role::ListRow);

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dragging_files_out_of_the_window_hands_them_to_windows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // Press on row 2 (b.txt), move a little inside the window to start the drag, then out past the
    // left edge.
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(
        shell.dragged_out.lock().is_empty(),
        "still inside the window: Arke's own drag"
    );
    // The drag image is built in the background.
    wait_for_drag_image(cx);
    cx.simulate_mouse_move(
        point(px(-20.), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\o\b.txt")]]
    );
    // Files from a list are offered as a copy, a move or shortcuts, as the drop policy says.
    assert_eq!(
        *shell.dragged_out_offers.lock(),
        [crate::shell::DragOffers::ALL]
    );
    assert_eq!(
        *shell.dragged_images.lock(),
        [Some((PathBuf::from(r"C:\o\b.txt"), 1))],
        "image should show the item under the cursor"
    );
    cx.update(|_, cx| assert!(!cx.has_active_drag(), "Arke's own drag should have ended"));
}

/// A drag over another program's window on top of Arke (a launcher toolbar, an always-on-top
/// window) goes to Windows drag and drop even inside Arke's bounds, so the drop lands there
/// instead of moving the files into the pane underneath (#128).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dragging_over_a_window_on_top_of_arke_hands_off_to_windows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    wait_for_drag_image(cx);
    assert!(shell.dragged_out.lock().is_empty());
    // Still inside the window, but now over another program's window.
    shell.covered.store(true, Ordering::Relaxed);
    cx.simulate_mouse_move(
        start + point(px(80.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\o\b.txt")]]
    );
    cx.update(|_, cx| assert!(!cx.has_active_drag(), "Arke's own drag should have ended"));
    assert!(shell.ops().is_empty(), "nothing moved inside Arke");
}

/// #326: Alt+Tab in the middle of a drag. Another program takes the mouse, and the window is told
/// the press is over (our GPUI patch sends a release far outside): the files go to Windows drag
/// and drop, which goes on across the switch. It is marked as handed over after a lost press, so
/// it drops only once Windows has seen the button down (Arke can't tell from the background).
/// A press lost before any drag started hands nothing over.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn alt_tab_mid_drag_hands_the_files_to_windows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseUpEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    let lost = MouseUpEvent {
        button: MouseButton::Left,
        position: point(px(-100_000.), px(-100_000.)),
        modifiers: Modifiers::none(),
        click_count: 0,
    };

    // A press lost before it became a drag: nothing to hand over.
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_event(lost.clone());
    cx.run_until_parked();
    assert!(shell.dragged_out.lock().is_empty(), "no drag yet");
    cx.update(|_, cx| assert!(!cx.has_active_drag()));

    // Esc with Ctrl held: Windows opens Start, which takes the mouse the same way. The drag is
    // cancelled, as with Esc alone.
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::control(),
    );
    cx.run_until_parked();
    wait_for_drag_image(cx);
    shell
        .escape
        .store(true, std::sync::atomic::Ordering::Relaxed);
    cx.simulate_event(lost.clone());
    cx.run_until_parked();
    assert!(shell.dragged_out.lock().is_empty(), "cancelled");
    cx.update(|_, cx| assert!(!cx.has_active_drag()));

    // Alt+Tab mid-drag; an Esc from before it doesn't count.
    shell
        .escape
        .store(true, std::sync::atomic::Ordering::Relaxed);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    wait_for_drag_image(cx);
    cx.simulate_event(lost);
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\o\b.txt")]]
    );
    assert_eq!(*shell.dragged_out_after_lost_press.lock(), [true]);
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::explorer::DraggingOutside>());
    });
    assert!(shell.ops().is_empty(), "nothing moved inside Arke");
}

/// Dragging out and back in: Windows drag is cancelled and Arke's own drag resumes. Dropping on a
/// folder still moves (not the copy GPUI always reports), and dragging out again hands off to
/// Windows again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dragging_back_into_the_window_resumes_arkes_own_drag(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\r", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\r\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    shell
        .drag_returns
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\r");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // Press on a.txt and drag out of the window.
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(
        point(px(-20.), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(shell.dragged_out.lock().len(), 1);
    cx.update(|_, cx| {
        assert!(
            cx.has_active_drag(),
            "dragged back in: Arke's own drag should continue"
        );
        assert!(
            cx.has_global::<crate::explorer::PendingDragOut>(),
            "dragging out again should hand off to Windows"
        );
        assert!(!cx.has_global::<crate::explorer::DraggingOutside>());
    });
    // Drop on sub: move (same volume).
    let sub = point(bounds.left() + px(200.), bounds.top() + row * 0.5);
    cx.simulate_mouse_move(sub, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(sub, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    // File operations run on a background thread.
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\r\a.txt")],
            dest: PathBuf::from(r"C:\r\sub"),
        }]
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dragging_a_selection_out_carries_a_count(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\o",
        vec![file("a.txt", 1), file("b.txt", 1), file("c.txt", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // Select all, then drag from row 2 (b.txt).
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    wait_for_drag_image(cx);
    cx.simulate_mouse_move(
        point(px(-20.), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(shell.dragged_out.lock()[0].len(), 3);
    assert_eq!(
        *shell.dragged_images.lock(),
        [Some((PathBuf::from(r"C:\o\b.txt"), 3))],
        "image of the item under the cursor, count of the whole selection"
    );
    let requests = shell.drag_image_requests.lock().clone();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].0.is_dir);
    assert!(
        !requests[0].1,
        "text files have no thumbnail, so the system icon is used"
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn drag_selected_files_into_a_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\d",
        vec![
            dir("target"),
            file("a.txt", 1),
            file("b.txt", 1),
            file("c.txt", 1),
        ],
    );
    fs.insert_many(r"C:\d\target", 1);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    // Order: target, a.txt, b.txt, c.txt. Select a and b (the first Down lands on target).
    cx.simulate_keystrokes("down down shift-down");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt"]
    );
    // Pressing inside a multi-selection keeps it (ready to drag it all).
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let down = gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position: gpui::point(gpui::px(10.), gpui::px(10.)),
                modifiers: gpui::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            };
            v.on_row_mouse_down_for_test(2, &down, window, cx);
        });
    });
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt"]
    );

    // Dropping on the target folder: same volume, so move.
    let dragged = crate::explorer::DraggedFiles::from_list(view.downgrade(), 2);
    cx.update(|window, cx| {
        crate::explorer::drop_for_test(
            &dragged,
            ROW,
            Some(PathBuf::from(r"C:\d\target")),
            window,
            cx,
        );
    });
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Move {
            sources: vec![PathBuf::from(r"C:\d\a.txt"), PathBuf::from(r"C:\d\b.txt")],
            dest: PathBuf::from(r"C:\d\target"),
        }
    );

    // Dropping into the source folder or into itself does nothing.
    let folder = crate::explorer::DraggedFiles::from_list(view.downgrade(), 0);
    cx.update(|window, cx| {
        crate::explorer::drop_for_test(&dragged, ROW, Some(PathBuf::from(r"C:\d")), window, cx);
        crate::explorer::drop_for_test(
            &folder,
            ROW,
            Some(PathBuf::from(r"C:\d\target\sub")),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(shell.ops().len(), 1);
    // No message: the drop target simply doesn't accept (not highlighted).
    assert!(view.update(cx, |v, _| v.notice.text.clone()).is_none());
    cx.update(|window, cx| {
        let takes = |dragged: &crate::explorer::DraggedFiles, dest: &str| {
            crate::explorer::decide_for_test(dragged, ROW, Some(Path::new(dest)), window, cx)
                .is_some_and(|d| d.accepts)
        };
        assert!(!takes(&folder, r"C:\d\target\sub"));
        assert!(!takes(&dragged, r"C:\d"));
        assert!(takes(&dragged, r"C:\d\target"));
    });
}

/// Moves the drag in progress over tab `ix`, and rests there.
fn drag_over_tab(cx: &mut VisualTestContext, ix: usize) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let tab: &'static str = format!("tab-{ix}").leak();
    let at = cx
        .debug_bounds(tab)
        .unwrap_or_else(|| panic!("{tab} should be drawn"))
        .center();
    cx.simulate_mouse_move(at, Some(gpui::MouseButton::Left), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// Hovering dragged files over another tab switches to it after a pause; leaving early cancels.
#[gpui::test]
fn dragging_files_onto_a_tab_switches_to_it_after_a_pause(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![dir("one"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\s\one", vec![]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), r"C:\s");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\s"));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: PathBuf::from(r"C:\s\one"),
            activate: false,
        });
    });
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 0);
    // Start dragging a.txt.
    let (bounds, row) = first.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag()));

    // Hovering the second tab: no switch before the delay.
    drag_over_tab(cx, 1);
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 0);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        1,
        "should switch after a pause"
    );

    // Passing over the first tab and leaving right away (back over the list): no switch.
    drag_over_tab(cx, 0);
    cx.simulate_mouse_move(start, Some(MouseButton::Left), Modifiers::none());
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);
}

/// Dragging a favorite tile over another moves it there right away (like tabs) and saves the order;
/// releasing keeps it.
#[gpui::test]
fn dragging_a_tile_reorders_the_tiles_live(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:", vec![dir("a"), dir("b"), dir("c"), dir("d")]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:"));
    let tiles: Vec<PathBuf> = ["a", "b", "c", "d"]
        .iter()
        .map(|n| PathBuf::from(r"C:").join(n))
        .collect();
    let order = |names: &[usize]| -> Option<Vec<PathBuf>> {
        Some(names.iter().map(|&i| tiles[i].clone()).collect())
    };
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.favorites = order(&[0, 1, 2, 3]), cx);
        });
    });
    cx.run_until_parked();
    let slot = |cx: &mut VisualTestContext, selector| {
        cx.debug_bounds(selector).expect("the tile should be drawn")
    };
    let (first, third) = (slot(cx, "tile-slot-0"), slot(cx, "tile-slot-2"));

    // Pick up the first tile and move within it: nothing moves yet.
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        first.center() + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag()));
    assert_eq!(settings(cx).favorites, order(&[0, 1, 2, 3]));

    // Entering the third tile moves it there while the drag is still going.
    cx.simulate_mouse_move(third.center(), Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag(), "still dragging"));
    assert_eq!(
        settings(cx).favorites,
        order(&[1, 2, 0, 3]),
        "the dragged tile should take the slot under the cursor"
    );
    // Back over the first slot (now b): moves back.
    cx.simulate_mouse_move(first.center(), Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(settings(cx).favorites, order(&[0, 1, 2, 3]));
    // And forward again, then drop: the order stays.
    cx.simulate_mouse_move(third.center(), Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(third.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    assert_eq!(settings(cx).favorites, order(&[1, 2, 0, 3]));
    assert_eq!(
        view.read_with(cx, |v, _| v.display_path().map(Path::to_path_buf)),
        Some(PathBuf::from(r"C:")),
        "dropping a tile does not open it"
    );
}

/// Alt-drop menu: the default action comes first; "Copy" and "Create shortcut" do that, "Cancel"
/// does nothing.
#[gpui::test]
fn alt_drop_asks_what_to_do(cx: &mut TestAppContext) {
    use crate::explorer::MenuCommand as C;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![dir("target"), file("a.txt", 1)]);
    fs.insert_many(r"C:\d\target", 1);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    let sources = vec![PathBuf::from(r"C:\d\a.txt")];
    let dest = PathBuf::from(r"C:\d\target");
    let open = |cx: &mut gpui::VisualTestContext| {
        let (sources, dest) = (sources.clone(), dest.clone());
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_drop_menu(
                    crate::explorer::PendingDrop::paths(sources, Some(dest)),
                    Choice::Transfer(Transfer::Move),
                    Offers::Transfers(Allowed::ALL),
                    gpui::point(gpui::px(100.), gpui::px(100.)),
                    window,
                    cx,
                );
            });
        });
    };
    let labels = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .map_or_default(crate::explorer::ContextMenuForTest::labels)
        })
    };
    open(cx);
    let shown = labels(cx);
    // Move, copy, create shortcut, separator, cancel. Locale depends on other tests, so only the
    // structure is checked.
    assert_eq!(shown.len(), 5, "{shown:?}");
    assert!(
        shown[0].contains("target") && shown[1].contains("target"),
        "{shown:?}"
    );
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_menu_command(C::DropCancel, window, cx)));
    cx.run_until_parked();
    assert!(shell.ops().is_empty() && view.update(cx, |v, _| v.pending_drop.is_none()));

    open(cx);
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_menu_command(C::DropCopy, window, cx)));
    wait_shell("copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Copy {
            sources: sources.clone(),
            dest: dest.clone(),
        }
    );

    open(cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.run_menu_command(C::DropShortcut, window, cx));
    });
    wait_shell("create shortcut", || {
        !shell.shortcuts_made.lock().is_empty()
    });
    assert_eq!(
        shell.shortcuts_made.lock()[0],
        (sources.clone(), dest.clone())
    );

    // Dropping into one of the dragged items shows no menu. (Into the folder they are in, the
    // policy offers a copy or shortcuts, #667.)
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_drop_menu(
                crate::explorer::PendingDrop::paths(sources.clone(), Some(sources[0].clone())),
                Choice::Transfer(Transfer::Move),
                Offers::Transfers(Allowed::ALL),
                gpui::point(gpui::px(1.), gpui::px(1.)),
                window,
                cx,
            );
        });
    });
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
}

/// The drop menu offers only what the drop policy said: a program that only lets its files be
/// copied gets a copy (and cancel), and the Recycle Bin's menu recycles or deletes permanently,
/// the permanent delete first while Shift was held.
#[gpui::test]
fn the_drop_menu_offers_only_what_the_policy_said(cx: &mut TestAppContext) {
    use crate::explorer::MenuCommand as C;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![dir("target"), file("a.txt", 1)]);
    fs.insert_many(r"C:\d\target", 1);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    let sources = vec![PathBuf::from(r"C:\d\a.txt")];
    let labels = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .map_or_default(crate::explorer::ContextMenuForTest::labels)
        })
    };
    let open = |cx: &mut gpui::VisualTestContext,
                dest: Option<PathBuf>,
                default: Choice,
                offers: Offers| {
        let sources = sources.clone();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_drop_menu(
                    crate::explorer::PendingDrop::paths(sources, dest),
                    default,
                    offers,
                    gpui::point(gpui::px(100.), gpui::px(100.)),
                    window,
                    cx,
                );
            });
        });
    };
    // Copy, separator, cancel.
    open(
        cx,
        Some(PathBuf::from(r"C:\d\target")),
        Choice::Transfer(Transfer::Copy),
        Offers::Transfers(Allowed::COPY),
    );
    assert_eq!(labels(cx).len(), 3, "{:?}", labels(cx));
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_menu_command(C::DropCancel, window, cx)));

    // The Recycle Bin: delete permanently first (Shift was held), then recycle.
    open(cx, None, Choice::DeletePermanently, Offers::Deletes);
    let shown = labels(cx);
    assert_eq!(shown.len(), 4, "{shown:?}");
    view.update(cx, |v, _| {
        let menu = v.context_menu.open.as_ref().expect("the drop menu");
        assert_eq!(
            crate::explorer::ContextMenuForTest::commands(menu)[..2],
            [C::DropDelete, C::DropRecycle]
        );
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.run_menu_command(C::DropRecycle, window, cx));
    });
    wait_shell("recycle", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Delete {
            paths: sources.clone(),
            recycle: true,
        }
    );
}

/// Dragging with the right button and dropping on a folder asks (move, copy, shortcut, cancel)
/// instead of moving; a right click without moving still opens the item's menu on release.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn right_button_drag_asks_what_to_do_on_drop(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\rd", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\rd\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\rd");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\rd"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_a = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    let on_sub = point(bounds.left() + px(200.), bounds.top() + row * 0.5);

    // A plain right click: the menu opens on release, no drag.
    cx.simulate_mouse_down(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.context_menu.open.is_none()),
        "not before release"
    );
    cx.simulate_mouse_up(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.context_menu.open.is_some()));
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    // Closed as a person does, so the keyboard goes back to the list.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));

    // Right drag a.txt onto sub.
    cx.simulate_mouse_down(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(
        on_a + point(px(30.), px(4.)),
        Some(MouseButton::Right),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(cx.has_active_drag(), "the right button started Arke's drag");
        assert!(cx.has_global::<crate::explorer::RightDrag>());
    });
    cx.simulate_mouse_move(on_sub, Some(MouseButton::Right), Modifiers::none());
    cx.simulate_mouse_up(on_sub, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let (menu, pending) = view.update(cx, |v, _| {
        (
            v.context_menu
                .open
                .as_ref()
                .map_or_default(crate::explorer::ContextMenuForTest::labels),
            v.pending_drop
                .as_ref()
                .map(|p| (p.sources.clone(), p.dest.clone())),
        )
    });
    // Same volume, so Move comes first; then copy, shortcut, separator, cancel.
    assert_eq!(menu.len(), 5, "{menu:?}");
    assert!(menu[0].contains("sub"), "{menu:?}");
    assert_eq!(
        pending,
        Some((
            vec![PathBuf::from(r"C:\rd\a.txt")],
            Some(PathBuf::from(r"C:\rd\sub"))
        ))
    );
    assert!(shell.ops().is_empty(), "nothing happens before choosing");
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::explorer::RightDrag>());
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::DropCopy, window, cx);
        });
    });
    wait_shell("copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\rd\a.txt")],
            dest: PathBuf::from(r"C:\rd\sub"),
        }]
    );
}

/// #667: a right drag let go on empty space in the folder the item is in asks too, with a copy
/// first and shortcuts and no move, as File Explorer does. Copy runs into that same folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_right_drag_in_its_own_folder_offers_a_copy_or_shortcuts(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\rd", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\rd\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\rd");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\rd"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_a = point(bounds.left() + px(60.), bounds.top() + row * 1.5);

    cx.simulate_mouse_down(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(
        on_a + point(px(30.), px(4.)),
        Some(MouseButton::Right),
        Modifiers::none(),
    );
    cx.run_until_parked();
    let blank = point(bounds.left() + px(60.), bounds.top() + row * 4.5);
    cx.simulate_mouse_move(blank, Some(MouseButton::Right), Modifiers::none());
    cx.simulate_mouse_up(blank, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::explorer::RightDrag>());
    });
    let (commands, pending) = view.update(cx, |v, _| {
        (
            v.context_menu
                .open
                .as_ref()
                .map_or_default(crate::explorer::ContextMenuForTest::commands),
            v.pending_drop
                .as_ref()
                .map(|p| (p.sources.clone(), p.dest.clone())),
        )
    });
    assert_eq!(
        commands,
        [
            MenuCommand::DropCopy,
            MenuCommand::DropShortcut,
            MenuCommand::DropCancel
        ],
        "a copy first, shortcuts, no move"
    );
    assert_eq!(
        pending,
        Some((
            vec![PathBuf::from(r"C:\rd\a.txt")],
            Some(PathBuf::from(r"C:\rd"))
        ))
    );
    assert!(shell.ops().is_empty(), "nothing happens before choosing");
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::DropCopy, window, cx);
        });
    });
    wait_shell("copy here", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\rd\a.txt")],
            dest: PathBuf::from(r"C:\rd"),
        }]
    );
}

/// #667: a right drag taken to another tab (by resting on it) and let go in its folder asks
/// there, in the tab in front: the tab the drag came from is behind it now, and a menu there
/// would never be seen. The answer runs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_right_drag_into_another_tabs_folder_asks_in_that_tab(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, nested_folders(), Arc::clone(&shell), r"C:\r\1\2\3");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\r\1\2\3"));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: PathBuf::from(r"C:\r\1\2"),
            activate: false,
        });
    });
    cx.run_until_parked();

    // Right drag the file.
    let (bounds, row) = first.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    cx.simulate_mouse_down(start, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Right),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(cx.has_active_drag(), "the right button started Arke's drag");
        assert!(cx.has_global::<crate::explorer::RightDrag>());
    });

    // Rest on the second tab until it comes forward.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let tab = cx
        .debug_bounds("tab-1")
        .expect("tab-1 should be drawn")
        .center();
    cx.simulate_mouse_move(tab, Some(MouseButton::Right), Modifiers::none());
    cx.run_until_parked();
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        1,
        "the drag switched tabs"
    );
    let second = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &second, "the second tab", loaded(r"C:\r\1\2"));
    cx.run_until_parked();

    // Let go on its blank area.
    let (bounds, row) = second.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let blank = point(bounds.left() + px(60.), bounds.top() + row * 4.5);
    assert!(bounds.contains(&blank), "the list has room below its rows");
    cx.simulate_mouse_move(blank, Some(MouseButton::Right), Modifiers::none());
    cx.simulate_mouse_up(blank, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::explorer::RightDrag>());
    });
    assert!(
        first.update(cx, |v, _| v.context_menu.open.is_none()
            && v.pending_drop.is_none()),
        "no menu in the tab behind"
    );
    let pending = second.update(cx, |v, _| {
        v.context_menu.open.as_ref()?;
        v.pending_drop
            .as_ref()
            .map(|p| (p.sources.clone(), p.dest.clone()))
    });
    assert_eq!(
        pending,
        Some((
            vec![PathBuf::from(r"C:\r\1\2\3\file")],
            Some(PathBuf::from(r"C:\r\1\2"))
        )),
        "the menu, in the tab in front"
    );
    assert!(shell.ops().is_empty(), "nothing happens before choosing");
    cx.update(|window, cx| {
        second.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::DropMove, window, cx);
        });
    });
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\r\1\2\3\file")],
            dest: PathBuf::from(r"C:\r\1\2"),
        }]
    );
}

/// #667: a right drag that leaves the window goes on in Windows' drag and drop (with the right
/// button held, so the program it is let go on, File Explorer, asks with its own menu), offering
/// a copy, a move or shortcuts. Arke opens no menu of its own, and its right drag is over once
/// Windows' is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_right_drag_out_of_the_window_hands_the_files_to_windows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Right),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag(), "Arke's own drag inside the window"));
    assert!(shell.dragged_out.lock().is_empty());
    wait_for_drag_image(cx);
    cx.simulate_mouse_move(
        point(px(-20.), start.y),
        Some(MouseButton::Right),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\o\b.txt")]]
    );
    assert_eq!(
        *shell.dragged_out_offers.lock(),
        [crate::shell::DragOffers::ALL]
    );
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag(), "Arke's own drag should have ended");
        assert!(!cx.has_global::<crate::explorer::RightDrag>());
    });
    assert!(
        view.update(cx, |v, _| v.context_menu.open.is_none()),
        "no menu of Arke's"
    );
    assert!(shell.ops().is_empty(), "nothing done inside Arke");
}

/// A folder dropped where nothing happens (on itself, or on its own folder's empty space) takes
/// its drag card and the target it named with it, whichever target turned the drop down (#578):
/// a target that refuses the drop has GPUI end the drag without drawing the window again.
#[gpui::test]
fn a_no_op_drop_leaves_no_drag_card_behind(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\n", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\n\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\n");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\n"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_sub = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    let empty = point(bounds.left() + px(60.), bounds.top() + row * 4.5);
    for (what, target) in [
        ("its own row", on_sub),
        ("its own folder's empty space", empty),
    ] {
        cx.simulate_mouse_down(on_sub, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            on_sub + point(px(30.), px(4.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
        cx.update(|_, cx| assert!(cx.has_active_drag(), "{what}: the drag runs"));
        assert!(
            cx.debug_bounds("drag-card").is_some(),
            "{what}: the card follows the pointer"
        );

        cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(!cx.has_active_drag(), "{what}: the drop ended the drag");
            assert!(
                !crate::explorer::drop_hover_for_test(cx),
                "{what}: no target is left named"
            );
        });
        assert!(
            cx.debug_bounds("drag-card").is_none(),
            "{what}: the card is gone"
        );
        assert!(shell.ops().is_empty(), "{what}: nothing moved");
    }
}

/// The folder tree of #596: a file three levels down, with one folder per level.
fn nested_folders() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\r", vec![dir("1")]);
    fs.insert_dir(r"C:\r\1", vec![dir("2")]);
    fs.insert_dir(r"C:\r\1\2", vec![dir("3")]);
    fs.insert_dir(r"C:\r\1\2\3", vec![file("file", 1)]);
    fs
}

/// Picks up the list's first row (the drag starts once the pointer has moved a little).
fn pick_up_first_row(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag()));
}

/// Drops the drag on the blank area of `view`'s list, below its rows.
fn drop_on_blank_area(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let blank = point(bounds.left() + px(60.), bounds.top() + row * 4.5);
    assert!(bounds.contains(&blank), "the list has room below its rows");
    cx.simulate_mouse_move(blank, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(blank, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// #596: a file dragged up to a folder that the path bar opened on the way (the spring-loaded
/// folder opens in the very list the drag started in) and dropped on the blank area moves there,
/// as it does into a folder whose tab the drag switched to. The list now shows another folder, so
/// what the drag carries can't be read from it at the drop.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drop_into_a_folder_the_path_bar_opened_takes_the_dragged_file(cx: &mut TestAppContext) {
    use gpui::{point, px};
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, nested_folders(), Arc::clone(&shell), r"C:\r\1\2\3");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\r\1\2\3"));
    cx.run_until_parked();
    pick_up_first_row(&view, cx);

    // Held on the path bar's "2": the list opens C:\r\1\2.
    cx.update(|window, cx| {
        crate::spring::hover_at(
            "crumb-2".into(),
            crate::spring::Action::Open(PathBuf::from(r"C:\r\1\2")),
            crate::spring::Target::Explorer(view.downgrade()),
            true,
            point(px(10.), px(10.)),
            window,
            cx,
        );
    });
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    cx.run_until_parked();
    wait_until(cx, &view, "the spring-loaded folder", loaded(r"C:\r\1\2"));
    cx.run_until_parked();

    drop_on_blank_area(&view, cx);
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\r\1\2\3\file")],
            dest: PathBuf::from(r"C:\r\1\2"),
        }],
        "the file picked up moves, not the folder now at its place in the list"
    );
    cx.update(|_, cx| {
        assert!(
            !cx.has_global::<crate::explorer::ListDragStart>(),
            "the drag is over: what it carried is forgotten"
        );
    });
}

/// #596, the way that worked: the drag switches to a tab showing the folder, and the drop on its
/// blank area moves the file there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drop_into_a_folder_a_tab_shows_takes_the_dragged_file(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, nested_folders(), Arc::clone(&shell), r"C:\r\1\2\3");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\r\1\2\3"));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: PathBuf::from(r"C:\r\1\2"),
            activate: false,
        });
    });
    cx.run_until_parked();
    pick_up_first_row(&first, cx);

    drag_over_tab(cx, 1);
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        1,
        "the drag switched tabs"
    );
    let second = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &second, "the second tab", loaded(r"C:\r\1\2"));
    cx.run_until_parked();

    drop_on_blank_area(&second, cx);
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\r\1\2\3\file")],
            dest: PathBuf::from(r"C:\r\1\2"),
        }]
    );
}

/// #1474: a file dragged from one Arke folder to another on another drive copies, and with Shift
/// held it moves, as in File Explorer. Shift pressed while the pointer rests says so on the drag
/// card at once, not only after the next move; let go of, the drop goes by the keys held then.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_moves_a_file_dragged_to_another_drive(cx: &mut TestAppContext) {
    use crate::explorer::drop_policy::Label;
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"D:\src", vec![file("far.txt", 1)]);
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"D:\src");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"D:\src"));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: PathBuf::from(r"C:\a"),
            activate: false,
        });
    });
    cx.run_until_parked();
    pick_up_first_row(&first, cx);
    drag_over_tab(cx, 1);
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    cx.run_until_parked();
    let second = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &second, "the second tab", loaded(r"C:\a"));
    cx.run_until_parked();

    let (bounds, row) = second.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let blank = point(bounds.left() + px(60.), bounds.top() + row * 4.5);
    assert!(bounds.contains(&blank), "the list has room below its rows");
    cx.simulate_mouse_move(blank, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    let line = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            crate::explorer::hovered_at(window.mouse_position(), cx).and_then(|p| p.decision.label)
        })
    };
    assert_eq!(line(cx), Some(Label::Copy), "to another drive: a copy");

    // Shift goes down with the pointer still.
    cx.simulate_modifiers_change(Modifiers::shift());
    cx.run_until_parked();
    assert_eq!(
        line(cx),
        Some(Label::Move),
        "the card follows the keys at once"
    );
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
    assert_eq!(line(cx), Some(Label::Copy), "and back without them");

    cx.simulate_modifiers_change(Modifiers::shift());
    cx.simulate_mouse_up(blank, MouseButton::Left, Modifiers::shift());
    cx.run_until_parked();
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"D:\src\far.txt")],
            dest: PathBuf::from(r"C:\a"),
        }]
    );
}

/// Drops `paths` from another program on the list's blank area with `modifiers` held, as
/// Windows hands them over: the drag's keys first, then the drag. Returns what the cursor showed
/// over the list. Windows only: the cursor's answer is read from the OLE drop target's record.
#[cfg(windows)]
#[expect(
    clippy::option_option,
    reason = "not told yet, or told that a drop does nothing"
)]
fn drop_from_another_program(
    cx: &mut VisualTestContext,
    view: &Entity<Explorer>,
    paths: &[&str],
    modifiers: gpui::Modifiers,
) -> Option<Option<crate::platform::DropEffect>> {
    use gpui::{ExternalPaths, FileDropEvent, point, px};
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let at = point(bounds.left() + px(200.), bounds.top() + row * 6.);
    let _ = crate::platform::sys::take_shown_drop_effect();
    cx.simulate_modifiers_change(modifiers);
    cx.simulate_event(FileDropEvent::Entered {
        position: at,
        paths: ExternalPaths(paths.iter().map(|p| PathBuf::from(*p)).collect()),
    });
    let over = at + point(px(1.), px(0.));
    cx.simulate_event(FileDropEvent::Pending { position: over });
    cx.run_until_parked();
    let shown = crate::platform::sys::take_shown_drop_effect();
    cx.simulate_event(FileDropEvent::Submit { position: over });
    cx.run_until_parked();
    shown
}

/// Files dragged in from the desktop or another program follow the keys held during the drag,
/// as in File Explorer (#609): Shift moves them from another drive, Ctrl copies them on the same
/// drive, Ctrl+Shift makes shortcuts; with no key, the same drive moves and another copies. The
/// cursor shows the same.
#[cfg(windows)]
#[gpui::test]
fn keys_held_while_dragging_from_another_program_decide_the_drop(cx: &mut TestAppContext) {
    use crate::platform::DropEffect;
    use gpui::Modifiers;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    fs.insert_dir(r"C:\src", vec![file("near.txt", 1)]);
    fs.insert_dir(r"D:\src", vec![file("far.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    let keys = |control: bool, shift: bool| Modifiers {
        control,
        shift,
        ..Modifiers::default()
    };

    let cases = [
        (r"D:\src\far.txt", keys(false, true), DropEffect::Move),
        (r"D:\src\far.txt", keys(false, false), DropEffect::Copy),
        (r"C:\src\near.txt", keys(false, false), DropEffect::Move),
        (r"C:\src\near.txt", keys(true, false), DropEffect::Copy),
    ];
    for (n, (path, modifiers, effect)) in cases.into_iter().enumerate() {
        let shown = drop_from_another_program(cx, &view, &[path], modifiers);
        assert_eq!(shown, Some(Some(effect)), "{path} with {modifiers:?}");
        wait_shell_in(cx, "the drop", || shell.ops().len() > n);
        let (sources, dest) = (vec![PathBuf::from(path)], PathBuf::from(r"C:\a"));
        let expected = if effect == DropEffect::Move {
            FileOp::Move { sources, dest }
        } else {
            FileOp::Copy { sources, dest }
        };
        assert_eq!(shell.ops()[n], expected, "{path} with {modifiers:?}");
    }

    let shown = drop_from_another_program(cx, &view, &[r"D:\src\far.txt"], keys(true, true));
    assert_eq!(shown, Some(Some(DropEffect::Link)));
    wait_shell_in(cx, "the shortcut", || {
        !shell.shortcuts_made.lock().is_empty()
    });
    assert_eq!(
        *shell.shortcuts_made.lock(),
        [(
            vec![PathBuf::from(r"D:\src\far.txt")],
            PathBuf::from(r"C:\a")
        )]
    );
    assert_eq!(
        shell.ops().len(),
        cases.len(),
        "no copy or move for shortcuts"
    );
}

/// #1656: a program may go on extracting a big file to the temp folder after the drop returned.
/// Moved to another disk at once, the file ended at what was written by then. The move waits
/// until the file is whole; the program deleting its own copy right after (#168) changes nothing.
#[cfg(windows)]
#[gpui::test]
fn a_dropped_file_still_being_written_arrives_whole(cx: &mut TestAppContext) {
    use std::io::Write as _;
    const CHUNK: usize = 1000;
    const CHUNKS: usize = 40;
    let extracted = tempfile::tempdir().unwrap();
    let other_disk = tempfile::tempdir().unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    {
        // Another disk: the file is copied there, then deleted here, as the copy engine does it.
        let there = other_disk.path().to_path_buf();
        *shell.on_op.lock() = Some(Box::new(move |op| {
            if let FileOp::Move { sources, .. } | FileOp::Copy { sources, .. } = op {
                for source in sources {
                    std::fs::copy(source, there.join(source.file_name().unwrap())).unwrap();
                    std::fs::remove_file(source).unwrap();
                }
            }
        }));
    }
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    let big = extracted.path().join("big.iso");
    let mut writing = std::fs::File::create(&big).unwrap();
    writing.write_all(&[7; CHUNK]).unwrap();
    let path = big.clone();
    let program = std::thread::spawn(move || {
        for _ in 1..CHUNKS {
            std::thread::sleep(Duration::from_millis(25));
            writing.write_all(&[7; CHUNK]).unwrap();
        }
        drop(writing);
        std::fs::remove_file(path).unwrap();
    });
    let dropped = big.to_str().unwrap();
    let _ = drop_from_another_program(cx, &view, &[dropped], gpui::Modifiers::default());
    wait_until(cx, &view, "the drop is done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    program.join().unwrap();
    let arrived = std::fs::read(other_disk.path().join("big.iso")).unwrap();
    assert_eq!(
        arrived.len(),
        CHUNK * CHUNKS,
        "all of the file, not what it held at the drop"
    );
    view.update(cx, |v, _| assert_eq!(v.error, None));
}

/// Alt pressed (and never released) in the window before a drag from another program (#639,
/// #609): the window's own modifiers stay at Alt, since the program the files come from has the
/// keyboard while it drags. The drop follows the keys Windows reports with the drag, so with no
/// Alt there it moves or copies at once and the copy/move menu doesn't open; a drag that does
/// have Alt held still asks.
#[cfg(windows)]
#[gpui::test]
fn a_stale_alt_does_not_open_the_menu_for_a_drop_from_another_program(cx: &mut TestAppContext) {
    use crate::platform::DropEffect;
    use gpui::Modifiers;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    fs.insert_dir(r"C:\src", vec![file("near.txt", 1)]);
    fs.insert_dir(r"D:\src", vec![file("far.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };

    // Alt+A in the other program, or Alt+Tab: this window saw Alt go down and never up.
    cx.simulate_modifiers_change(alt);
    assert!(cx.update(|window, _| window.modifiers().alt));

    // The drag's own key state says no Alt.
    let shown = drop_from_another_program(cx, &view, &[r"C:\src\near.txt"], Modifiers::default());
    assert_eq!(shown, Some(Some(DropEffect::Move)), "the cursor");
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\src\near.txt")],
            dest: PathBuf::from(r"C:\a"),
        }]
    );
    assert_eq!(menu_labels(&view, cx), None, "no copy/move menu");

    // From another drive it copies, the same way.
    cx.simulate_modifiers_change(alt);
    let shown = drop_from_another_program(cx, &view, &[r"D:\src\far.txt"], Modifiers::default());
    assert_eq!(shown, Some(Some(DropEffect::Copy)), "the cursor");
    wait_shell_in(cx, "the copy", || shell.ops().len() > 1);
    assert_eq!(menu_labels(&view, cx), None, "no copy/move menu");

    // Alt really held with the drag: it asks, and does nothing until answered.
    let _ = drop_from_another_program(cx, &view, &[r"D:\src\far.txt"], alt);
    assert_eq!(menu_labels(&view, cx).map(|l| l.len()), Some(5));
    assert_eq!(shell.ops().len(), 2, "nothing was done yet");
}

/// A right-button drag from File Explorer or another program asks on the drop what to do, as an
/// internal right drag does and as File Explorer does (#667); Windows reports the button with the
/// drag. Without the right button the same drop moves at once.
#[cfg(windows)]
#[gpui::test]
fn a_right_button_drag_from_another_program_asks_what_to_do(cx: &mut TestAppContext) {
    use crate::platform::DropEffect;
    use gpui::Modifiers;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    fs.insert_dir(r"C:\src", vec![file("near.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    crate::platform::sys::set_right_button_drop(true);
    let shown = drop_from_another_program(cx, &view, &[r"C:\src\near.txt"], Modifiers::default());
    crate::platform::sys::set_right_button_drop(false);
    assert_eq!(
        shown,
        Some(Some(DropEffect::Move)),
        "the cursor shows the menu's first item"
    );
    assert!(
        menu_labels(&view, cx).is_some_and(|labels| labels.len() >= 5),
        "the copy/move menu"
    );
    assert!(shell.ops().is_empty(), "nothing was done yet");
}

/// #699, #1373, #1615: a program that downloads from a server drags an empty folder of its own and
/// learns where it was let go from the shell's copy of it (a copy hook asked by the copy engine),
/// or from that folder turning up there. So the folder goes through the shell's copy, from where
/// the program put it, into the folder it was let go on, before the drop returns (with the right
/// button too: the program doesn't wait for a menu). Arke's own transfer ran after the drop and
/// told the program nothing. Drops that aren't that go on as before: from a program that lets
/// shortcuts be made to its items (File Explorer, the desktop), or of a folder that holds
/// something.
#[cfg(windows)]
#[gpui::test]
fn a_programs_placeholder_folder_goes_through_the_shells_copy(cx: &mut TestAppContext) {
    use crate::platform::sys;
    use gpui::Modifiers;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    let temp = tempfile::tempdir().unwrap();
    let placeholder = temp.path().join("placeholder-1");
    std::fs::create_dir(&placeholder).unwrap();
    let dropped = placeholder.to_str().unwrap();
    let into_a = || (vec![placeholder.clone()], PathBuf::from(r"C:\a"));
    let copy_only = Some([true, false, false]);
    sys::record_placeholder_copies();

    sys::set_drop_allowed(copy_only);
    let _ = drop_from_another_program(cx, &view, &[dropped], Modifiers::default());
    assert_eq!(
        sys::take_placeholder_copies(),
        [into_a()],
        "through the shell's copy, before the drop returned"
    );
    assert!(shell.ops().is_empty(), "not through Arke's own transfer");

    sys::set_right_button_drop(true);
    let _ = drop_from_another_program(cx, &view, &[dropped], Modifiers::default());
    sys::set_right_button_drop(false);
    assert_eq!(sys::take_placeholder_copies(), [into_a()], "right button");
    assert_eq!(menu_labels(&view, cx), None, "no menu to wait for");
    assert!(shell.ops().is_empty(), "not through Arke's own transfer");

    // File Explorer lets shortcuts be made to what it drags: its drops are as before.
    sys::set_drop_allowed(None);
    let _ = drop_from_another_program(cx, &view, &[dropped], Modifiers::default());
    wait_shell_in(cx, "Arke's own transfer", || !shell.ops().is_empty());
    assert!(
        sys::take_placeholder_copies().is_empty(),
        "from File Explorer"
    );

    let full = temp.path().join("full");
    std::fs::create_dir(&full).unwrap();
    std::fs::write(full.join("a.txt"), b"a").unwrap();
    sys::set_drop_allowed(copy_only);
    let _ = drop_from_another_program(cx, &view, &[full.to_str().unwrap()], Modifiers::default());
    sys::set_drop_allowed(None);
    wait_shell_in(cx, "Arke's own transfer", || shell.ops().len() > 1);
    assert!(
        sys::take_placeholder_copies().is_empty(),
        "a folder that holds something"
    );
}

/// With "always copy" as the drag default (the Total / Double Commander preset), a plain drag on
/// one drive copies, and the cursor says so; Shift still moves.
#[cfg(windows)]
#[gpui::test]
fn the_copy_drag_default_copies_on_the_same_drive(cx: &mut TestAppContext) {
    use crate::explorer::drop_policy::DragDefault;
    use crate::platform::DropEffect;
    use gpui::Modifiers;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    fs.insert_dir(r"C:\src", vec![file("near.txt", 1), file("other.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.drag_default = DragDefault::Copy, cx);
        });
    });
    cx.run_until_parked();

    let shown = drop_from_another_program(cx, &view, &[r"C:\src\near.txt"], Modifiers::default());
    assert_eq!(shown, Some(Some(DropEffect::Copy)), "the cursor");
    wait_shell_in(cx, "the copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\src\near.txt")],
            dest: PathBuf::from(r"C:\a"),
        }]
    );

    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let shown = drop_from_another_program(cx, &view, &[r"C:\src\other.txt"], shift);
    assert_eq!(shown, Some(Some(DropEffect::Move)), "Shift moves");
    wait_shell_in(cx, "the move", || shell.ops().len() > 1);
    assert_eq!(
        shell.ops()[1],
        FileOp::Move {
            sources: vec![PathBuf::from(r"C:\src\other.txt")],
            dest: PathBuf::from(r"C:\a"),
        }
    );
}

/// Files dropped on a program in the list open with it, as in File Explorer (#458): the card says
/// "Open with", and nothing is moved or copied.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn files_dropped_on_a_program_open_with_it(cx: &mut TestAppContext) {
    a_file_is_dropped_on("tool.exe", cx);
}

/// A script the system runs with the files dropped on it (#1268, #2057), found out in the
/// background once the drag is under way.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn files_dropped_on_a_script_run_it(cx: &mut TestAppContext) {
    let (tx, rx) = flume::unbounded::<()>();
    let facts = &crate::type_facts::TAKES_FILES;
    facts.start(|ext| ext == "py", move || tx.send(()).unwrap());
    assert!(!facts.of("py") && !facts.of("ps1"), "not known yet");
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    a_file_is_dropped_on("resize.py", cx);
    assert!(!facts.of("ps1"));
}

fn a_file_is_dropped_on(program_name: &str, cx: &mut TestAppContext) {
    use crate::explorer::drop_policy::Label;
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![file(program_name, 1), file("x.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    cx.run_until_parked();
    let program = cx
        .debug_bounds("row-0")
        .expect("the program's row")
        .center();
    // On its name: the row's blank space would draw a marquee (#917).
    let x = cx
        .debug_bounds("name:x.txt")
        .expect("x.txt's name")
        .center();
    cx.simulate_mouse_down(x, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        x + point(px(30.), px(4.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(program, MouseButton::Left, Modifiers::none());
    let over = program + point(px(1.), px(0.));
    cx.simulate_mouse_move(over, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the drag started");
    let line = cx.update(|window, cx| {
        crate::explorer::hovered_at(window.mouse_position(), cx).and_then(|p| p.decision.label)
    });
    assert_eq!(line, Some(Label::OpenWith));
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    wait_shell_in(cx, "the program", || !shell.programs_run.lock().is_empty());
    assert_eq!(
        *shell.programs_run.lock(),
        [(
            Path::new(r"C:\d").join(program_name),
            vec![PathBuf::from(r"C:\d\x.txt")]
        )]
    );
    assert!(shell.ops().is_empty(), "nothing moved or copied");
}

/// The drop menu on a folder also lists what the folder's drag-and-drop handlers add (an
/// archiver's "Extract here"), after Arke's own items and a separator, as File Explorer's does.
/// The handler is read for the dropped paths and the folder, and its item runs in its own menu.
#[gpui::test]
fn the_drop_menu_lists_the_folders_drop_handlers(cx: &mut TestAppContext) {
    use crate::explorer::MenuCommand as C;
    use crate::shell::{HandlerKind, MenuHandler, ShellMenuEntry};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![dir("target"), file("a.zip", 1)]);
    fs.insert_many(r"C:\d\target", 1);
    let shell = Arc::new(FakeShell::default());
    let handler = MenuHandler {
        key: "Directory".into(),
        clsid: "{00000000-0000-0000-0000-000000000001}".into(),
        name: "Archiver".into(),
        kind: HandlerKind::Extension,
        parent: None,
    };
    let extract = ShellMenuEntry::Item {
        id: 3,
        verb: None,
        label: "Extract here".into(),
        access: None,
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    };
    shell.drop_handlers.lock().push((handler, vec![extract]));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    let sources = vec![PathBuf::from(r"C:\d\a.zip")];
    let dest = PathBuf::from(r"C:\d\target");
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_drop_menu(
                crate::explorer::PendingDrop::paths(sources.clone(), Some(dest.clone())),
                Choice::Transfer(Transfer::Move),
                Offers::Transfers(Allowed::ALL),
                gpui::point(gpui::px(100.), gpui::px(100.)),
                window,
                cx,
            );
        });
    });
    wait_until(cx, &view, "the handler's item", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.labels().iter().any(|l| l == "Extract here"))
    });
    let shown = menu_labels(&view, cx).unwrap_or_default();
    // Move, copy, create shortcut, separator, the handler's item, separator, cancel.
    assert_eq!(shown.len(), 7, "{shown:?}");
    assert_eq!(shown[4], "Extract here", "{shown:?}");
    assert_eq!(*shell.drop_menus_read.lock(), [(sources, dest)]);
    let part = C::ShellPart {
        session: 200,
        id: 3,
    };
    let commands = view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map_or_default(crate::explorer::ContextMenuForTest::commands)
    });
    assert!(commands.contains(&part), "{commands:?}");
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_menu_command(part, window, cx)));
    wait_shell_in(cx, "the handler's command", || {
        !shell.shell_invoked.lock().is_empty()
    });
    assert_eq!(*shell.shell_invoked.lock(), [(200, 3)]);
    assert!(shell.ops().is_empty(), "nothing moved or copied by Arke");
}
