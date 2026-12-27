// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: renaming: the inline box, its checks and click to rename.

use super::*;

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn inline_rename_validates_names(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    fs.insert_dir(dir_path, vec![file("report.docx", 1), file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("end f2");
    let renaming = |v: &Explorer| v.renaming.as_ref().map(|r| r.name.to_string());
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("report.docx")
    );

    // A bad character is flagged under the box as soon as it's typed, not in a toast.
    let problem = |v: &Explorer| v.renaming.as_ref().and_then(|r| r.problem);
    cx.simulate_input("a|b");
    view.update(cx, |v, _| {
        assert_eq!(problem(v), Some(NameError::BadChars));
        assert!(v.error.is_none(), "no toast");
    });
    // Enter is blocked: still editing, message still there, nothing sent.
    cx.simulate_keystrokes("enter");
    view.update(cx, |v, _| {
        assert!(v.renaming.is_some());
        assert_eq!(problem(v), Some(NameError::BadChars));
        assert!(v.error.is_none(), "no toast");
    });
    assert!(shell.ops().is_empty());
    // Fixing it clears the message.
    cx.simulate_keystrokes("backspace backspace");
    view.update(cx, |v, _| assert_eq!(problem(v), None));
    // A trailing period is normal halfway through typing, so it only counts on Enter.
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("draft.");
    view.update(cx, |v, _| assert_eq!(problem(v), None));
    cx.simulate_keystrokes("enter");
    view.update(cx, |v, _| {
        assert!(v.renaming.is_some());
        assert_eq!(problem(v), Some(NameError::Trailing));
    });
    assert!(shell.ops().is_empty());

    // Only the stem is selected by default, so typing replaces the stem and keeps the extension.
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    cx.simulate_keystrokes("f2");
    cx.simulate_input("summary");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "rename done", |v| {
        names(v).contains(&"summary.docx".to_string())
            && selected_name(v).as_deref() == Some("summary.docx")
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\r\report.docx"),
            new_name: "summary.docx".into(),
        }]
    );
}

/// #2837: with everything selected before any item was gone to, F2 opens the box on the first one
/// and Enter renames them all.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn everything_selected_first_thing_is_renamed(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    fs.insert_dir(
        dir_path,
        vec![file("a.jpg", 1), file("b.jpg", 1), file("c.jpg", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-a");
    view.update(cx, |v, _| {
        assert_eq!(v.cursor, None, "no item was gone to");
        assert_eq!(v.selection.len(), 3);
    });
    cx.simulate_keystrokes("f2");
    view.update(cx, |v, _| {
        let renaming = v.renaming.as_ref().expect("the box is open");
        assert_eq!(&*renaming.name, "a.jpg");
        assert_eq!(renaming.batch.len(), 3);
    });
    cx.simulate_input("trip");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "all renamed", |v| {
        let mut names = names(v);
        names.sort();
        names == ["trip (1).jpg", "trip (2).jpg", "trip (3).jpg"]
    });
}

/// #2742: Shift+Delete in the rename box cuts what is selected; with nothing selected it does
/// nothing. Neither asks to delete the file.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_delete_in_the_rename_box_cuts(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    fs.insert_dir(dir_path, vec![file("report.docx", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    let typed = |cx: &mut VisualTestContext| {
        view.update(cx, |v, cx| {
            assert_eq!(v.confirm_title(), None, "asks nothing");
            let rename = v.renaming.as_ref().expect("still renaming");
            rename.input.read(cx).committed_text()
        })
    };

    cx.simulate_keystrokes("home f2 shift-delete");
    assert_eq!(typed(cx), ".docx", "the stem was selected");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .as_deref(),
        Some("report")
    );
    cx.simulate_keystrokes("shift-delete");
    assert_eq!(typed(cx), ".docx");
    cx.simulate_keystrokes("shift-insert");
    assert_eq!(typed(cx), "report.docx");
    assert!(shell.ops().is_empty());
}

