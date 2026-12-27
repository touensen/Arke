// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: file operations: copy, move, delete, undo and redo.

use super::*;

/// Filtering drops the items it hides from the selection, so the selection bar counts only what's
/// on screen and Delete can never reach an item the user can't see.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn delete_after_filtering_never_hits_hidden_items(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\s");
    fs.insert_dir(
        dir_path,
        vec![
            file("alpha.txt", 1),
            file("beta.txt", 1),
            file("gamma.txt", 1),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));

    // beta selected, then a filter that hides it: nothing is selected any more and Delete does
    // nothing.
    cx.simulate_keystrokes("down down");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["beta.txt"]);
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("gamma");
    view.update(cx, |v, _| {
        assert_eq!(view_names(v), ["gamma.txt"]);
        assert!(v.selection.is_empty(), "hidden beta still selected");
        assert_eq!(v.selection.cursor(), None, "cursor still on hidden beta");
    });
    cx.dispatch_action(DeleteFiles);
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "deleted a hidden item");

    // Clearing the filter doesn't bring the dropped selection back.
    cx.simulate_keystrokes("escape");
    view.update(cx, |v, _| {
        assert_eq!(view_names(v).len(), 3);
        assert!(v.selection.is_empty());
    });

    // alpha and beta selected, filter keeps only alpha: Delete takes alpha alone.
    cx.simulate_keystrokes("home shift-down");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["alpha.txt", "beta.txt"]
    );
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("alp");
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 1);
    cx.dispatch_action(DeleteFiles);
    wait_until(cx, &view, "delete runs", |_| !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\s\alpha.txt")],
            recycle: true,
        }]
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn copy_cut_paste_through_clipboard(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![file("a.txt", 1), file("b.txt", 1), file("c.txt", 1)],
    );
    fs.insert_dir(r"C:\b", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));

    cx.simulate_keystrokes("down shift-down ctrl-c");
    wait_shell("put on clipboard", || shell.clipboard().is_some());
    assert_eq!(
        shell.clipboard(),
        Some(ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\a\a.txt"), PathBuf::from(r"C:\a\b.txt")],
            cut: false,
        })
    );
    // Copying to the clipboard is quiet: nothing to look at, so no toast.
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.notice.text.clone()), None);

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load b", loaded(r"C:\b"));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "paste done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\a\a.txt"), PathBuf::from(r"C:\a\b.txt")],
            dest: PathBuf::from(r"C:\b"),
        }]
    );
    // Pasted items get selected once the watcher reports them.
    view.update(cx, |v, _| {
        assert!(v.selection.contains("a.txt") && v.selection.contains("b.txt"));
    });

    // Cut: sources drawn translucent; clipboard cleared after paste.
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back to a", loaded(r"C:\a"));
    cx.simulate_keystrokes("end ctrl-x");
    wait_shell("cut", || shell.clipboard().is_some_and(|c| c.cut));
    // The clipboard is written on its own thread; the faded marks follow once it reports back.
    let names: Vec<Arc<str>> = ["b.txt", "c.txt"].map(Arc::from).to_vec();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.update(cx, |v, cx| v.cut_flags(&names, cx)) == [false, true] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the cut marks"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.simulate_keystrokes("alt-right");
    wait_until(cx, &view, "to b", loaded(r"C:\b"));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "move done", |_| shell.ops().len() == 2);
    wait_shell("clipboard cleared", || shell.clipboard().is_none());
    assert_eq!(
        shell.ops()[1],
        FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a\c.txt")],
            dest: PathBuf::from(r"C:\b"),
        }
    );
}

/// A paste right after a copy that isn't on the clipboard yet (slow for a server's files) waits
/// for it, instead of pasting what was copied before.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_paste_waits_for_the_copy_before_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let names = ["a.txt", "b.txt", "c.txt"];
    fs.insert_dir(r"C:\a", names.iter().map(|n| file(n, 1)).collect());
    fs.insert_dir(r"C:\b", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));

    cx.simulate_keystrokes("down ctrl-c");
    wait_shell("one on clipboard", || shell.clipboard().is_some());

    let (open, gate) = flume::bounded(0);
    *shell.clipboard_gate.lock() = Some(gate);
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load b", loaded(r"C:\b"));
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.running.count()),
        0,
        "nothing is pasted before the copy is there"
    );
    assert!(shell.ops().is_empty());

    open.send(()).unwrap();
    wait_until(cx, &view, "paste done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: names.iter().map(|n| Path::new(r"C:\a").join(n)).collect(),
            dest: PathBuf::from(r"C:\b"),
        }]
    );
}

/// A folder's menu has Paste while the clipboard has files, and it pastes into that folder, not
/// the one shown (#1087); without files on the clipboard it has no Paste.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folders_menu_pastes_into_that_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\a\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let paste = t!("menu.paste").into_owned();

    right_click(&view, cx, Some(0));
    assert!(
        !menu_labels(&view, cx).unwrap().contains(&paste),
        "nothing to paste yet"
    );
    cx.simulate_keystrokes("escape");

    // The file on the clipboard.
    cx.simulate_keystrokes("down down ctrl-c");
    wait_shell("put on clipboard", || shell.clipboard().is_some());
    right_click(&view, cx, Some(0));
    assert!(
        menu_labels(&view, cx).unwrap().contains(&paste),
        "the folder offers Paste"
    );
    run_command(&view, cx, MenuCommand::PasteInto);
    wait_until(cx, &view, "paste done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\a\a.txt")],
            dest: PathBuf::from(r"C:\a\sub"),
        }]
    );
}

/// "Paste shortcut" is in the empty space's menu while files are on the clipboard, and only
/// then; it makes a shortcut to each in the folder shown and copies nothing (#2462). Cut files
/// stay cut and where they are.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn paste_shortcut_makes_shortcuts_to_the_files_on_the_clipboard(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let paste = t!("menu.paste_shortcut").into_owned();
    let offered = |cx: &mut VisualTestContext| {
        right_click(&view, cx, None);
        let there = menu_labels(&view, cx).unwrap().contains(&paste);
        cx.simulate_keystrokes("escape");
        there
    };
    assert!(!offered(cx), "nothing on the clipboard");
    // From the keyboard it does nothing then either.
    cx.dispatch_action(crate::explorer::ops::PasteShortcut);
    cx.run_until_parked();

    *shell.data_clipboard.lock() = Some(crate::shell::ClipboardData::Text("text".into()));
    assert!(!offered(cx), "text has nothing to lead to");

    cx.simulate_keystrokes("ctrl-a ctrl-x");
    wait_shell("put on clipboard", || shell.clipboard().is_some());
    assert!(offered(cx), "files on the clipboard");
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::PasteShortcut);
    wait_shell("shortcuts", || !shell.shortcuts_made.lock().is_empty());
    assert_eq!(
        *shell.shortcuts_made.lock(),
        [(
            vec![PathBuf::from(r"C:\a\a.txt"), PathBuf::from(r"C:\a\b.txt")],
            PathBuf::from(r"C:\a")
        )]
    );
    assert!(shell.ops().is_empty(), "nothing was copied or moved");
    assert!(shell.clipboard().is_some(), "still cut");
}

