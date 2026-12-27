// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the keys of the permanent-delete dialog (`explorer/confirm.rs`): Space presses
//! its button on the release, like a button in Windows, and the dialog owns the keyboard while it
//! is open, even over a rename in progress.

use super::*;

/// Releases `key`, which `simulate_keystrokes` (a press only) doesn't send.
pub(super) fn release(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    cx.run_until_parked();
}

/// A folder of `a.txt` and `b.txt`, the cursor on `a.txt`.
fn folder(cx: &mut TestAppContext) -> (Entity<Explorer>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\d");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    wait_watcher(&fs, dir_path);
    (view, shell, cx)
}

fn asking(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.confirm_title().is_some())
}

/// Shift+Delete cuts in the rename box (#2742), so the command itself asks over a rename.
fn ask_over_the_rename(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("f2");
    assert!(view.update(cx, |v, _| v.renaming.is_some()), "renaming");
    cx.dispatch_action(crate::explorer::ops::DeletePermanently);
    cx.run_until_parked();
    assert!(asking(view, cx), "the dialog is open over the rename");
}

fn quick_look_open(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.quick_look.open)
}

fn purged_a() -> [FileOp; 1] {
    [FileOp::Delete {
        paths: vec![Path::new(r"C:\d").join("a.txt")],
        recycle: false,
    }]
}

/// Space acts when it is released, not when it goes down (#564): held down, the dialog still asks;
/// a Space that went down before the dialog was there and is released in it does nothing.
#[gpui::test]
fn space_confirms_the_permanent_delete_on_release(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down shift-delete");
    assert!(asking(&view, cx), "Shift+Delete asks first");

    // A release with no press in the dialog is not a press of its button.
    release(cx, "space");
    assert!(asking(&view, cx), "a release alone confirms nothing");
    assert!(shell.ops().is_empty());
    assert!(!view.update(cx, |v, _| v.confirm_pressed_for_test()));

    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(asking(&view, cx), "still asking while Space is down");
    assert!(
        view.update(cx, |v, _| v.confirm_pressed_for_test()),
        "the button is drawn pressed while Space is down"
    );
    assert!(shell.ops().is_empty(), "nothing is deleted on the press");
    assert!(!quick_look_open(&view, cx));

    release(cx, "space");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert!(!asking(&view, cx));
    assert_eq!(shell.ops(), purged_a());
}

/// Enter still acts on the press, like a default button.
#[gpui::test]
fn enter_still_confirms_on_the_press(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down shift-delete enter");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
}

/// The dialog opened over a rename in progress takes Space and Enter, and Quick Look behind it
/// hears neither (#565). Ending the rename used to give the focus back to the list.
#[gpui::test]
fn the_dialog_over_a_rename_owns_space(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down");
    ask_over_the_rename(&view, cx);

    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(
        !quick_look_open(&view, cx),
        "Space went to the dialog, not to Quick Look"
    );
    assert!(asking(&view, cx));
    release(cx, "space");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
    assert!(!quick_look_open(&view, cx));
}

/// The same for Enter, and Esc cancels, with Quick Look closed throughout.
#[gpui::test]
fn the_dialog_over_a_rename_owns_enter_and_escape(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down");
    ask_over_the_rename(&view, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!asking(&view, cx), "Esc cancels the dialog");
    assert!(shell.ops().is_empty());
    assert!(!quick_look_open(&view, cx));

    ask_over_the_rename(&view, cx);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
    assert!(!quick_look_open(&view, cx));
}

/// Y confirms the permanent delete and N cancels it, like the access keys of Explorer's dialog
/// (#603).
#[gpui::test]
fn y_confirms_and_n_cancels_the_permanent_delete(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    cx.simulate_keystrokes("down shift-delete n");
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "N deletes nothing");
    wait_until(cx, &view, "closed", |v| v.confirm_title().is_none());

    cx.simulate_keystrokes("shift-delete y");
    wait_until(cx, &view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(shell.ops(), purged_a());
}