/// Tab in the rename box commits and renames the next item, Shift+Tab the previous one, in the
/// order shown (#310).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_in_the_rename_box_moves_to_the_next_item(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    fs.insert_dir(
        dir_path,
        vec![file("a.txt", 1), file("b.txt", 1), file("c.txt", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    wait_watcher(&fs, dir_path);
    let renaming = |v: &Explorer| v.renaming.as_ref().map(|r| r.name.to_string());

    // Tab commits "a2" and goes on to b.txt, which is the one selected.
    cx.simulate_keystrokes("home f2");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("a.txt")
    );
    cx.simulate_input("a2");
    cx.simulate_keystrokes("tab");
    view.update(cx, |v, _| {
        assert_eq!(renaming(v).as_deref(), Some("b.txt"));
        assert_eq!(selected_name(v).as_deref(), Some("b.txt"));
    });
    wait_until(cx, &view, "a renamed", |v| {
        names(v).contains(&"a2.txt".to_string())
    });
    // The renamed row doesn't take the selection back when the rename is done.
    view.update(cx, |v, _| {
        assert_eq!(renaming(v).as_deref(), Some("b.txt"));
        assert_eq!(selected_name(v).as_deref(), Some("b.txt"));
    });

    // A name the box refuses keeps it on this item, with the reason under it.
    cx.simulate_input("x|y");
    cx.simulate_keystrokes("tab");
    view.update(cx, |v, _| {
        assert_eq!(renaming(v).as_deref(), Some("b.txt"));
        assert!(v.renaming.as_ref().is_some_and(|r| r.problem.is_some()));
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("b2.txt");
    cx.simulate_keystrokes("tab");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("c.txt")
    );
    wait_until(cx, &view, "b renamed", |v| {
        names(v).contains(&"b2.txt".to_string())
    });

    // At the last item Tab only commits.
    cx.simulate_input("c2");
    cx.simulate_keystrokes("tab");
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    wait_until(cx, &view, "c renamed", |v| {
        names(v).contains(&"c2.txt".to_string())
    });
    assert_eq!(
        shell.ops(),
        [
            FileOp::Rename {
                path: PathBuf::from(r"C:\r\a.txt"),
                new_name: "a2.txt".into(),
            },
            FileOp::Rename {
                path: PathBuf::from(r"C:\r\b.txt"),
                new_name: "b2.txt".into(),
            },
            FileOp::Rename {
                path: PathBuf::from(r"C:\r\c.txt"),
                new_name: "c2.txt".into(),
            },
        ]
    );

    // Shift+Tab goes back through the list as shown now (a2, b2, c2), and at the first
    // item it only commits. Nothing is typed, so no more renames.
    cx.simulate_keystrokes("end f2");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("c2.txt")
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("b2.txt")
    );
    cx.simulate_keystrokes("shift-tab shift-tab");
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    assert_eq!(shell.ops().len(), 3);
}

/// What the rename box says while typing versus on Enter.
#[test]
fn rename_problems_while_typing_and_on_enter() {
    use crate::explorer::{commit_problem, typing_problem};
    // Typing: only what more typing can't fix.
    assert_eq!(typing_problem("a:b"), Some(NameError::BadChars));
    assert_eq!(typing_problem("what?"), Some(NameError::BadChars));
    assert_eq!(typing_problem(&"x".repeat(256)), Some(NameError::TooLong));
    assert_eq!(typing_problem("report."), None, "the extension comes next");
    assert_eq!(typing_problem("my "), None, "the next word comes next");
    assert_eq!(typing_problem("con"), None, "could become \"console\"");
    assert_eq!(typing_problem(""), None);
    // Enter: everything, except what commit drops (outer spaces) or treats as cancel (empty).
    assert_eq!(commit_problem("report."), Some(NameError::Trailing));
    assert_eq!(commit_problem("con"), Some(NameError::Reserved));
    assert_eq!(commit_problem("a:b"), Some(NameError::BadChars));
    assert_eq!(commit_problem("  notes.txt  "), None);
    assert_eq!(commit_problem("   "), None);
    // Shown as the localized message.
    assert_eq!(
        NameError::BadChars.to_string(),
        arke_core::path::validate_file_name("a?")
            .unwrap_err()
            .to_string()
    );
}