/// Of two items cut, one can't be moved: it alone is still cut, so pasting again moves it instead
/// of failing on the one that is gone (#2703).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn what_a_paste_could_not_move_stays_cut(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 1), file("b.exe", 1)]);
    fs.insert_dir(r"C:\b", Vec::new());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.simulate_keystrokes("ctrl-a ctrl-x");
    wait_shell_in(cx, "cut", || shell.clipboard().is_some());
    cx.run_until_parked();
    let marks = |cx: &mut VisualTestContext| {
        let names = [Arc::from("a.txt"), Arc::from("b.exe")];
        view.update(cx, |v, cx| v.cut_flags_in(Path::new(r"C:\a"), &names, cx))
    };
    assert_eq!(marks(cx), [true, true]);
    let running = PathBuf::from(r"C:\a\b.exe");
    shell.deny_settled.lock().push(running.clone());
    let gate = {
        let (open, gate) = flume::bounded(1);
        *shell.op_gate.lock() = Some(gate);
        open
    };
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), NavKind::New, cx);
    });
    wait_until(cx, &view, "there", loaded(r"C:\b"));
    cx.simulate_keystrokes("ctrl-v");
    wait_shell_in(cx, "under way", || !shell.settled.lock().is_empty());
    fs.remove(Path::new(r"C:\a"), "a.txt");
    gate.send(()).unwrap();
    wait_until(cx, &view, "refused", |v| v.running.count() == 0);
    cx.run_until_parked();
    assert_eq!(
        shell.clipboard(),
        Some(ClipboardFiles {
            paths: vec![running],
            cut: true,
        })
    );
    assert_eq!(marks(cx), [false, true], "drawn as cut still");
}

/// A folder isn't pasted into itself or a folder inside it, cut or copied, as a drop there isn't
/// offered: nothing is handed to the copy engine, the error says why, and what was cut is still
/// on the clipboard for another folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_is_not_pasted_into_itself(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("docs"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\a\docs", vec![dir("in")]);
    fs.insert_dir(r"C:\a\docs\in", Vec::new());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let on_clipboard = |cut| ClipboardFiles {
        paths: [r"C:\a\a.txt", r"C:\a\docs"].map(PathBuf::from).to_vec(),
        cut,
    };
    for (cut, dest) in [(true, r"C:\a\docs\in"), (false, r"C:\a\docs")] {
        view.update(cx, |v, cx| {
            v.navigate(PathBuf::from(dest), NavKind::New, cx);
        });
        wait_until(cx, &view, dest, loaded(dest));
        *shell.clipboard.lock() = Some((on_clipboard(cut), 1));
        cx.simulate_keystrokes("ctrl-v");
        wait_until(cx, &view, "pasted or refused", |v| v.running.count() == 0);
        assert!(shell.ops().is_empty(), "{:?}", shell.ops());
        let error = view.update(cx, |v, _| v.error.take());
        let why = t!("fail.into_itself").into_owned();
        assert!(
            error
                .as_ref()
                .is_some_and(|e| e.contains("docs") && e.contains(&why)),
            "{error:?}"
        );
        assert_eq!(shell.clipboard(), Some(on_clipboard(cut)));
    }
}

/// After Copy the copied rows flash once, quietly (no toast); after Cut the cut items stay faded
/// in every view, the column view's parent column too, once a folder beside them is opened.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn copied_items_flash_and_cut_items_fade_in_the_parent_column(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\m",
        vec![dir("one"), file("a.txt", 1), file("b.txt", 1)],
    );
    fs.insert_dir(r"C:\m\one", vec![file("x.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    // Order: one, a.txt, b.txt.
    let names: Vec<Arc<str>> = ["one", "a.txt", "b.txt"].map(Arc::from).to_vec();

    cx.simulate_keystrokes("down down ctrl-c");
    wait_shell("copied", || shell.clipboard().is_some_and(|c| !c.cut));
    // The clipboard is written on its own thread; the flash starts once it reports back.
    let deadline = Instant::now() + Duration::from_secs(20);
    let flashing = loop {
        cx.run_until_parked();
        if let Some((_, flags)) = view.update(cx, |v, cx| v.copy_flash_flags(&names, cx)) {
            break flags;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the copy flash"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        flashing,
        [false, true, false],
        "only the copied row flashes"
    );
    assert_eq!(view.update(cx, |v, _| v.notice.text.clone()), None);

    cx.simulate_keystrokes("down ctrl-x");
    wait_shell("cut", || shell.clipboard().is_some_and(|c| c.cut));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.update(cx, |v, cx| v.cut_flags(&names, cx)) == [false, false, true] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the cut marks"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // The column view, in the folder beside them: the parent column lists them, still faded.
    cx.dispatch_action(crate::explorer::ViewColumns);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\m\one"), NavKind::New, cx);
    });
    wait_until(cx, &view, "one", loaded(r"C:\m\one"));
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names().len() == 3
    });
    assert_eq!(view.update(cx, |v, cx| v.parent_column_cut(cx)), ["b.txt"]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn delete_recycles_and_selects_next(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\d");
    fs.insert_dir(
        dir_path,
        vec![file("a.txt", 1), file("b.txt", 1), file("c.txt", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("down down delete");
    wait_until(cx, &view, "next item selected after delete", |v| {
        names(v) == ["a.txt", "c.txt"] && selected_name(v).as_deref() == Some("c.txt")
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\d\b.txt")],
            recycle: true,
        }]
    );
    // Permanent delete always asks; Esc does nothing.
    cx.simulate_keystrokes("shift-delete");
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("recycle.confirm_purge_title"))
        );
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(shell.ops().len(), 1);
    view.update(cx, |v, _| assert_eq!(names(v), ["a.txt", "c.txt"]));
    cx.simulate_keystrokes("shift-delete enter");
    wait_until(cx, &view, "permanent delete", |v| names(v) == ["a.txt"]);
    assert!(matches!(
        shell.ops()[1],
        FileOp::Delete { recycle: false, .. }
    ));
}

/// `C:\several` with eight files, `a.txt` to `h.txt`, whose deletes reach the list.
fn eight_files(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\several");
    let files = ["a", "b", "c", "d", "e", "f", "g", "h"];
    fs.insert_dir(
        dir_path,
        files.iter().map(|n| file(&format!("{n}.txt"), 1)).collect(),
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\several");
    wait_until(cx, &view, "load", loaded(r"C:\several"));
    wait_watcher(&fs, dir_path);
    (view, cx)
}

/// Waits for a delete that leaves the files `left`, then returns what the list selected instead.
fn selected_after_delete(
    cx: &mut VisualTestContext,
    view: &Entity<Explorer>,
    left: &[&str],
) -> Vec<String> {
    wait_until(cx, view, "deleted, another item selected", |v| {
        v.running.count() == 0 && names(v) == left && selected_name(v).is_some()
    });
    view.update(cx, |v, _| selected_names(v))
}

/// #1587: after several items are deleted the one after them is selected, or the last one left
/// when nothing comes after them, wherever in the selection the cursor was.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn deleting_several_selects_the_item_after_them(cx: &mut TestAppContext) {
    let (view, cx) = eight_files(cx);
    // b to d, the cursor on d.
    cx.simulate_keystrokes("home down shift-down shift-down delete");
    let left = ["a.txt", "e.txt", "f.txt", "g.txt", "h.txt"];
    assert_eq!(
        selected_after_delete(cx, &view, &left),
        ["e.txt"],
        "the item after b, c and d"
    );
    // The last two: nothing comes after them.
    cx.simulate_keystrokes("end shift-up delete");
    let left = ["a.txt", "e.txt", "f.txt"];
    assert_eq!(selected_after_delete(cx, &view, &left), ["f.txt"]);
}

/// #1587 in the icon view, where the selection grows sideways.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn deleting_several_icons_selects_the_one_after_them(cx: &mut TestAppContext) {
    let (view, cx) = eight_files(cx);
    cx.dispatch_action(crate::explorer::ViewIcons);
    cx.run_until_parked();
    cx.simulate_keystrokes("home right shift-right shift-right delete");
    let left = ["a.txt", "e.txt", "f.txt", "g.txt", "h.txt"];
    assert_eq!(
        selected_after_delete(cx, &view, &left),
        ["e.txt"],
        "the item after b, c and d"
    );
}

