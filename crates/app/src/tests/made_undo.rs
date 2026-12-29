// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for Ctrl+Z after making shortcuts, "Move to new folder" and restoring from the
//! Recycle Bin. The folders are real ones under %TEMP%: undoing looks at what is there.

use super::*;
use crate::explorer::UndoHistory;
use crate::explorer::ops::OpFollowUp;
use crate::shell::{PutBack, RecycledItem, Undo};

/// The operation before, which Ctrl+Z must not reach in place of the one it is pressed for.
fn older() -> Undo {
    Undo::Remove(vec![PathBuf::from("older")])
}

/// A real, empty folder shown in a view whose list says it holds `names`, after another
/// operation that can be undone.
fn open<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
    names: &[&str],
) -> (
    tempfile::TempDir,
    Entity<Explorer>,
    &'a mut VisualTestContext,
) {
    let dir = tempfile::Builder::new()
        .prefix("arke-made-undo-")
        .tempdir()
        .unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(dir.path(), names.iter().map(|n| file(n, 1)).collect());
    let shown = dir.path().to_string_lossy().into_owned();
    let (view, cx) = setup(cx, fs, Arc::clone(shell), &shown);
    wait_until(cx, &view, "load", loaded(&shown));
    cx.update(|_, cx| UndoHistory::push(cx, "op.copy", older(), None, true));
    (dir, view, cx)
}

/// Presses `keys` and waits until nothing runs.
fn press(cx: &mut VisualTestContext, view: &Entity<Explorer>, keys: &str) {
    cx.simulate_keystrokes(keys);
    wait_until(cx, view, keys, |v| v.running.count() == 0);
}

/// The shortcuts made go, whatever the system named them.
#[gpui::test]
fn made_shortcuts_are_undone(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (dir, view, cx) = open(cx, &shell, &["a.txt"]);
    let sources = vec![dir.path().join("a.txt"), dir.path().join("b.txt")];
    let dest = dir.path().to_path_buf();
    view.update(cx, |v, cx| v.create_shortcuts(sources, dest, cx));
    wait_screen(cx, "the shortcuts are what Ctrl+Z undoes", |cx| {
        cx.update(|_, cx| UndoHistory::last(cx).is_some_and(|e| e.undo != older()))
    });
    press(cx, &view, "ctrl-z");
    let made = ["a.txt - Shortcut.lnk", "b.txt - Shortcut.lnk"].map(|n| dir.path().join(n));
    assert_eq!(*shell.undone.lock(), [Undo::Remove(made.to_vec())]);
}

/// The items go back and the folder made for them goes, unless something else was put in it;
/// redone, it is there again.
#[gpui::test]
fn move_to_new_folder_is_undone_whole(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.on_op.lock() = Some(Box::new(|op| {
        if let FileOp::NewFolder { parent, name } = op {
            std::fs::create_dir(parent.join(name)).unwrap();
        }
    }));
    let (dir, view, cx) = open(cx, &shell, &["a.txt"]);
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::MoveToNewFolder);
    wait_until(cx, &view, "moved", |v| v.running.count() == 0);
    let folder = dir.path().join(&*t!("ops.new_folder_name"));
    assert!(folder.is_dir());

    press(cx, &view, "ctrl-z");
    let back = Undo::PutBack(vec![PutBack {
        now: folder.join("a.txt").to_string_lossy().into_owned(),
        parent: dir.path().to_path_buf(),
        name: "a.txt".into(),
    }]);
    assert_eq!(*shell.undone.lock(), [back]);
    assert!(!folder.exists(), "made for the move, and empty again");

    press(cx, &view, "ctrl-y");
    assert!(folder.is_dir(), "moved into it again");
    std::fs::write(folder.join("mine.txt"), "the user's own").unwrap();
    press(cx, &view, "ctrl-z");
    assert!(folder.join("mine.txt").exists(), "not empty: it stays");
}

/// Items restored from the Recycle Bin into a folder go back to the bin. One that took the place
/// of something there, or joined it, isn't undone, nor is the operation before it.
#[gpui::test]
fn restored_items_are_undone_only_where_they_were_new(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.restores_files.store(true, Ordering::Relaxed);
    let (dir, view, cx) = open(cx, &shell, &[]);
    let paste = |cx: &mut VisualTestContext, name: &str| {
        let item = RecycledItem {
            now: format!("no-bin-here/{name}"),
            name: name.to_owned(),
            from: PathBuf::from("elsewhere"),
            deleted: None,
            size: 1,
            is_dir: false,
        };
        let seq = shell.clipboard_seq();
        cx.update(|_, cx| {
            let items = Arc::new(vec![item]);
            cx.set_global(crate::recycle_bin::BinCut::new(seq, items));
        });
        press(cx, &view, "ctrl-v");
        shell.undone.lock().clear();
    };

    paste(cx, "new.txt");
    press(cx, &view, "ctrl-z");
    let restored = dir.path().join("new.txt");
    assert_eq!(*shell.undone.lock(), [Undo::Remove(vec![restored])]);

    std::fs::write(dir.path().join("taken.txt"), "the user's own").unwrap();
    paste(cx, "taken.txt");
    press(cx, &view, "ctrl-z ctrl-z");
    assert!(shell.undone.lock().is_empty(), "{:?}", shell.undone.lock());

    // Where there is no Recycle Bin, undoing would delete the only copy.
    shell.no_bin.lock().push(dir.path().to_path_buf());
    paste(cx, "other.txt");
    press(cx, &view, "ctrl-z");
    assert!(shell.undone.lock().is_empty(), "{:?}", shell.undone.lock());

    // A new operation is undone as ever.
    let op = FileOp::NewFolder {
        parent: dir.path().to_path_buf(),
        name: "next".into(),
    };
    view.update(cx, |v, cx| v.run_op(op, OpFollowUp::default(), cx));
    wait_until(cx, &view, "next made", |v| v.running.count() == 0);
    press(cx, &view, "ctrl-z");
    let next = dir.path().join("next");
    assert_eq!(*shell.undone.lock(), [Undo::Remove(vec![next])]);
}