#[gpui::test]
fn new_folder_gets_unique_name_and_starts_rename(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\n");
    let new_folder = t!("ops.new_folder_name").into_owned();
    let second = format!("{new_folder} (2)");
    fs.insert_dir(dir_path, vec![dir(&new_folder), file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\n");
    wait_until(cx, &view, "load", loaded(r"C:\n"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-shift-n");
    wait_until(cx, &view, "new folder appears in rename mode", |v| {
        v.renaming
            .as_ref()
            .is_some_and(|r| &*r.name == second.as_str())
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFolder {
            parent: PathBuf::from(r"C:\n"),
            name: second.clone(),
        }]
    );
}

/// A folder made here shows, and goes into rename mode, even when the folder's watch tells of
/// nothing: soon after the operation the folder is listed again (#1130).
#[gpui::test]
fn a_new_folder_shows_without_a_change_notice(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\quiet");
    fs.insert_dir(dir_path, vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    // The folder is made, and the watch hears nothing of it.
    let made = Arc::clone(&fs);
    *shell.on_op.lock() = Some(Box::new(move |op| {
        if let FileOp::NewFolder { parent, name } = op {
            made.add_entry(
                parent,
                Entry::new(name.as_str(), EntryKind::Dir, 0, None, 0),
            );
        }
    }));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\quiet");
    wait_until(cx, &view, "load", loaded(r"C:\quiet"));
    wait_watcher(&fs, dir_path);
    cx.simulate_keystrokes("ctrl-shift-n");
    let name = t!("ops.new_folder_name").into_owned();
    // The operation ends on a thread of its own, and the wait for a change notice starts only
    // then: the test clock moves on until it has, however late that is on a busy machine.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !view.update(cx, |v, _| {
        v.renaming.as_ref().is_some_and(|r| *r.name == *name)
    }) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for: the new folder shows, in rename mode"
        );
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Multi-item rename: items keep their extensions and are sent as one operation. A folder, a
/// .jpg and a .png can all take the name, so none is numbered, as in File Explorer (#1173); the
/// numbering itself is tested in `ops/batch_names.rs`.
#[gpui::test]
fn renaming_several_items_names_them_all(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:b");
    fs.insert_dir(
        dir_path,
        vec![
            dir("album"),
            file("a.jpg", 1),
            file("b.png", 1),
            file("z.txt", 1),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:b");
    wait_until(cx, &view, "load", loaded(r"C:b"));
    wait_watcher(&fs, dir_path);
    // Album, a.jpg, b.png: select the first three with the cursor on b.png.
    cx.simulate_keystrokes("down shift-down shift-down f2 ctrl-a");
    cx.simulate_input("trip.jpg");
    cx.simulate_keystrokes("enter");
    wait_shell("batch rename", || !shell.ops().is_empty());
    let b = PathBuf::from(r"C:b");
    assert_eq!(
        shell.ops(),
        [FileOp::RenameMany {
            items: vec![
                (b.join("album"), "trip".into()),
                (b.join("a.jpg"), "trip.jpg".into()),
                (b.join("b.png"), "trip.png".into()),
            ],
        }]
    );
}

/// #2150: several items renamed to a name whose numbers are partly taken pass over those without
/// a question, as in File Explorer; also a number only a hidden item has, which the list doesn't
/// show.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn renaming_several_items_passes_over_taken_numbers(cx: &mut TestAppContext) {
    const HIDDEN: u32 = 2;
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\n");
    let hidden = Entry::new("new (2).dat", EntryKind::File, 1, None, HIDDEN);
    fs.insert_dir(
        dir_path,
        vec![
            file("a.dat", 1),
            file("b.dat", 1),
            file("new (1).dat", 1),
            hidden,
        ],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\n");
    wait_until(cx, &view, "load", loaded(r"C:\n"));
    wait_watcher(&fs, dir_path);
    assert_eq!(
        view.update(cx, |v, _| names(v)),
        ["a.dat", "b.dat", "new (1).dat"]
    );
    cx.simulate_keystrokes("down shift-down f2 ctrl-a");
    cx.simulate_input("new.dat");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "renamed", |v| {
        selected_names(v) == ["new (3).dat", "new (4).dat"]
    });
    assert_eq!(
        shell.ops(),
        [FileOp::RenameMany {
            items: vec![
                (dir_path.join("a.dat"), "new (3).dat".into()),
                (dir_path.join("b.dat"), "new (4).dat".into()),
            ],
        }]
    );
    assert_eq!(view.update(cx, |v, _| v.confirm_title()), None);
}

/// #89: a slow second click on the name of the only selected item renames it once the
/// double-click time has passed, like Explorer. Not a double-click, a click beside the name, a
/// key in between, or the click that selects.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn slow_second_click_on_the_name_renames(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, px};
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = click_rename_setup(cx, Arc::clone(&shell));
    let renaming = |cx: &mut VisualTestContext| renaming(&view, cx);
    let wait = past_double_click_time;
    let a = name_at(cx, "name:a.txt");

    cx.simulate_click(a, Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx), None, "the click that selects doesn't rename");
    cx.simulate_click(a, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(renaming(cx), None, "not right away");
    // The wait is the system's double-click time, not a guess of ours.
    let time = crate::platform::sys::double_click_time();
    cx.executor()
        .advance_clock(time.saturating_sub(Duration::from_millis(50)));
    cx.run_until_parked();
    assert_eq!(renaming(cx), None, "not before the double-click time");
    wait(cx);
    assert_eq!(renaming(cx).as_deref(), Some("a.txt"));
    cx.simulate_keystrokes("escape");
    assert_eq!(renaming(cx), None);

    // A double-click opens instead.
    cx.simulate_click(a, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        position: a,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: a,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    wait(cx);
    assert_eq!(renaming(cx), None, "double-click");
    let deadline = Instant::now() + Duration::from_secs(20);
    while shell.opened.lock().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the double-click didn't open the file"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        shell.opened.lock().as_slice(),
        [PathBuf::from(r"C:\r\a.txt")]
    );

    // A key between the click and the wait.
    cx.simulate_click(a, Modifiers::none());
    cx.simulate_keystrokes("a");
    wait(cx);
    assert_eq!(renaming(cx), None, "a key in between");

    // Beside the name, in the same (selected) row.
    cx.simulate_click(gpui::point(a.x + px(420.), a.y), Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx), None, "beside the name");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt"],
        "still selected"
    );

    // Another item: the first click on it only selects it.
    let report = name_at(cx, "name:report.docx");
    cx.simulate_click(report, Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx), None, "selecting another item");
    cx.simulate_click(report, Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx).as_deref(), Some("report.docx"));
}