/// #1587 in a grouped list, with the deleted items in several groups. An item in a collapsed
/// group is never the one selected: it can't be seen, and the next Delete would take it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn deleting_several_in_a_grouped_list_selects_the_item_after_them(cx: &mut TestAppContext) {
    let (view, cx) = eight_files(cx);
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::GroupBy(None));
    wait_until(cx, &view, "a group for each letter", |v| {
        v.groups().is_some_and(|g| g.rows.len() == 16)
    });
    cx.simulate_keystrokes("home down shift-down shift-down delete");
    let left = ["a.txt", "e.txt", "f.txt", "g.txt", "h.txt"];
    assert_eq!(
        selected_after_delete(cx, &view, &left),
        ["e.txt"],
        "the item after b, c and d"
    );

    // E and F go while G is collapsed: H is the next one on screen.
    view.update(cx, |v, cx| {
        v.toggle_group(&gpui::SharedString::from("G"), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-down delete");
    let left = ["a.txt", "g.txt", "h.txt"];
    assert_eq!(selected_after_delete(cx, &view, &left), ["h.txt"]);
}

/// A delete where one item is open in another program: the rest go, the toast names the file and
/// the program, only what went can be undone, and Retry (toast and operation center) tries just
/// the failed item again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn failed_delete_names_the_program_and_retries_only_what_failed(cx: &mut TestAppContext) {
    use crate::shell::{Holder, PutBack, Undo};
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\fd");
    fs.insert_dir(
        dir_path,
        vec![file("a.txt", 1), file("c.txt", 1), file("locked.docx", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let locked = PathBuf::from(r"C:\fd\locked.docx");
    shell.fail_delete.lock().push((
        locked.clone(),
        FailReason::InUse,
        vec![Holder {
            app: "Microsoft Word".into(),
            pid: 4242,
        }],
    ));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\fd");
    wait_until(cx, &view, "load", loaded(r"C:\fd"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "partial delete", |v| {
        v.running.count() == 0 && v.error.is_some() && names(v) == ["locked.docx"]
    });
    let retry = FileOp::Delete {
        paths: vec![locked],
        recycle: true,
    };
    view.update(cx, |v, _| {
        let error = v.error.clone().unwrap();
        let reason = t!(
            "fail.in_use_by",
            name = "locked.docx",
            apps = t!("fail.app_pid", app = "Microsoft Word", pid = 4242)
        );
        assert!(error.contains(&*reason), "{error}");
        assert!(error.contains(&*t!("fail.hint_close")), "{error}");
        assert_eq!(
            v.error_action,
            Some(crate::explorer::ErrorAction::RetryOp(Box::new(
                retry.clone()
            )))
        );
        // The failed item stays selected, so it can be acted on again.
        assert_eq!(selected_names(v), ["locked.docx"]);
    });
    let job = cx.update(|_, cx| {
        let job = crate::op_center::OpCenter::jobs(cx).last().unwrap();
        (
            matches!(job.state, crate::op_center::JobState::Failed(_)),
            job.retry.clone(),
            job.undo.is_some(),
        )
    });
    assert_eq!(
        job,
        (true, Some(retry.clone()), true),
        "failed, retry, undo"
    );

    // Closed in Word: Retry deletes it.
    shell.fail_delete.lock().clear();
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_error_action(window, cx)));
    wait_until(cx, &view, "retried", |v| {
        v.running.count() == 0 && names(v).is_empty()
    });
    assert_eq!(shell.ops().last(), Some(&retry));
    view.update(cx, |v, _| {
        assert_eq!(v.error, None);
        assert_eq!(v.notice.text.as_deref(), Some(&*tn!("notice.recycled", 1)));
    });

    // Undo goes back one step at a time: the retried file, then exactly the two that went the
    // first time (not the one that failed).
    cx.simulate_keystrokes("ctrl-z");
    wait_until(cx, &view, "undo retry", |_| shell.undone.lock().len() == 1);
    cx.simulate_keystrokes("ctrl-z");
    wait_until(cx, &view, "undo first", |_| shell.undone.lock().len() == 2);
    let put_back = |name: &str| PutBack {
        now: format!(r"C:\$Recycle.Bin\{name}"),
        parent: PathBuf::from(r"C:\fd"),
        name: name.into(),
    };
    assert_eq!(
        *shell.undone.lock(),
        [
            Undo::PutBack(vec![put_back("locked.docx")]),
            Undo::PutBack(vec![put_back("a.txt"), put_back("c.txt")]),
        ]
    );
}

/// While a confirmation is open, nothing behind it can be clicked: a click on another file
/// neither selects it nor closes the dialog's question about the first one (#368).
#[gpui::test]
fn a_confirmation_blocks_the_list_behind_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\cv", vec![file("a.txt", 1), file("b.txt", 1)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\cv");
    wait_until(cx, &view, "load", loaded(r"C:\cv"));
    cx.run_until_parked();
    let b = cx.debug_bounds("name:b.txt").expect("b.txt is drawn");
    cx.simulate_keystrokes("home shift-delete");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.confirm_title().is_some()), "asks");
    // A click outside the dialog cancels it, and that is all it does.
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert!(v.confirm_title().is_none(), "cancelled");
        assert_eq!(selected_names(v), ["a.txt"], "the list behind never saw it");
    });
}

