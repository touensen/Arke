// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for items a copy or move leaves out because the destination can't keep some of
//! their properties (alternate data streams on an exFAT drive, #613): Arke asks, as File Explorer
//! does, and runs just those again without them, or skips them. The fake shell stands in for the
//! copy engine; the engine's flag is tested in `windows/fileops.rs`.

use super::*;
use crate::shell::{Landing, Placed, SettledOp, Undo};

const SRC: &str = r"C:\src";
const USB: &str = r"C:\usb";

fn tagged() -> PathBuf {
    PathBuf::from(r"C:\src\tagged.txt")
}

fn settled(shell: &FakeShell) -> Vec<SettledOp> {
    shell.settled.lock().clone()
}

/// Lists `C:\src` (`plain.txt`, `tagged.txt`) and copies or moves both to `C:\usb`, which can't
/// keep `tagged.txt`'s properties. Returns once the operation is over and Arke asks.
fn transfer_both<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
    is_move: bool,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(SRC, vec![file("plain.txt", 1), file("tagged.txt", 1)]);
    fs.insert_dir(USB, Vec::new());
    shell.lose_properties.lock().push(tagged());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(shell), SRC);
    wait_until(cx, &view, "load", loaded(SRC));
    let sources = vec![PathBuf::from(r"C:\src\plain.txt"), tagged()];
    view.update(cx, |v, cx| {
        v.run_transfer(sources, PathBuf::from(USB), is_move, cx);
    });
    wait_until(cx, &view, "the operation is over, and Arke asks", |v| {
        v.running.count() == 0 && v.confirm_title().is_some()
    });
    let runs = settled(shell);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(!runs[0].drop_properties, "the first run keeps them");
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("confirm.lossy_title"))
        );
        let body = v.confirm_body().unwrap();
        assert!(
            body.contains(&*t!("confirm.lossy_one", name = "tagged.txt")),
            "{body}"
        );
        assert_eq!(v.error, None, "no error toast for it");
    });
    (view, cx)
}

/// What runs again once the user agrees: only the item that was left out, into the same place,
/// without its properties.
fn rerun_of_tagged(is_move: bool) -> SettledOp {
    let sources = vec![tagged()];
    let dest = PathBuf::from(USB);
    SettledOp {
        items: vec![Placed {
            source: tagged(),
            folder: PathBuf::from(USB),
            landing: Landing::Free,
        }],
        drop_properties: true,
        ..SettledOp::plain(if is_move {
            FileOp::Move { sources, dest }
        } else {
            FileOp::Copy { sources, dest }
        })
    }
}

/// The rest is copied; the item whose properties the destination can't keep is left out, and
/// instead of an error toast Arke asks once. "Copy without them" runs just that item again,
/// without them, and Ctrl+Z can undo it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn properties_lost_asks_then_copies_just_that_without_them(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = transfer_both(cx, &shell, false);

    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "run again", || settled(&shell).len() == 2);
    wait_until(cx, &view, "done", |v| v.running.count() == 0);
    assert_eq!(settled(&shell)[1], rerun_of_tagged(false));
    view.update(cx, |v, _| {
        assert_eq!(v.confirm_title(), None, "asked once");
        assert_eq!(v.error, None);
        assert!(v.properties_ask.is_empty());
    });
    let last =
        cx.update(|_, cx| crate::explorer::UndoHistory::last(cx).map(|e| (e.verb, e.undo.clone())));
    assert_eq!(
        last,
        Some((
            "op.copy",
            Undo::Remove(vec![PathBuf::from(r"C:\usb\tagged.txt")])
        )),
        "the copy made again is recorded for Ctrl+Z"
    );
}

/// A move asks the same, and moves just that item again without them.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn properties_lost_in_a_move_moves_just_that_without_them(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = transfer_both(cx, &shell, true);
    let ok = view.update(cx, |v, _| v.confirm_ok_label());
    assert_eq!(ok.as_deref(), Some(&*t!("confirm.lossy_move")));

    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "run again", || settled(&shell).len() == 2);
    wait_until(cx, &view, "done", |v| v.running.count() == 0);
    assert_eq!(settled(&shell)[1], rerun_of_tagged(true));
}

/// Skip runs nothing more: the item stays out and is reported like any item the copy couldn't
/// do.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn skipping_leaves_the_item_out_and_reports_it(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = transfer_both(cx, &shell, false);
    let ok = view.update(cx, |v, _| v.confirm_ok_label());
    assert_eq!(ok.as_deref(), Some(&*t!("confirm.lossy_copy")));

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(settled(&shell).len(), 1, "nothing else runs");
    view.update(cx, |v, _| {
        assert_eq!(v.confirm_title(), None);
        assert!(v.properties_ask.is_empty(), "not asked again");
        // Skipped as asked: said by a notice, not reported as a failure.
        assert_eq!(v.error, None);
        assert_eq!(
            v.notice.text.as_deref(),
            Some(&*t!("ops.lossy_skipped_one", name = "tagged.txt"))
        );
    });
}