/// #89: a click on the selected item's name with Ctrl, Shift or Alt, a drag that starts there, or
/// a click on another item before the wait ends doesn't rename.
#[gpui::test]
fn click_to_rename_skips_modifiers_drags_and_other_items(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let (view, cx) = click_rename_setup(cx, Arc::default());
    let renaming = |cx: &mut VisualTestContext| renaming(&view, cx);
    let selected = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_names(v));
    let a = name_at(cx, "name:a.txt");
    let report = name_at(cx, "name:report.docx");
    // Through the other item: a click on `a` while it's selected would be the slow second click.
    let select_a = |cx: &mut VisualTestContext| {
        cx.simulate_click(report, Modifiers::none());
        cx.simulate_click(a, Modifiers::none());
        past_double_click_time(cx);
        assert_eq!(selected(cx), ["a.txt"]);
        assert_eq!(renaming(cx), None);
    };

    for (modifiers, what) in [
        (Modifiers::control(), "ctrl"),
        (Modifiers::shift(), "shift"),
        (Modifiers::alt(), "alt"),
    ] {
        select_a(cx);
        cx.simulate_click(a, modifiers);
        past_double_click_time(cx);
        assert_eq!(renaming(cx), None, "{what}");
    }

    // Dragged a little along its own name and dropped there.
    select_a(cx);
    cx.simulate_mouse_down(a, MouseButton::Left, Modifiers::none());
    let along = point(a.x + px(12.), a.y);
    cx.simulate_mouse_move(along, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(along, MouseButton::Left, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(renaming(cx), None, "drag");
    assert_eq!(selected(cx), ["a.txt"]);
    assert_eq!(
        view.update(cx, |v, _| view_names(v)).len(),
        2,
        "the drag moved nothing"
    );

    // The slow second click, then another item before the wait ends.
    select_a(cx);
    cx.simulate_click(a, Modifiers::none());
    cx.simulate_click(report, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(renaming(cx), None, "another item clicked meanwhile");
    assert_eq!(selected(cx), ["report.docx"]);
}

/// #89: works on the name in the Icons, column and List views too; on a tile, only the name (not
/// the icon above it) does. The List view renames in place in its column (#364).
#[gpui::test]
fn click_to_rename_in_icons_and_column_views(cx: &mut TestAppContext) {
    use gpui::{Modifiers, point, px};
    let (view, cx) = click_rename_setup(cx, Arc::default());
    for what in ["icons", "columns", "list"] {
        match what {
            "icons" => cx.dispatch_action(crate::explorer::ViewIcons),
            "columns" => cx.dispatch_action(crate::explorer::ViewColumns),
            _ => cx.dispatch_action(crate::explorer::ViewList),
        }
        cx.run_until_parked();
        let a = name_at(cx, "name:a.txt");
        // `a` may still be selected from the last view: select the other item first.
        let other = name_at(cx, "name:report.docx");
        cx.simulate_click(other, Modifiers::none());
        cx.simulate_click(a, Modifiers::none());
        past_double_click_time(cx);
        assert_eq!(renaming(&view, cx), None, "{what}: the click that selects");
        if what == "icons" {
            let icon = point(a.x, a.y - px(24.));
            cx.simulate_click(icon, Modifiers::none());
            past_double_click_time(cx);
            assert_eq!(renaming(&view, cx), None, "the tile's icon");
            assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
        }
        cx.simulate_click(a, Modifiers::none());
        past_double_click_time(cx);
        assert_eq!(renaming(&view, cx).as_deref(), Some("a.txt"), "{what}");
        cx.simulate_keystrokes("escape");
        assert_eq!(renaming(&view, cx), None);
    }
}

/// #89 #2295: clicking a selected search result's name again renames it, as in a folder. The first
/// result, which only counts as selected until one is chosen, is selected by the first click.
#[gpui::test]
fn click_to_rename_in_search_results(cx: &mut TestAppContext) {
    use gpui::Modifiers;
    let (view, cx) = click_rename_setup(cx, Arc::default());
    let report = name_at(cx, "name:report.docx");
    cx.simulate_click(report, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["report.docx"]);

    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 1);
    let hit = name_at(cx, "name:report.docx");
    cx.simulate_click(hit, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(renaming(&view, cx), None, "the click that selects");
    cx.simulate_click(hit, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(renaming(&view, cx).as_deref(), Some("report.docx"));
    cx.simulate_keystrokes("escape");
    assert_eq!(renaming(&view, cx), None);
    assert!(view.update(cx, |v, _| v.search.mode), "still searching");
}

/// So does one found in a folder below, which is known by its path from the folder searched
/// (#2756).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn click_to_rename_a_search_result_of_a_folder_below(cx: &mut TestAppContext) {
    use gpui::Modifiers;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\r", vec![dir("in"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\r\in", vec![file("report.docx", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 1);
    cx.run_until_parked();
    let row = cx.debug_bounds("row-0").expect("the result");
    let hit = gpui::point(row.left() + gpui::px(60.), row.center().y);
    for _ in 0..2 {
        assert_eq!(renaming(&view, cx), None);
        cx.simulate_click(hit, Modifiers::none());
        past_double_click_time(cx);
    }
    assert_eq!(renaming(&view, cx).as_deref(), Some(r"in\report.docx"));
}

/// A name longer than any folder can hold (256 characters pasted into the box, #645) is cut to
/// the 255 that fit as it goes in, as in File Explorer's rename box, so the rename goes ahead.
/// In a folder whose path is past `MAX_PATH`, the rename and an open are handed the whole path,
/// nothing of it cut: the file opens with its extension.
#[gpui::test]
fn a_name_past_the_limit_is_cut_to_fit_and_long_paths_stay_whole(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let deep = format!(r"C:\deep\{}\{}", "x".repeat(200), "y".repeat(100));
    assert!(arke_core::path::over_max_path(Path::new(&deep)));
    fs.insert_dir(
        Path::new(&deep),
        vec![dir("New folder"), file("abcdefg.docx", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), &deep);
    wait_until(cx, &view, "load", loaded(&deep));

    cx.simulate_keystrokes("home f2");
    cx.simulate_input(&"a".repeat(arke_core::path::NAME_MAX + 1));
    let longest = "a".repeat(arke_core::path::NAME_MAX);
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("renaming");
        assert_eq!(renaming.input.read(cx).text(), longest);
        assert_eq!(renaming.problem, None, "nothing left to fix");
    });
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "committed", |v| v.renaming.is_none());
    wait_shell_in(cx, "the rename ran", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(&deep).join("New folder"),
            new_name: longest,
        }]
    );

    let doc = PathBuf::from(&deep).join("abcdefg.docx");
    cx.simulate_keystrokes("end enter");
    wait_shell_in(cx, "opened by its whole path", || {
        shell.opened.lock().contains(&doc)
    });
}