/// Items on a drive without a Recycle Bin are never deleted silently: Arke asks like a
/// permanent delete and says why. (Items on other drives still go to the Recycle Bin; see
/// `split_by_recycle_bin` in `explorer/ops.rs`.)
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn deleting_where_there_is_no_recycle_bin_asks_first(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\nb");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.no_bin.lock().push(PathBuf::from(r"C:\"));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\nb");
    wait_until(cx, &view, "load", loaded(r"C:\nb"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-a delete");
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "nothing happens before confirming");
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("recycle.confirm_purge_title"))
        );
        let body = v.confirm_body().unwrap();
        assert!(
            body.contains(&*t!("confirm.no_bin_many", count = "2")),
            "{body}"
        );
        assert!(!body.contains(&*tn!("confirm.no_bin_others", 1)), "{body}");
    });
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "both deleted", |v| {
        v.running.count() == 0 && names(v).is_empty()
    });
    let mut ops = shell.ops();
    for op in &mut ops {
        if let FileOp::Delete { paths, .. } = op {
            paths.sort();
        }
    }
    assert_eq!(
        ops,
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\nb\a.txt"), PathBuf::from(r"C:\nb\b.txt"),],
            recycle: false,
        }]
    );
}

/// The subfolder search doesn't watch for changes: a hit deleted from the results leaves them
/// at once and stays out while the query is refined.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn deleting_a_search_hit_removes_it_from_the_results(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\sr", vec![dir("docs"), file("report_a.txt", 1)]);
    fs.insert_dir(r"C:\sr\docs", vec![file("report_b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\sr");
    wait_until(cx, &view, "load", loaded(r"C:\sr"));

    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 2);
    let first = view.update(cx, |v, _| final_hits(v)[0].clone());
    cx.simulate_keystrokes("down");
    cx.dispatch_action(DeleteFiles);
    wait_until(cx, &view, "hit removed", |v| {
        v.running.count() == 0 && final_hits(v).len() == 1
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![Path::new(r"C:\sr").join(&first)],
            recycle: true,
        }]
    );
    let left = view.update(cx, |v, _| final_hits(v));
    assert!(!left.contains(&first), "{left:?}");
    // Refining the query reuses the walk; the deleted hit doesn't come back.
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("_");
    wait_until(cx, &view, "requery", |v| final_hits(v).len() == 1);
    assert_eq!(view.update(cx, |v, _| final_hits(v)), left);
}

