// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: tabs, split panes and the palette.

use super::*;

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tabs_open_switch_and_close(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\t"));

    // Ctrl+T then Enter: the first item opens a new tab on the current folder.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.active, 1);
        assert_eq!(
            tab_paths(ws, cx),
            [Some(PathBuf::from(r"C:\t")), Some(PathBuf::from(r"C:\t"))]
        );
    });

    // Back to the first tab; Ctrl+Enter opens two to its right.
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 0);
    cx.simulate_keystrokes("down down");
    cx.dispatch_action(OpenInNewTab);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.active, 1);
        assert_eq!(tab_paths(ws, cx)[1], Some(PathBuf::from(r"C:\t\two")));
        assert_eq!(tab_paths(ws, cx).len(), 3);
    });

    // Middle click (background tab): no switch, no focus steal.
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: PathBuf::from(r"C:\t\one"),
            activate: false,
        });
    });
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx).len(), 4);
        assert_eq!(tab_paths(ws, cx)[1], Some(PathBuf::from(r"C:\t\one")));
        // The new tab is inserted before, shifting the current tab right by one.
        assert_eq!(ws.active, 2);
    });

    cx.dispatch_action(CloseTab);
    cx.dispatch_action(CloseTab);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| assert_eq!(tab_paths(ws, cx).len(), 2));
    cx.dispatch_action(NewTab);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| assert_eq!(tab_paths(ws, cx).len(), 3));
}

/// Ctrl+Enter on several selected folders opens each in a tab of its own, in the list's order,
/// with the first in front; the files among them are left alone.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_enter_opens_every_selected_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\t",
        vec![dir("one"), dir("three"), dir("two"), file("f.txt", 1)],
    );
    for name in ["one", "three", "two"] {
        fs.insert_dir(Path::new(r"C:\t").join(name), Vec::new());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    view.update(cx, |v, cx| {
        v.selection
            .select_names(["one".into(), "two".into(), "f.txt".into()]);
        v.cursor = Some(0);
        cx.notify();
    });
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [r"C:\t", r"C:\t\one", r"C:\t\two"].map(|p| Some(PathBuf::from(p)))
        );
        assert_eq!(ws.active, 1, "the first in front");
    });
}

/// The menu of several selected folders opens them all, each in a tab or a window of its own. With
/// a file among them, or only files, the menu has neither row.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_menu_of_several_folders_opens_them_all(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\t",
        vec![
            dir("one"),
            dir("three"),
            dir("two"),
            file("f.txt", 1),
            file("g.txt", 1),
        ],
    );
    for name in ["one", "three", "two"] {
        fs.insert_dir(Path::new(r"C:\t").join(name), Vec::new());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let rows = [t!("menu.open_in_new_tab"), t!("menu.open_new_window")].map(String::from);
    let menu_on = |cx: &mut VisualTestContext, names: &[&str]| {
        let row = view.update(cx, |v, _| {
            v.selection
                .select_names(names.iter().map(|n| Arc::<str>::from(*n)));
            view_names(v).iter().position(|n| n == names[0])
        });
        right_click(&view, cx, row);
        let labels = menu_labels(&view, cx).expect("the menu is open");
        rows.clone().map(|row| labels.contains(&row))
    };

    for names in [["one", "f.txt"], ["f.txt", "g.txt"]] {
        assert_eq!(menu_on(cx, &names), [false, false], "{names:?}");
        cx.simulate_keystrokes("escape");
    }

    assert_eq!(menu_on(cx, &["one", "two"]), [true, true]);
    let _ = crate::instance::take_new_windows();
    run_command(&view, cx, MenuCommand::OpenInNewWindow);
    assert_eq!(
        crate::instance::take_new_windows(),
        [r"C:\t\one", r"C:\t\two"].map(|p| Some(PathBuf::from(p)))
    );

    assert_eq!(menu_on(cx, &["one", "two"]), [true, true]);
    run_command(&view, cx, MenuCommand::OpenInNewTab);
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [r"C:\t", r"C:\t\one", r"C:\t\two"].map(|p| Some(PathBuf::from(p)))
        );
        assert_eq!(ws.active, 1, "the first in front");
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_t_opens_typed_paths_recent_folders_and_splits(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\t"));

    // Full path + Enter opens in a new tab.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_input(r"C:\t\one");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let second = ws.update(cx, |ws, cx| {
        assert!(
            ws.palette.open.is_none(),
            "palette should close after choosing"
        );
        assert_eq!(
            tab_paths(ws, cx),
            [
                Some(PathBuf::from(r"C:\t")),
                Some(PathBuf::from(r"C:\t\one"))
            ]
        );
        ws.active_view().clone()
    });
    wait_until(cx, &second, "load", loaded(r"C:\t\one"));

    // Fuzzy match on recent folders: "t" is an open tab, so Enter switches to it.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        let palette = ws.palette.open.as_ref().unwrap().0.read(cx);
        // With an empty query the first item is the current folder.
        assert_eq!(palette.row_labels()[0], r"C:\t\one");
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(ws.update(cx, |ws, _| ws.palette.open.is_none()));

    // Shift+Enter opens in a split.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_input(r"C:\t\two");
    cx.simulate_keystrokes("shift-enter");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        let panes = ws.pane_views();
        assert_eq!(panes.len(), 2, "the same tab should become a split");
        assert_eq!(ws.active_pane(), 1);
        assert_eq!(
            panes[1].read(cx).display_path(),
            Some(Path::new(r"C:\t\two"))
        );
        assert_eq!(tab_paths(ws, cx).len(), 2, "no extra tab should open");
    });
}