/// #874: clicking another item while renaming commits the rename and leaves the selection on the
/// item clicked, as in File Explorer; it used to jump back to the renamed one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn clicking_another_item_while_renaming_selects_it(cx: &mut TestAppContext) {
    use gpui::Modifiers;
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = click_rename_setup(cx, Arc::clone(&shell));
    let a = name_at(cx, "name:a.txt");
    let report = name_at(cx, "name:report.docx");
    cx.simulate_click(report, Modifiers::none());
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    assert_eq!(renaming(&view, cx).as_deref(), Some("report.docx"));
    cx.simulate_input("notes");
    cx.simulate_click(a, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
    // The click takes the keyboard from the box, which commits the rename in the app; the test
    // window sends no blur, so the box is given the keys back to commit with Enter instead, with
    // the selection left as the click made it.
    cx.update(|window, cx| {
        let input = view.update(cx, |v, cx| {
            v.renaming
                .as_ref()
                .map(|r| gpui::Focusable::focus_handle(r.input.read(cx), cx))
        });
        if let Some(input) = input {
            window.focus(&input, cx);
        }
    });
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "the rename ran", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\r\report.docx"),
            new_name: "notes.docx".into(),
        }]
    );
    cx.run_until_parked();
    assert_eq!(renaming(&view, cx), None, "committed");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
}