#[gpui::test]
fn ctrl_z_undoes_the_last_file_op_but_not_in_text_boxes(cx: &mut TestAppContext) {
    use crate::shell::{PutBack, Undo};
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\u");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\u");
    wait_until(cx, &view, "load", loaded(r"C:\u"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("down down delete");
    wait_until(cx, &view, "delete", |v| {
        names(v) == ["a.txt"] && v.running.count() == 0
    });

    // Ctrl+Z in the filter box belongs to the input and doesn't undo file operations.
    cx.simulate_keystrokes("ctrl-f ctrl-z");
    cx.run_until_parked();
    assert!(shell.undone.lock().is_empty());

    cx.simulate_keystrokes("escape ctrl-z");
    wait_until(cx, &view, "undo", |v| {
        v.running.count() == 0 && !shell.undone.lock().is_empty()
    });
    assert_eq!(
        *shell.undone.lock(),
        [Undo::PutBack(vec![PutBack {
            now: r"C:\$Recycle.Bin\b.txt".into(),
            parent: PathBuf::from(r"C:\u"),
            name: "b.txt".into(),
        }])]
    );
    // A finished undo says nothing: it is in the operation center.
    view.update(cx, |v, _| assert_eq!(v.notice.text, None));
    // Undo is listed in the progress center too.
    let undo = t!("op.undo");
    let jobs = finished_jobs(cx);
    assert!(
        jobs.iter()
            .any(|(title, done)| title.contains(&*undo) && title.contains("b.txt") && *done),
        "{jobs:?}"
    );

    // Nothing left to undo.
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(shell.undone.lock().len(), 1);
    view.update(cx, |v, _| {
        assert_eq!(v.notice.text.as_deref(), Some(&*t!("undo.nothing")));
    });
}

/// Recycling says where the items went, with an Undo that undoes exactly that operation even
/// after something newer happened. The progress center says the same and offers Undo too.
#[gpui::test]
fn recycling_offers_undo_on_the_notice_and_in_the_progress_center(cx: &mut TestAppContext) {
    use crate::shell::{PutBack, Undo};
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\rb");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\rb");
    wait_until(cx, &view, "load", loaded(r"C:\rb"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("down down delete");
    wait_until(cx, &view, "recycle", |v| {
        names(v) == ["a.txt"] && v.running.count() == 0 && v.notice.text.is_some()
    });
    let undo_id = view.update(cx, |v, _| {
        assert_eq!(v.notice.text.as_deref(), Some(&*tn!("notice.recycled", 1)));
        let (text, id) = v.notice.undo.clone().expect("the notice offers Undo");
        assert_eq!(Some(text), v.notice.text.clone());
        id
    });
    // Listed as moved to the Recycle Bin, not deleted, with the same undo.
    let job = cx.update(|_, cx| {
        crate::op_center::OpCenter::jobs(cx)
            .iter()
            .map(|j| (j.title(), j.undo))
            .next_back()
            .unwrap()
    });
    assert_eq!(
        job,
        (
            t!("ops.recycle_one", name = "b.txt").into_owned(),
            Some(undo_id)
        )
    );

    // Something newer happens: the notice's Undo still puts back the recycled file.
    cx.simulate_keystrokes("f2");
    cx.simulate_input("c");
    cx.simulate_keystrokes("enter");
    wait_shell("rename", || shell.ops().len() == 2);
    wait_until(cx, &view, "rename recorded", |v| v.running.count() == 0);
    view.update(cx, |v, cx| v.undo_op(undo_id, cx));
    wait_until(cx, &view, "undo", |v| {
        v.running.count() == 0 && v.notice.text.as_deref() != Some(&*tn!("notice.recycled", 1))
    });
    assert_eq!(
        *shell.undone.lock(),
        [Undo::PutBack(vec![PutBack {
            now: r"C:\$Recycle.Bin\b.txt".into(),
            parent: PathBuf::from(r"C:\rb"),
            name: "b.txt".into(),
        }])]
    );
    // Undone: no longer offered, and Ctrl+Z now undoes the rename.
    assert!(!cx.update(|_, cx| crate::explorer::UndoHistory::has(cx, undo_id)));
    assert_eq!(
        cx.update(|_, cx| crate::explorer::UndoHistory::last(cx).map(|e| e.verb)),
        Some("op.rename")
    );
}

/// Ctrl+D recycles like Delete, as in File Explorer.
#[gpui::test]
fn ctrl_d_recycles_like_delete(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\k");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    wait_watcher(&fs, dir_path);
    cx.simulate_keystrokes("down ctrl-d");
    wait_until(cx, &view, "recycled", |v| names(v) == ["b.txt"]);
}

#[gpui::test]
fn asks_before_recycling_and_before_changing_extensions(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\k");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("report.docx", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    wait_watcher(&fs, dir_path);

    // Default: recycling doesn't ask.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.confirm_recycle = true, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down delete");
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("confirm.recycle_title"))
        );
    });
    assert!(shell.ops().is_empty(), "nothing deleted before confirming");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "deleted after confirming", |v| {
        names(v) == ["report.docx"]
    });
    assert!(view.update(cx, |v, _| v.confirm_title().is_none()));

    // Changing the extension asks first; Esc keeps it.
    // F2 selects only the stem; select all before typing to change the extension.
    cx.simulate_keystrokes("home f2 ctrl-a");
    cx.simulate_input("report.pdf");
    cx.simulate_keystrokes("enter");
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("confirm.ext_title"))
        );
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(shell.ops().len(), 1, "cancelled: nothing renamed");
    // Changing only the stem doesn't ask.
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input("new-report.docx");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.confirm_title().is_none()));
    // The rename is sent from a background thread; wait for it to be recorded.
    wait_shell("rename", || {
        shell.ops().last().is_some_and(
            |op| matches!(op, FileOp::Rename { new_name, .. } if new_name == "new-report.docx"),
        )
    });
}