/// "Open in split pane" (the command, and a folder's menu item): the folder under the cursor opens
/// in the other side of the tab, which splits first when it isn't; with the tab already split, the
/// other side goes there and no tab or third pane is made.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_opens_in_the_other_pane_from_its_command_and_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two"), file("a.txt", 1)]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\t"));
    assert!(
        crate::commands::find("open_in_split").is_some(),
        "it is a command"
    );

    // A folder's menu has it, a file's doesn't.
    right_click(&first, cx, Some(0));
    let split = t!("menu.open_in_split").into_owned();
    assert!(
        menu_labels(&first, cx).unwrap().contains(&split),
        "a folder offers it"
    );
    cx.simulate_keystrokes("escape");
    right_click(&first, cx, Some(2));
    assert!(
        !menu_labels(&first, cx).unwrap().contains(&split),
        "a file doesn't"
    );
    cx.simulate_keystrokes("escape");

    // Not split yet, the menu on "one": the tab splits and the new side shows it.
    right_click(&first, cx, Some(0));
    run_command(&first, cx, MenuCommand::OpenInSplit);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        let panes = ws.pane_views();
        assert_eq!(panes.len(), 2, "the tab became a split");
        assert_eq!(
            panes[1].read(cx).display_path(),
            Some(Path::new(r"C:\t\one"))
        );
        assert_eq!(tab_paths(ws, cx).len(), 1, "no extra tab");
    });

    // Split already, and the left side asks for "two": the other side goes there.
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInSplit {
            path: PathBuf::from(r"C:\t\two"),
        });
    });
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        let panes = ws.pane_views();
        assert_eq!(panes.len(), 2, "still two panes");
        assert_eq!(
            panes[1].read(cx).display_path(),
            Some(Path::new(r"C:\t\two"))
        );
        assert_eq!(panes[0].read(cx).display_path(), Some(Path::new(r"C:\t")));
    });
}

/// A pane whose folder Arke deletes from the other side of a split goes up to the nearest folder
/// still there, as File Explorer does, instead of keeping a list that can't change any more.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pane_whose_folder_is_deleted_goes_up(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("a"), file("x.txt", 1)]);
    fs.insert_dir(r"C:\t\a", vec![dir("b")]);
    fs.insert_many(r"C:\t\a\b", 1);
    let (ws, cx) = setup_workspace(cx, Arc::clone(&fs), r"C:\t");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\t"));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInSplit {
            path: PathBuf::from(r"C:\t\a\b"),
        });
    });
    cx.run_until_parked();
    let second = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    wait_until(cx, &second, "the other side", loaded(r"C:\t\a\b"));

    // The left side deletes "a", which holds the folder the right side shows.
    fs.remove_dir(Path::new(r"C:\t\a"));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::PathsGone(vec![PathBuf::from(r"C:\t\a")]));
    });
    wait_until(cx, &second, "up to C:\\t", loaded(r"C:\t"));
    ws.update(cx, |ws, _| {
        assert_eq!(ws.pane_views().len(), 2, "still split");
    });
    assert_eq!(
        second.update(cx, |v, _| v.error.clone()),
        None,
        "no error left"
    );
}

/// The folder shown is deleted by another program: its watcher says so, the list is read again,
/// and the pane goes up to the nearest folder still there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_deleted_by_another_program_is_left(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("a")]);
    fs.insert_dir(r"C:\t\a", vec![dir("b")]);
    fs.insert_many(r"C:\t\a\b", 1);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\t\a\b");
    wait_until(cx, &view, "load", loaded(r"C:\t\a\b"));
    // The watch opens on a thread of its own: without it nobody hears of the change.
    let shown = Path::new(r"C:\t\a\b");
    wait_until(cx, &view, "the watch", |_| fs.watcher_count(shown) == 1);
    fs.remove_dir(Path::new(r"C:\t\a"));
    fs.emit(shown, &arke_core::fs::WatchEvent::Rescan);
    wait_until(cx, &view, "up to C:\\t", loaded(r"C:\t"));
}