/// A folder `C:\x` with the given entries, with "Show file extensions" on or off.
fn extension_setup<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
    show_extensions: bool,
    entries: Vec<Entry>,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\x");
    fs.insert_dir(dir_path, entries);
    apply_to_fake_fs(&fs, shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    wait_watcher(&fs, dir_path);
    view.update(cx, |v, _| v.display.show_extensions = show_extensions);
    (view, cx)
}

/// #663: with "Show file extensions" off the rename box holds only the stem and the extension is
/// put back on commit; only the last extension is hidden.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn rename_with_extensions_hidden_keeps_the_extension(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = extension_setup(
        cx,
        &shell,
        false,
        vec![file("archive.tar.gz", 1), file("report.docx", 1)],
    );
    cx.simulate_keystrokes("home f2");
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("renaming");
        assert_eq!(renaming.input.read(cx).text(), "archive.tar");
    });
    cx.simulate_input("bundle");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "the rename ran", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\x\archive.tar.gz"),
            new_name: "bundle.gz".into(),
        }]
    );
}

/// #998: spaces typed at the end of the visible part don't stay before the hidden extension. A
/// name that already had one and isn't edited is left alone.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_space_before_the_hidden_extension_goes(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = extension_setup(
        cx,
        &shell,
        false,
        vec![file("a .txt", 1), file("report.docx", 1)],
    );
    cx.simulate_keystrokes("home f2 enter");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    assert!(shell.ops().is_empty(), "nothing edited, nothing renamed");
    cx.simulate_keystrokes("end f2 ctrl-a");
    cx.simulate_input("notes  ");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "the rename ran", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\x\report.docx"),
            new_name: "notes.docx".into(),
        }]
    );
}

/// Typing a new extension with extensions hidden gives `name.newext.oldext`, as File Explorer
/// does; the extension is still the old one, so the "change the extension?" question isn't asked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn typing_an_extension_while_hidden_goes_before_the_old_one(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = extension_setup(cx, &shell, false, vec![file("report.docx", 1)]);
    cx.simulate_keystrokes("home f2 ctrl-a");
    cx.simulate_input("notes.md");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "the rename ran", || !shell.ops().is_empty());
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\x\report.docx"),
            new_name: "notes.md.docx".into(),
        }]
    );
}

/// Extensions shown: the box holds the whole name, as before.
#[gpui::test]
fn rename_box_holds_the_whole_name_when_extensions_are_shown(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = extension_setup(cx, &shell, true, vec![file("report.docx", 1)]);
    cx.simulate_keystrokes("home f2");
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("renaming");
        assert_eq!(renaming.input.read(cx).text(), "report.docx");
        assert_eq!(renaming.hidden_ext, "");
    });
}

/// #889: a shortcut is shown by its name alone even with extensions shown, as in File Explorer,
/// and its rename box holds that name; the extension is put back on commit.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_hides_its_extension_even_when_extensions_are_shown(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = extension_setup(cx, &shell, true, vec![file("Steam.lnk", 1)]);
    view.update(cx, |v, _| {
        let entry = v
            .view()
            .and_then(|e| e.first().cloned())
            .expect("the shortcut");
        assert_eq!(v.shown_name_of(&entry).as_ref(), "Steam");
    });
    cx.simulate_keystrokes("home f2");
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("renaming");
        assert_eq!(renaming.input.read(cx).text(), "Steam");
        assert_eq!(renaming.hidden_ext, ".lnk");
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Games");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "the rename ran", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\x\Steam.lnk"),
            new_name: "Games.lnk".into(),
        }]
    );
}

/// Folders and files without an extension have nothing to hide.
#[gpui::test]
fn folders_and_extensionless_files_keep_their_whole_name_when_hidden(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = extension_setup(cx, &shell, false, vec![dir("photos.v2"), file("README", 1)]);
    for (keys, name) in [("home f2", "photos.v2"), ("escape end f2", "README")] {
        cx.simulate_keystrokes(keys);
        view.update(cx, |v, cx| {
            let renaming = v.renaming.as_ref().expect("renaming");
            assert_eq!(renaming.input.read(cx).text(), name);
            assert_eq!(renaming.hidden_ext, "");
        });
    }
}