/// Sidebar disk capacity is refreshed after file operations. Network drives are skipped.
#[gpui::test]
fn disk_space_updates_after_file_operations(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.extra_places.lock().extend([
        Place {
            label: "Local Disk (C:)".into(),
            path: PathBuf::from(r"C:\"),
            kind: PlaceKind::Drive {
                remote: false,
                space: Some((10, 100)),
            },
        },
        Place {
            label: "Network Drive (X:)".into(),
            path: PathBuf::from(r"X:\"),
            kind: PlaceKind::Drive {
                remote: true,
                space: None,
            },
        },
    ]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\d")(v) && v.places.len() > 2
    });
    shell.disk_free.lock().extend([
        (PathBuf::from(r"C:\"), (60, 100)),
        (PathBuf::from(r"X:\"), (1, 2)),
    ]);
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::NewFolder);
    let space = |v: &Explorer, root: &str| {
        v.places
            .iter()
            .find(|p| p.path == Path::new(root))
            .map(|p| p.kind)
    };
    wait_until(cx, &view, "disk space updated", |v| {
        space(v, r"C:\")
            == Some(PlaceKind::Drive {
                remote: false,
                space: Some((60, 100)),
            })
    });
    // A network drive is asked on a thread of its own, which a slow server can't hold up (#1082).
    wait_until(cx, &view, "network drive's space", |v| {
        space(v, r"X:\")
            == Some(PlaceKind::Drive {
                remote: true,
                space: Some((1, 2)),
            })
    });
}

/// Extraction writes to a real disk, so the FakeFs folder here is a real temp folder under %TEMP%.
#[gpui::test]
fn extract_zip_from_context_menu(cx: &mut TestAppContext) {
    use std::io::Write as _;
    let tmp_dir = tempfile::tempdir().unwrap();
    let sandbox = tmp_dir.path().to_path_buf();
    let zip_path = sandbox.join("album.zip");
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("2026/photo.txt", opts).unwrap();
        zip.write_all(b"one").unwrap();
        zip.start_file("readme.txt", opts).unwrap();
        zip.write_all(b"two").unwrap();
        zip.finish().unwrap();
    }
    let fs = FakeFs::new();
    let dir_str = sandbox.to_string_lossy().into_owned();
    fs.insert_dir(&sandbox, vec![file("album.zip", 100)]);
    let (view, cx) = setup(cx, fs, Arc::default(), &dir_str);
    let sb = sandbox.clone();
    wait_until(cx, &view, "load", move |v| {
        v.current_path() == Some(sb.as_path()) && v.model.as_ref().is_some_and(|m| m.complete)
    });

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::ExtractToFolder);
    wait_until(cx, &view, "extract done", |v| {
        v.archives.jobs.is_empty() && v.selection.contains("album")
    });
    // A clean extraction says nothing; it is in the operation center.
    assert_eq!(view.update(cx, |v, _| v.notice.text.clone()), None);
    // The progress center has a finished extraction.
    let jobs = finished_jobs(cx);
    assert!(
        jobs.iter()
            .any(|(title, done)| title.contains(&*t!("op.extract"))
                && title.contains("album.zip")
                && *done),
        "{jobs:?}"
    );
    assert_eq!(
        std::fs::read_to_string(sandbox.join("album").join("2026").join("photo.txt")).unwrap(),
        "one"
    );
    assert!(
        view.update(cx, |v, _| v.selection.contains("album")),
        "extracted folder should be selected"
    );

    // Extract here again: all files already exist and are skipped, not overwritten.
    std::fs::write(sandbox.join("readme.txt"), "user").unwrap();
    let skipped = before_mark(&t!("extract.skipped_existing_other", count = MARK));
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::ExtractHere);
    wait_until(cx, &view, "extract here", |v| {
        v.archives.jobs.is_empty()
            && v.notice
                .text
                .as_deref()
                .is_some_and(|n| n.contains(skipped.as_str()))
    });
    assert_eq!(
        std::fs::read_to_string(sandbox.join("readme.txt")).unwrap(),
        "user"
    );
}

/// Extracting into the folder itself asks about the names taken there, as a copy does (#1818):
/// what is free comes out, and only the files whose names are taken are asked about and moved in
/// as the dialog was answered, from a folder of Arke's own that goes afterwards.
#[gpui::test]
fn extract_here_asks_about_names_taken(cx: &mut TestAppContext) {
    use std::io::Write as _;
    let tmp_dir = tempfile::tempdir().unwrap();
    let sandbox = tmp_dir.path().to_path_buf();
    {
        let file = std::fs::File::create(sandbox.join("notes.zip")).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, body) in [("readme.txt", "new"), ("docs/other.txt", "other")] {
            zip.start_file(name, opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }
    std::fs::write(sandbox.join("readme.txt"), "user").unwrap();
    // Another computer's Arke may be at work in the same folder on the network.
    let other_computers =
        sandbox.join(format!(".arke-extract-00000000000000aa-{}-0", u32::MAX - 3));
    std::fs::create_dir(&other_computers).unwrap();
    std::fs::write(other_computers.join("readme.txt"), "half").unwrap();
    let shell = Arc::new(FakeShell::default());
    let services = Services {
        fs: Arc::new(arke_core::RealFs),
        shell: Arc::clone(&shell) as Arc<dyn Shell>,
        remotes: crate::remote_shell::test_remotes(),
    };
    let shown = sandbox.to_string_lossy().into_owned();
    let (ws, cx) = setup_workspace_services(cx, services, sandbox.clone());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&shown));

    let zip_row = view.update(cx, |v, _| {
        view_names(v).iter().position(|n| n == "notes.zip")
    });
    right_click(&view, cx, zip_row);
    run_command(&view, cx, MenuCommand::ExtractHere);
    wait_until(cx, &view, "asks about readme.txt alone", |v| {
        v.conflict_rows()
            .is_some_and(|rows| rows.len() == 1 && rows[0].0 == "readme.txt")
    });
    // What was free is out already.
    assert_eq!(
        std::fs::read_to_string(sandbox.join("docs").join("other.txt")).unwrap(),
        "other"
    );
    // Replace.
    cx.simulate_keystrokes("2 enter");
    wait_until_ticking(cx, &view, "extracted", |v| v.archives.jobs.is_empty());
    let settled = shell.settled.lock().clone();
    let [moved] = settled.as_slice() else {
        panic!("one move: {settled:?}");
    };
    let FileOp::Move { sources, dest } = &moved.op else {
        panic!("a move: {moved:?}");
    };
    assert_eq!(dest, &sandbox);
    assert_eq!(sources.len(), 1, "{sources:?}");
    assert_eq!(sources[0].file_name().unwrap(), "readme.txt");
    assert_eq!(moved.replaced.len(), 1, "the user chose to replace it");
    // The folder it came from is gone, with what the fake shell didn't move; the other computer's
    // isn't touched.
    let left: Vec<PathBuf> = std::fs::read_dir(&sandbox)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".arke-extract"))
        .collect();
    assert_eq!(left, std::slice::from_ref(&other_computers));
    assert!(other_computers.join("readme.txt").exists());
}

/// An archive that is one folder named like itself doesn't end up as `album\album\` (#450).
#[gpui::test]
fn extract_single_top_level_folder_is_not_wrapped_again(cx: &mut TestAppContext) {
    use std::io::Write as _;
    let tmp_dir = tempfile::tempdir().unwrap();
    let sandbox = tmp_dir.path().to_path_buf();
    let zip_path = sandbox.join("album.zip");
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("album/photo.txt", opts).unwrap();
        zip.write_all(b"one").unwrap();
        zip.finish().unwrap();
    }
    let fs = FakeFs::new();
    let dir_str = sandbox.to_string_lossy().into_owned();
    fs.insert_dir(&sandbox, vec![file("album.zip", 100)]);
    let (view, cx) = setup(cx, fs, Arc::default(), &dir_str);
    let sb = sandbox.clone();
    wait_until(cx, &view, "load", move |v| {
        v.current_path() == Some(sb.as_path()) && v.model.as_ref().is_some_and(|m| m.complete)
    });
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::ExtractToFolder);
    wait_until(cx, &view, "extract done", |v| {
        v.archives.jobs.is_empty() && v.selection.contains("album")
    });
    assert_eq!(
        std::fs::read_to_string(sandbox.join("album").join("photo.txt")).unwrap(),
        "one"
    );
    assert!(!sandbox.join("album").join("album").exists());
}

