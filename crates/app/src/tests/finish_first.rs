// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for quitting while files are copied (`finish_first.rs`, #1078).

use super::*;
use crate::finish_first;
use crate::settings::SettingsStore;
use crate::update_quiet::{self, QuitReason};

/// A window on `C:\src` copying `a.txt` into `C:\dst`, with "Keep running" off; the copy goes on
/// once something is sent.
fn copying(cx: &mut TestAppContext, taken: bool) -> (Arc<FakeShell>, flume::Sender<()>) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\src", vec![file("a.txt", 1)]);
    let there = if taken {
        vec![file("a.txt", 2)]
    } else {
        vec![]
    };
    fs.insert_dir(r"C:\dst", there);
    let shell = Arc::new(FakeShell::default());
    let (go, gate) = flume::unbounded();
    *shell.op_gate.lock() = Some(gate);
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    let services = Services {
        fs: fs as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::clone(&shell) as Arc<dyn Shell>,
        remotes: crate::remote_shell::test_remotes(),
    };
    cx.update(|_, cx| {
        finish_first::init(services, cx);
        crate::resident_service::quit_with_last_window(true, cx);
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.settings.keep_running = false;
            store.mark_loaded(cx);
        });
    });
    view.update(cx, |v, cx| {
        v.run_transfer(
            vec![PathBuf::from(r"C:\src\a.txt")],
            PathBuf::from(r"C:\dst"),
            false,
            cx,
        );
    });
    (shell, go)
}

fn close_windows(cx: &mut TestAppContext) {
    for window in cx.windows() {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
    cx.run_until_parked();
}

/// Lets the waiting quit and the operation center look until `done`.
fn until(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..500 {
        cx.executor().advance_clock(finish_first::POLL);
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("never: {what}");
}

fn waits(cx: &mut TestAppContext) {
    for _ in 0..5 {
        cx.executor().advance_clock(finish_first::POLL);
        cx.run_until_parked();
    }
    assert!(!update_quiet::quit_noted(), "the copy still runs");
}

/// Closing the last window lets the copy finish, then Arke quits.
#[gpui::test]
fn closing_the_last_window_finishes_the_copy_first(cx: &mut TestAppContext) {
    let (shell, go) = copying(cx, false);
    until(cx, "the copy starts", |_| !shell.settled.lock().is_empty());
    close_windows(cx);
    waits(cx);
    assert_eq!(shell.ops().len(), 0);
    go.send(()).unwrap();
    until(cx, "quits", |_| update_quiet::quit_noted());
    assert_eq!(shell.ops().len(), 1, "copied");
    assert!(cx.windows().is_empty(), "nothing to show: no window");
}

/// Quit in the notification area closes the windows, finishes the copy, then quits.
#[gpui::test]
fn tray_quit_closes_the_windows_and_finishes_the_copy(cx: &mut TestAppContext) {
    let (shell, go) = copying(cx, false);
    until(cx, "the copy starts", |_| !shell.settled.lock().is_empty());
    cx.update(|cx| update_quiet::quit(QuitReason::User, cx));
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
    waits(cx);
    go.send(()).unwrap();
    until(cx, "quits", |_| update_quiet::quit_noted());
}

/// The installer's `--quit` leaves the window open on the running copy, then quits.
#[gpui::test]
fn the_installer_waits_for_the_copy(cx: &mut TestAppContext) {
    let (shell, go) = copying(cx, false);
    until(cx, "the copy starts", |_| !shell.settled.lock().is_empty());
    cx.update(|cx| update_quiet::quit(QuitReason::Other, cx));
    waits(cx);
    assert_eq!(cx.windows().len(), 1);
    assert!(cx.update(|cx| finish_first::waiting(cx)));
    go.send(()).unwrap();
    until(cx, "quits", |_| update_quiet::quit_noted());
}

/// A copy that fails with no window open opens one to say so, and Arke stays until it closes.
#[gpui::test]
fn a_failure_without_a_window_opens_one(cx: &mut TestAppContext) {
    let (shell, go) = copying(cx, false);
    until(cx, "the copy starts", |_| !shell.settled.lock().is_empty());
    shell
        .deny_settled
        .lock()
        .push(PathBuf::from(r"C:\src\a.txt"));
    close_windows(cx);
    go.send(()).unwrap();
    until(cx, "a window opens", |cx| !cx.windows().is_empty());
    waits(cx);
    let failed = cx.update(|cx| {
        crate::op_center::OpCenter::jobs(cx)
            .iter()
            .any(|job| matches!(job.state, crate::op_center::JobState::Failed(_)))
    });
    assert!(failed, "the operation list has the failure");
    close_windows(cx);
    until(cx, "quits", |_| update_quiet::quit_noted());
}

/// A name taken in the destination, found after the last window closed, is asked about in a new
/// window instead of dropping the copy.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_question_without_a_window_opens_one(cx: &mut TestAppContext) {
    // Held back in the queue until the window is gone.
    crate::op_queue::set_paused(true);
    let (shell, _go) = copying(cx, true);
    close_windows(cx);
    until(cx, "a window asks", |cx| {
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<Workspace>())
            .any(|w| {
                cx.update(|cx| {
                    w.read(cx)
                        .is_ok_and(|ws| ws.active_view().read(cx).conflict_rows().is_some())
                })
            })
    });
    assert!(shell.settled.lock().is_empty(), "nothing copied unasked");
    assert!(!update_quiet::quit_noted());
}