/// A file made by "New file" while extensions are hidden is named by its stem alone, and the
/// extension is put back.
#[gpui::test]
fn a_new_file_is_named_by_its_stem_when_extensions_are_hidden(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = extension_setup(cx, &shell, false, vec![file("a.txt", 1)]);
    let stem = t!("ops.new_text_file_name").into_owned();
    let made = format!("{stem}.txt");
    view.update(cx, |v, cx| {
        v.create_new_of_type(&stem, "txt", crate::shell::NewFill::Empty, true, cx);
    });
    wait_until(cx, &view, "new file in rename mode", |v| {
        v.renaming.as_ref().is_some_and(|r| *r.name == *made)
    });
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("renaming");
        assert_eq!(renaming.input.read(cx).text(), stem);
    });
    cx.simulate_input("todo");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "the rename ran", || shell.ops().len() == 2);
    assert_eq!(
        shell.ops().last(),
        Some(&FileOp::Rename {
            path: PathBuf::from(r"C:\x").join(&made),
            new_name: "todo.txt".into(),
        })
    );
}

/// Files and folders in a folder of the fake file system, read off the UI thread.
pub(super) fn listed(fs: &Arc<FakeFs>, dir: &'static str) -> Vec<String> {
    use arke_core::Fs as _;
    let fs = Arc::clone(fs);
    std::thread::spawn(move || {
        fs.read_dir(Path::new(dir))
            .unwrap()
            .map(|entry| entry.unwrap().name.to_string())
            .collect()
    })
    .join()
    .unwrap()
}

/// A copy of a folder goes on writing under the name it made the folder with: renamed meanwhile,
/// there were two folders with half of the files each. The rename is refused, saying why, and the
/// copy ends with one folder holding everything. Nothing else has to wait for the copy.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_still_being_copied_into_is_not_renamed(cx: &mut TestAppContext) {
    use crate::explorer::ops::OpFollowUp;
    const DEST: &str = r"C:\into";
    let fs = FakeFs::new();
    let dest = Path::new(DEST);
    fs.insert_dir(r"C:\from\Photos", vec![file("a.jpg", 1), file("b.jpg", 1)]);
    fs.insert_dir(dest, vec![dir("Other")]);
    let shell = Arc::new(FakeShell::default());
    {
        let fs = Arc::clone(&fs);
        let rename = move |fs: &FakeFs, path: &Path, new: &str| {
            let old = path.file_name().unwrap().to_str().unwrap();
            fs.remove(dest, old);
            fs.add_entry(dest, dir(new));
            fs.emit_changed(dest, &[old, new]);
        };
        *shell.on_op.lock() = Some(Box::new(move |op| match op {
            // The rest of the files, under the old name whatever the folder is called by now.
            FileOp::Copy { .. } => {
                fs.add_entry(dest, dir("Photos"));
                fs.insert_dir(r"C:\into\Photos", vec![file("b.jpg", 1)]);
                fs.emit_changed(dest, &["Photos"]);
            }
            FileOp::Rename { path, new_name } => rename(&fs, path, new_name),
            FileOp::RenameMany { items } => {
                for (path, new_name) in items {
                    rename(&fs, path, new_name);
                }
            }
            _ => {}
        }));
    }
    let (go_on, gate) = flume::bounded(0);
    *shell.op_gate.lock() = Some(gate);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), DEST);
    wait_until(cx, &view, "load", loaded(DEST));
    wait_watcher(&fs, dest);

    // The copy has made the folder and the first file in it.
    view.update(cx, |v, cx| {
        let sources = vec![PathBuf::from(r"C:\from\Photos")];
        v.run_transfer(sources, dest.to_path_buf(), false, cx);
    });
    wait_shell_in(cx, "the copy runs", || !shell.settled.lock().is_empty());
    fs.insert_dir(r"C:\into\Photos", vec![file("a.jpg", 1)]);
    fs.emit_changed(dest, &["Photos"]);
    wait_until(cx, &view, "the new folder shows", |v| {
        names(v) == ["Other", "Photos"]
    });

    let answered = |v: &Explorer| v.error.is_some() && v.running.count() == 1;
    cx.simulate_keystrokes("end f2");
    cx.simulate_input("Trip");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "the rename is answered", answered);
    // The name typed isn't lost (#2150); Esc gives the rename up.
    wait_until(cx, &view, "the box is back", |v| v.renaming.is_some());
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("the box");
        assert_eq!(renaming.input.read(cx).text(), "Trip");
    });
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    assert!(
        shell.ops().is_empty(),
        "renamed while the copy still writes into it: {:?}",
        shell.ops()
    );
    let busy = t!("fail.still_busy", name = "Photos").into_owned();
    let error = view.update(cx, |v, _| v.error.take());
    assert!(
        error.as_ref().is_some_and(|e| e.contains(&busy)),
        "{error:?}"
    );

    // Several at once: the folder stays, the one the copy has nothing to do with is renamed.
    let photos = (dest.join("Photos"), "Trip (1)".to_owned());
    let other = (dest.join("Other"), "Trip (2)".to_owned());
    view.update(cx, |v, cx| {
        let items = vec![photos, other.clone()];
        v.run_op(FileOp::RenameMany { items }, OpFollowUp::default(), cx);
    });
    wait_until(cx, &view, "the renames are answered", answered);
    assert_eq!(shell.ops(), [FileOp::RenameMany { items: vec![other] }]);
    let error = view.update(cx, |v, _| v.error.take());
    assert!(
        error.as_ref().is_some_and(|e| e.contains(&busy)),
        "{error:?}"
    );

    go_on.send(()).unwrap();
    wait_until(cx, &view, "one folder", |v| {
        v.running.count() == 0 && names(v) == ["Photos", "Trip (2)"]
    });
    assert_eq!(listed(&fs, r"C:\into\Photos"), ["a.jpg", "b.jpg"]);

    // Copied: now it can be renamed.
    view.update(cx, |v, cx| {
        let op = FileOp::Rename {
            path: dest.join("Photos"),
            new_name: "Trip".into(),
        };
        v.run_op(op, OpFollowUp::default(), cx);
    });
    wait_until(cx, &view, "renamed", |v| names(v) == ["Trip", "Trip (2)"]);
}