#[test]
#[cfg_attr(not(windows), ignore = "Windows shortcuts")]
fn shortcut_names_follow_windows_and_never_overwrite() {
    let label = |name: &str| format!("{name} - Shortcut");
    let first = crate::shell::shortcut_path_named(
        Path::new(r"C:\x\notes.txt"),
        Path::new(r"C:\d"),
        label,
        |_| false,
    );
    assert_eq!(first, PathBuf::from(r"C:\d\notes.txt - Shortcut.lnk"));
    let second = crate::shell::shortcut_path_named(
        Path::new(r"C:\x\notes.txt"),
        Path::new(r"C:\d"),
        label,
        |p| p == first,
    );
    assert!(second.to_string_lossy().ends_with(" (2).lnk"), "{second:?}");
    let drive =
        crate::shell::shortcut_path_named(Path::new(r"D:\"), Path::new(r"C:\d"), label, |_| false);
    assert!(
        drive
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("D "),
        "{drive:?}"
    );
}

/// File Explorer's settings name shortcuts (#2736): no suffix, or a template of one's own.
#[test]
fn shortcut_names_follow_explorers_settings() {
    let usual = |name: &str| format!("{name} - Shortcut");
    let label = |link: Option<&[u8]>, template: Option<&str>| {
        crate::shell::shortcut_label("notes.txt", link, template, usual)
    };
    assert_eq!(label(None, None), "notes.txt - Shortcut");
    // Explorer's own count of the shortcuts made, not the setting turned off.
    assert_eq!(label(Some(&[0x1e, 0, 0, 0]), None), "notes.txt - Shortcut");
    assert_eq!(label(Some(&[0, 0, 0, 0]), None), "notes.txt");
    assert_eq!(label(None, Some("\"%s.lnk\"")), "notes.txt");
    assert_eq!(
        label(Some(&[0, 0, 0, 0]), Some("Link to %s.LNK")),
        "Link to notes.txt"
    );
    for unusable in ["", "%s", "shortcut.lnk", r"a\%s.lnk", "%s %d.lnk"] {
        assert_eq!(
            label(None, Some(unusable)),
            "notes.txt - Shortcut",
            "{unusable:?}"
        );
    }
}

/// "Move to new folder": creates a uniquely named folder, moves the selection into it, then starts
/// renaming it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn move_selection_into_a_new_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\m");
    let new_folder = t!("ops.new_folder_name").into_owned();
    let second = format!("{new_folder} (2)");
    fs.insert_dir(
        dir_path,
        vec![dir(&new_folder), file("a.txt", 1), file("b.txt", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    wait_watcher(&fs, dir_path);
    // New folder, a.txt, b.txt: select a and b.
    cx.simulate_keystrokes("down down shift-down");
    right_click(&view, cx, Some(2));
    run_command(&view, cx, MenuCommand::MoveToNewFolder);
    wait_until(cx, &view, "new folder appears in rename mode", |v| {
        v.renaming
            .as_ref()
            .is_some_and(|r| &*r.name == second.as_str())
    });
    assert_eq!(
        shell.ops(),
        [
            FileOp::NewFolder {
                parent: PathBuf::from(r"C:\m"),
                name: second.clone(),
            },
            FileOp::Move {
                sources: vec![PathBuf::from(r"C:\m\a.txt"), PathBuf::from(r"C:\m\b.txt")],
                dest: dir_path.join(&second),
            },
        ]
    );
}

/// Ctrl+Y and Ctrl+Shift+Z redo what Ctrl+Z undid, the progress center offers Redo on the undo,
/// and a new operation clears what could be redone.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_y_redoes_the_last_undo_until_something_new_happens(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\redo");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\redo");
    wait_until(cx, &view, "load", loaded(r"C:\redo"));
    wait_watcher(&fs, dir_path);
    let recycle_b = FileOp::Delete {
        paths: vec![PathBuf::from(r"C:\redo\b.txt")],
        recycle: true,
    };

    // Nothing undone yet: nothing to redo.
    cx.simulate_keystrokes("ctrl-y");
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert_eq!(v.notice.text.as_deref(), Some(&*t!("redo.nothing")));
    });

    cx.simulate_keystrokes("down down delete");
    wait_until(cx, &view, "recycle", |v| {
        v.running.count() == 0 && names(v) == ["a.txt"]
    });
    cx.simulate_keystrokes("ctrl-z");
    wait_shell("undo", || shell.undone.lock().len() == 1);
    wait_until(cx, &view, "undo done", |v| v.running.count() == 0);
    // The finished undo offers Redo in the progress center.
    let redo_offered = cx.update(|_, cx| {
        crate::op_center::OpCenter::jobs(cx)
            .last()
            .and_then(|j| j.redo)
            .is_some_and(|id| crate::explorer::RedoStack::has(cx, id))
    });
    assert!(redo_offered);

    // Ctrl+Y recycles b.txt again (only what the original operation did).
    cx.simulate_keystrokes("ctrl-y");
    wait_shell("redo", || shell.ops().len() == 2);
    wait_until(cx, &view, "redo done", |v| v.running.count() == 0);
    assert_eq!(shell.ops(), [recycle_b.clone(), recycle_b]);
    // A finished redo says nothing: it is in the operation center.
    view.update(cx, |v, _| assert_eq!(v.notice.text, None));
    // The redo is itself undoable, and Ctrl+Shift+Z redoes again after that.
    cx.simulate_keystrokes("ctrl-z");
    wait_shell("second undo", || shell.undone.lock().len() == 2);
    wait_until(cx, &view, "second undo done", |v| v.running.count() == 0);
    cx.simulate_keystrokes("ctrl-shift-z");
    wait_shell("second redo", || shell.ops().len() == 3);
    wait_until(cx, &view, "second redo done", |v| v.running.count() == 0);

    // Undo once more, then do something new: the redo is gone.
    cx.simulate_keystrokes("ctrl-z");
    wait_shell("third undo", || shell.undone.lock().len() == 3);
    wait_until(cx, &view, "third undo done", |v| v.running.count() == 0);
    assert!(cx.update(|_, cx| crate::explorer::RedoStack::last(cx).is_some()));
    cx.simulate_keystrokes("ctrl-shift-n");
    wait_shell("new file", || shell.ops().len() == 4);
    wait_until(cx, &view, "new file done", |v| v.running.count() == 0);
    assert!(cx.update(|_, cx| crate::explorer::RedoStack::last(cx).is_none()));
}

/// A rename undone and redone renames again; a cancelled move redoes only what it reached.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn redo_replays_what_the_operation_actually_did() {
    use crate::shell::{PutBack, Undo, redo_of};
    let rename = FileOp::Rename {
        path: PathBuf::from(r"C:\a\old.txt"),
        new_name: "new.txt".into(),
    };
    let undo = Undo::PutBack(vec![PutBack {
        now: r"C:\a\new.txt".into(),
        parent: PathBuf::from(r"C:\a"),
        name: "old.txt".into(),
    }]);
    assert_eq!(redo_of(&rename, &undo), Some(rename.clone()));

    let moved = FileOp::Move {
        sources: vec![PathBuf::from(r"C:\a\1"), PathBuf::from(r"C:\a\2")],
        dest: PathBuf::from(r"D:\b"),
    };
    let reached_one = Undo::PutBack(vec![PutBack {
        now: r"D:\b\1".into(),
        parent: PathBuf::from(r"C:\a"),
        name: "1".into(),
    }]);
    assert_eq!(
        redo_of(&moved, &reached_one),
        Some(FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a\1")],
            dest: PathBuf::from(r"D:\b"),
        })
    );
    // Folder 2 was merged into a folder of its name: its items went into that one, so it is
    // moved again as a folder, not its items one by one into D:\b.
    let merged = Undo::PutBack(
        [("x", r"C:\a\2"), ("y", r"C:\a\2\in")]
            .map(|(name, parent)| PutBack {
                now: Path::new(&parent.replace(r"C:\a", r"D:\b"))
                    .join(name)
                    .to_string_lossy()
                    .into_owned(),
                parent: PathBuf::from(parent),
                name: name.into(),
            })
            .into(),
    );
    assert_eq!(
        redo_of(&moved, &merged),
        Some(FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a\2")],
            dest: PathBuf::from(r"D:\b"),
        })
    );
    let purge = FileOp::Delete {
        paths: vec![PathBuf::from(r"C:\a\1")],
        recycle: false,
    };
    assert_eq!(
        redo_of(&purge, &reached_one),
        None,
        "permanent deletes can't be redone"
    );

    let copy = FileOp::Copy {
        sources: vec![PathBuf::from(r"C:\a\x"), PathBuf::from(r"C:\a\y")],
        dest: PathBuf::from(r"E:\"),
    };
    let copied_x = Undo::Remove(vec![PathBuf::from(r"E:\x")]);
    assert_eq!(
        redo_of(&copy, &copied_x),
        Some(FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\a\x")],
            dest: PathBuf::from(r"E:\"),
        })
    );
}

