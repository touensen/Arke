//! GPUI tests for moving between the confirmation dialog's buttons with the keyboard
//! (`explorer/confirm.rs`, #564). Like File Explorer's, the dialog opens on its confirm button;
//! Left, Right, Tab and Shift+Tab move between the buttons, and Space and Enter press the one the
//! keyboard is on. Right then Space used to delete permanently.

use super::dialog_keys::release;
use super::*;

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

/// Shift+Delete on `a.txt`: the dialog asks.
fn ask_purge(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("down shift-delete");
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.confirm_title().is_some()),
        "asking"
    );
}

/// The button the keyboard is on, as a screen reader finds it.
fn on(_view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<&'static str> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let focused = screen.focused()?;
    let element = focused.json()["element_id"].as_str().unwrap_or_default();
    ["confirm-ok", "confirm-cancel"]
        .into_iter()
        .find(|id| element.contains(&format!("\"{id}\"")))
}

/// Space down and up.
fn space(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    release(cx, "space");
}

fn purged_a(view: &Entity<Explorer>, shell: &FakeShell, cx: &mut VisualTestContext) {
    wait_until(cx, view, "purged", |v| names(v) == ["b.txt"]);
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\d\a.txt")],
            recycle: false,
        }]
    );
}

fn cancelled(view: &Entity<Explorer>, shell: &FakeShell, cx: &mut VisualTestContext) {
    wait_until(cx, view, "closed", |v| v.confirm_title().is_none());
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "nothing is deleted");
    assert_eq!(view.update(cx, |v, _| names(v)), ["a.txt", "b.txt"]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn it_opens_on_the_confirm_button_and_space_confirms(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    assert_eq!(on(&view, cx), Some("confirm-ok"));
    space(cx);
    purged_a(&view, &shell, cx);
}

/// Shift of Shift+Delete still held when Enter comes (#1609).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_confirms_while_shift_is_held(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("shift-enter");
    purged_a(&view, &shell, cx);
}

/// ... but not with Ctrl or Alt, which make another command of it.
#[gpui::test]
fn enter_with_ctrl_or_alt_presses_nothing(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("ctrl-enter alt-enter ctrl-shift-enter");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.confirm_title().is_some()));
    assert!(shell.ops().is_empty());
}

/// The key combination that deleted for real: Explorer cancels here.
#[gpui::test]
fn right_then_space_cancels(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(on(&view, cx), Some("confirm-cancel"));
    space(cx);
    cancelled(&view, &shell, cx);
}

#[gpui::test]
fn tab_then_enter_cancels(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(on(&view, cx), Some("confirm-cancel"));
    cx.simulate_keystrokes("enter");
    cancelled(&view, &shell, cx);
}

#[gpui::test]
fn shift_tab_then_enter_cancels(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(on(&view, cx), Some("confirm-cancel"));
    cx.simulate_keystrokes("enter");
    cancelled(&view, &shell, cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn left_after_right_goes_back_to_confirm(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(on(&view, cx), Some("confirm-cancel"));
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert_eq!(on(&view, cx), Some("confirm-ok"));
    space(cx);
    purged_a(&view, &shell, cx);
}

/// Y and N answer wherever the keyboard is: N on the confirm button cancels.
#[gpui::test]
fn n_cancels_on_the_confirm_button(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("n");
    cancelled(&view, &shell, cx);
}

/// ... and Y on Cancel confirms.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn y_confirms_on_the_cancel_button(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(on(&view, cx), Some("confirm-cancel"));
    cx.simulate_keystrokes("y");
    purged_a(&view, &shell, cx);
}

/// A Space let go after the keyboard moved to the other button presses neither.
#[gpui::test]
fn space_released_after_moving_presses_nothing(cx: &mut TestAppContext) {
    let (view, shell, cx) = folder(cx);
    ask_purge(&view, cx);
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.confirm_pressed_for_test()));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(
        !view.update(cx, |v, _| v.confirm_pressed_for_test()),
        "another key lets the press go"
    );
    release(cx, "space");
    assert!(
        view.update(cx, |v, _| v.confirm_title().is_some()),
        "still asking"
    );
    assert!(shell.ops().is_empty());
}