/// A folder with `names`, where renaming `busy.txt` is refused as a file in use is.
fn refusing_rename_setup<'a>(
    cx: &'a mut TestAppContext,
    names: &[&str],
) -> (Entity<Explorer>, &'a mut VisualTestContext, Arc<FakeShell>) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    let mut entries: Vec<Entry> = names.iter().map(|n| file(n, 1)).collect();
    entries.push(file("busy.txt", 1));
    fs.insert_dir(dir_path, entries);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.fail_delete.lock().push((
        PathBuf::from(r"C:\r\busy.txt"),
        FailReason::InUse,
        Vec::new(),
    ));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    wait_watcher(&fs, dir_path);
    (view, cx, shell)
}

/// #2150: a rename the system refuses (a file in use, a name taken) doesn't lose what was typed:
/// the box comes back on the item with the text, the caret at its end, and the notice says why.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_refused_rename_brings_the_box_back_with_the_typed_name(cx: &mut TestAppContext) {
    let (view, cx, shell) = refusing_rename_setup(cx, &["a.txt"]);
    // Sorted by name, `busy.txt` is the last.
    cx.simulate_keystrokes("end f2");
    cx.simulate_input("renamed");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "the box is back", |v| v.renaming.is_some());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\r\busy.txt"),
            new_name: "renamed.txt".into(),
        }]
    );
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("the box");
        assert_eq!(renaming.name.as_ref(), "busy.txt");
        let input = renaming.input.read(cx);
        assert_eq!(input.text(), "renamed.txt");
        let end = input.text().len();
        assert_eq!(input.selection(), end..end, "the caret is at the end");
        assert!(v.error.is_some(), "the notice says why");
    });
}

/// The box doesn't come back over something the user went on to: here another item's rename
/// (Shift+Tab), which keeps its own box and text, and the notice stays.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_refused_rename_leaves_a_box_the_user_went_on_to(cx: &mut TestAppContext) {
    let (view, cx, _shell) = refusing_rename_setup(cx, &["a.txt"]);
    cx.simulate_keystrokes("home f2 tab");
    cx.simulate_input("renamed");
    // Commits `busy.txt` (refused) and goes back to `a.txt`.
    cx.simulate_keystrokes("shift-tab");
    wait_until(cx, &view, "refused", |v| v.error.is_some());
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("a box");
        assert_eq!(renaming.name.as_ref(), "a.txt", "the other rename's box");
        assert_eq!(renaming.input.read(cx).text(), "a.txt");
    });
}