#[gpui::test]
fn split_panes_copy_to_the_other_side_and_switch_with_tab(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 3);
    // A name the left side doesn't have, so the copy asks nothing.
    fs.insert_dir(r"C:\t\two", vec![file("other.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t\one");
    let left = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &left, "load", loaded(r"C:\t\one"));

    // Split: the right side opens the same folder, then goes to two.
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    right.update(cx, |e, cx| {
        e.navigate(PathBuf::from(r"C:\t\two"), NavKind::New, cx);
    });
    wait_until(cx, &right, "load", loaded(r"C:\t\two"));
    // Render once so each pane learns the other side's folder.
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 1);

    // Shift+Tab to the left side, select the first item, Alt+C copies to the right.
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);
    left.update(cx, |e, cx| e.select_index(0, cx));
    cx.simulate_keystrokes("alt-c");
    wait_shell("copy", || !shell.ops().is_empty());
    match &shell.ops()[0] {
        FileOp::Copy { sources, dest } => {
            assert_eq!(dest, Path::new(r"C:\t\two"));
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].parent(), Some(Path::new(r"C:\t\one")));
        }
        other => panic!("expected a copy, got {other:?}"),
    }

    // Unsplit: the other side closes, as a closed tab would (#796) ...
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.pane_views().len(), 1);
        assert_eq!(tab_paths(ws, cx), [Some(PathBuf::from(r"C:\t\one"))]);
    });
    // ... and Ctrl+Shift+T brings it back as a tab of its own, after the one it was in.
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [
                Some(PathBuf::from(r"C:\t\one")),
                Some(PathBuf::from(r"C:\t\two"))
            ]
        );
    });
}

/// Ctrl+Shift+T reopens closed tabs in their old position; duplicate tab; close other tabs.
#[gpui::test]
fn reopen_duplicate_and_close_other_tabs(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let p = PathBuf::from;
    let paths = |cx: &mut VisualTestContext| ws.update(cx, |ws, cx| tab_paths(ws, cx));
    for dir in [r"C:\t\one", r"C:\t\two"] {
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(p(dir), at, true, window, cx);
        });
    }
    cx.run_until_parked();
    assert_eq!(paths(cx).len(), 3);

    // Close the middle tab one, then Ctrl+Shift+T: it returns to its old position.
    ws.update_in(cx, |ws, window, cx| ws.close_tab(1, window, cx));
    cx.run_until_parked();
    assert_eq!(paths(cx), [Some(p(r"C:\t")), Some(p(r"C:\t\two"))]);
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert_eq!(
        paths(cx),
        [Some(p(r"C:\t")), Some(p(r"C:\t\one")), Some(p(r"C:\t\two"))]
    );
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);

    // Duplicate opens next to it.
    ws.update_in(cx, |ws, window, cx| ws.duplicate_tab(2, window, cx));
    cx.run_until_parked();
    assert_eq!(paths(cx)[3], Some(p(r"C:\t\two")));

    // Close others: only one remains, and the rest can still be reopened.
    ws.update_in(cx, |ws, window, cx| ws.close_other_tabs(1, window, cx));
    cx.run_until_parked();
    assert_eq!(paths(cx), [Some(p(r"C:\t\one"))]);
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert_eq!(paths(cx).len(), 2);
}

/// Home and settings are tabs: they survive switching away and back. Settings opens in a new tab
/// that closes with it.
#[gpui::test]
fn home_and_settings_live_in_tabs(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one")]);
    fs.insert_many(r"C:\t\one", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let titles = tab_names;
    let shown = shown_page;

    // Home opens in the current tab, with a folder tab next to it.
    open_home(cx, false);
    cx.run_until_parked();
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(PathBuf::from(r"C:\t\one"), 1, true, window, cx);
    });
    cx.run_until_parked();
    let home = rust_i18n::t!("home.title").into_owned();
    assert_eq!(titles(cx)[0], home);
    assert_eq!(shown(cx), None, "folder tab should not show home");
    // Back to the first tab: home is still there.
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    assert_eq!(shown(cx).as_deref(), Some(home.as_str()));

    // Settings opens in a new tab; closing settings closes that tab.
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    let settings = rust_i18n::t!("settings.title").into_owned();
    assert_eq!(titles(cx).len(), 3);
    assert_eq!(shown(cx).as_deref(), Some(settings.as_str()));
    close_settings(cx);
    cx.run_until_parked();
    assert_eq!(titles(cx).len(), 2);
    assert_eq!(titles(cx)[0], home, "home should stay in its original tab");
}

/// Ctrl+double-click on a folder opens it in a new tab in the background (the folder stays
/// selected); with Shift too, the new tab comes to the front. Ctrl+click alone still selects
/// (#291).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_double_click_opens_a_folder_in_a_new_tab(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let double_click = |at, modifiers: Modifiers, cx: &mut VisualTestContext| {
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers,
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers,
                click_count,
            });
        }
        cx.run_until_parked();
    };
    let one = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    let two = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    double_click(one, ctrl, cx);
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [
                Some(PathBuf::from(r"C:\t")),
                Some(PathBuf::from(r"C:\t\one"))
            ]
        );
        assert_eq!(ws.active, 0, "in the background");
    });
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["one"]);
    assert!(view.update(cx, |v, _| loaded(r"C:\t")(v)), "this tab stays");

    let ctrl_shift = Modifiers {
        control: true,
        shift: true,
        ..Modifiers::default()
    };
    double_click(two, ctrl_shift, cx);
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx).len(), 3);
        assert_eq!(
            tab_paths(ws, cx)[ws.active],
            Some(PathBuf::from(r"C:\t\two"))
        );
    });
}