/// Recycling 20,000 files, then copying them: what redoes each is worked out at once when it ends,
/// on the UI thread. It once compared every item with every other one, and held the UI thread for
/// 8 s at the end of such a recycle (an ARM PC, 12-18).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn redoing_20000_items_is_worked_out_at_once() {
    use crate::shell::{PutBack, Undo, redo_of};
    const COUNT: usize = 20_000;
    let name = |i: usize| format!("note {i:05}.txt");
    let paths: Vec<PathBuf> = (0..COUNT)
        .map(|i| PathBuf::from(r"C:\a").join(name(i)))
        .collect();
    let recycle = FileOp::Delete {
        paths: paths.clone(),
        recycle: true,
    };
    // The last one wasn't reached (cancelled).
    let put_back = Undo::PutBack(
        (0..COUNT - 1)
            .map(|i| PutBack {
                now: format!(r"C:\$Recycle.Bin\S-1\$R{i:06}.txt"),
                parent: PathBuf::from(r"C:\a"),
                name: name(i),
            })
            .collect(),
    );
    let copy = FileOp::Copy {
        sources: paths.clone(),
        dest: PathBuf::from(r"D:\b"),
    };
    let made = Undo::Remove(
        (0..COUNT - 1)
            .map(|i| PathBuf::from(r"D:\b").join(name(i)))
            .collect(),
    );
    let started = Instant::now();
    let redo_recycle = redo_of(&recycle, &put_back);
    let redo_copy = redo_of(&copy, &made);
    let took = started.elapsed();
    let reached = paths[..COUNT - 1].to_vec();
    assert_eq!(
        redo_recycle,
        Some(FileOp::Delete {
            paths: reached.clone(),
            recycle: true,
        })
    );
    assert_eq!(
        redo_copy,
        Some(FileOp::Copy {
            sources: reached,
            dest: PathBuf::from(r"D:\b"),
        })
    );
    assert!(took < Duration::from_secs(1), "took {took:?}");
}

/// A WSL folder sends no change notifications (#804): Arke's own delete, rename and new folder
/// still show at once, because the list is read again when the operation finishes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn operations_in_a_wsl_folder_update_the_list_without_events(cx: &mut TestAppContext) {
    let wsl = r"\\wsl.localhost\Ubuntu\home";
    let fs = FakeFs::new();
    fs.insert_dir(wsl, vec![dir("old"), dir("gone"), file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    {
        // Changes the folder but sends no watch event, like the 9P share.
        let fs = Arc::clone(&fs);
        *shell.on_op.lock() = Some(Box::new(move |op| {
            let parent = Path::new(wsl);
            match op {
                FileOp::Delete { paths, .. } => {
                    for p in paths {
                        fs.remove(parent, p.file_name().unwrap().to_str().unwrap());
                    }
                }
                FileOp::Rename { path, new_name } => {
                    fs.remove(parent, path.file_name().unwrap().to_str().unwrap());
                    fs.add_entry(
                        parent,
                        Entry::new(new_name.as_str(), EntryKind::Dir, 0, None, 0),
                    );
                }
                FileOp::NewFolder { name, .. } => fs.add_entry(
                    parent,
                    Entry::new(name.as_str(), EntryKind::Dir, 0, None, 0),
                ),
                _ => {}
            }
        }));
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), wsl);
    wait_until(cx, &view, "load", loaded(wsl));

    view.update(cx, |v, cx| {
        v.run_op(
            FileOp::Delete {
                paths: vec![PathBuf::from(format!(r"{wsl}\gone"))],
                recycle: false,
            },
            crate::explorer::ops::OpFollowUp::default(),
            cx,
        );
    });
    wait_until(cx, &view, "permanent delete shows", |v| {
        !names(v).contains(&"gone".to_string())
    });

    view.update(cx, |v, cx| {
        v.run_op(
            FileOp::Rename {
                path: PathBuf::from(format!(r"{wsl}\old")),
                new_name: "new".into(),
            },
            crate::explorer::ops::OpFollowUp::default(),
            cx,
        );
    });
    wait_until(cx, &view, "rename shows", |v| {
        let n = names(v);
        n.contains(&"new".to_string()) && !n.contains(&"old".to_string())
    });

    view.update(cx, |v, cx| {
        v.run_op(
            FileOp::NewFolder {
                parent: PathBuf::from(wsl),
                name: "fresh".into(),
            },
            crate::explorer::ops::OpFollowUp::default(),
            cx,
        );
    });
    wait_until(cx, &view, "new folder shows", |v| {
        names(v).contains(&"fresh".to_string())
    });
}

/// Where change notifications work, a finished operation does not read the folder again: the
/// watcher shows the result (no extra work on local disks).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn operations_in_a_local_folder_do_not_relist(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let here = Path::new(r"C:\w");
    fs.insert_dir(here, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    wait_watcher(&fs, here);
    let reads = fs.read_dir_calls();

    view.update(cx, |v, cx| {
        v.run_op(
            FileOp::Delete {
                paths: vec![PathBuf::from(r"C:\w\b.txt")],
                recycle: false,
            },
            crate::explorer::ops::OpFollowUp::default(),
            cx,
        );
    });
    wait_until(cx, &view, "delete shows", |v| names(v) == ["a.txt"]);
    assert_eq!(fs.read_dir_calls(), reads, "the watcher did it, no relist");
}
