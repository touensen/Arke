// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for pausing a running file operation from its card: the toast's Pause beside
//! Cancel, the same button on its row in the operation center, Resume, and Cancel on a paused job.

use std::time::Duration;

use gpui::{Bounds, Pixels, px};

use super::*;
use crate::op_center::{OpCenter, TOAST_DELAY};
use crate::shell::OpProgress;

fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let selector: &'static str = selector.to_owned().leak();
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"))
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
}

/// The running paste's progress.
fn running(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Arc<OpProgress> {
    view.update(cx, |v, _| {
        let (progress, _) = v
            .running
            .progress
            .as_ref()
            .expect("the paste reports progress");
        Arc::clone(progress)
    })
}

/// The paste's line in the operation center.
fn detail(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| OpCenter::jobs(cx).last().expect("the paste").detail())
}

/// Pause on the toast holds the paste and says so; the toast's button turns to Resume, which
/// lets it go on. A click on Pause doesn't open the list of operations, as a click elsewhere on
/// the toast does.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_toast_pauses_and_resumes_a_running_job(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let release = super::quiet_toasts::hold_operations(&shell);
    let (view, cx) = super::quiet_toasts::start_paste(cx, &shell);
    cx.executor()
        .advance_clock(TOAST_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    let progress = running(&view, cx);

    let pause = bounds(cx, "toast-ops-pause");
    let cancel = bounds(cx, "toast-ops-action-0");
    assert!(
        pause.right() <= cancel.left() && (pause.center().y - cancel.center().y).abs() <= px(0.5),
        "Pause just before Cancel, on its line: {pause:?} / {cancel:?}"
    );

    click(cx, "toast-ops-pause");
    assert!(progress.pause.is_on(), "paused");
    assert!(
        detail(cx).starts_with(&*t!("ops.state_paused")),
        "{}",
        detail(cx)
    );
    assert!(
        cx.debug_bounds("toast-bar-paused").is_some() && cx.debug_bounds("toast-bar").is_none(),
        "the bar is grey while paused"
    );
    assert!(
        !view.update(cx, |v, _| v.ops_list.is_open()),
        "the list stays closed"
    );
    let job_paused = cx.update(|_, cx| {
        OpCenter::jobs(cx)
            .last()
            .is_some_and(crate::op_center::Job::paused)
    });
    assert!(job_paused);

    click(cx, "toast-ops-pause");
    assert!(!progress.pause.is_on(), "resumed");
    assert!(!detail(cx).starts_with(&*t!("ops.state_paused")));

    release.send(()).unwrap();
    wait_until(cx, &view, "copy done", |v| v.running.count() == 0);
}

/// Two pastes in one pane, the later one finishing first (the earlier one is paused so it can
/// start): the card of the pane shows the one still running, not the finished one with
/// "done" and Cancel that nothing would ever take away.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_toast_leaves_a_finished_paste_while_an_earlier_one_runs(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    // The paste of `a.txt` stays inside the copy until released; the other goes through.
    let (release_first, first_gate) = flume::unbounded::<()>();
    *shell.on_op.lock() = Some(Box::new(move |op| {
        if let FileOp::Copy { sources, .. } = op
            && sources.iter().any(|source| source.ends_with("a.txt"))
        {
            let _ = first_gate.recv_timeout(Duration::from_secs(20));
        }
    }));
    let fs = FakeFs::new();
    // Small, so neither waits for the other on the disk: the later one ends first, as it does
    // when the earlier one is paused (the fake copy is one call, which a pause can't stop inside).
    fs.insert_dir(r"C:\pa", vec![file("a.txt", 1)]);
    fs.insert_dir(r"C:\pb", vec![file("b.txt", 1)]);
    fs.insert_dir(r"C:\pd", vec![]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\pa");
    wait_until(cx, &view, "load", loaded(r"C:\pa"));
    let go = |cx: &mut VisualTestContext, path: &'static str| {
        view.update(cx, |v, cx| {
            v.navigate(PathBuf::from(path), NavKind::New, cx);
        });
        wait_until(cx, &view, "load", loaded(path));
    };
    let copies = |name: &'static str| {
        shell
            .clipboard()
            .is_some_and(|c| c.paths.iter().any(|p| p.ends_with(name)))
    };

    cx.simulate_keystrokes("down ctrl-c");
    wait_shell("a.txt on the clipboard", || copies("a.txt"));
    go(cx, r"C:\pd");
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "first paste running", |v| v.running.count() == 1);
    wait_shell("first copy started", || !shell.ops().is_empty());
    let first = running(&view, cx);

    go(cx, r"C:\pb");
    cx.simulate_keystrokes("down ctrl-c");
    wait_shell("b.txt on the clipboard", || copies("b.txt"));
    go(cx, r"C:\pd");
    cx.simulate_keystrokes("ctrl-v");
    wait_shell("second copy ran", || {
        shell.ops().iter().any(|op| {
            matches!(op, FileOp::Copy { sources, .. } if sources.iter().any(|s| s.ends_with("b.txt")))
        })
    });
    wait_until(cx, &view, "the second finished", |v| v.running.count() == 1);

    let shown = view
        .update(cx, |v, _| {
            v.running.progress.as_ref().map(|(p, _)| Arc::clone(p))
        })
        .expect("the pane still shows a paste");
    let shown_runs = cx.update(|_, cx| {
        OpCenter::jobs(cx)
            .iter()
            .find(|job| Arc::ptr_eq(&job.progress, &shown))
            .is_some_and(crate::op_center::Job::running)
    });
    assert!(
        shown_runs,
        "the pane's card shows the paste that finished, with Cancel"
    );
    cx.executor()
        .advance_clock(TOAST_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("toast-ops-pause").is_some(),
        "the card is the first paste's, with Pause"
    );
    assert!(
        Arc::ptr_eq(&shown, &first),
        "the card follows the first paste"
    );

    release_first.send(()).unwrap();
    wait_until(cx, &view, "both done", |v| v.running.count() == 0);
}

/// The operation center's row has the same Pause before its Cancel; Cancel on a paused job stops
/// it instead of leaving it waiting to be resumed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_ops_list_pauses_a_job_and_cancel_stops_a_paused_one(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let release = super::quiet_toasts::hold_operations(&shell);
    let (view, cx) = super::quiet_toasts::start_paste(cx, &shell);
    let progress = running(&view, cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    click(cx, "op-center");
    assert!(
        view.update(cx, |v, _| v.ops_list.is_open()),
        "the list is open"
    );

    let pause = bounds(cx, "op-center-row-0-pause");
    let cancel = bounds(cx, "op-center-action-0");
    assert!(
        pause.right() <= cancel.left() && (pause.center().y - cancel.center().y).abs() <= px(0.5),
        "Pause just before Cancel: {pause:?} / {cancel:?}"
    );
    click(cx, "op-center-row-0-pause");
    assert!(progress.pause.is_on(), "paused from its row");
    assert!(detail(cx).starts_with(&*t!("ops.state_paused")));

    click(cx, "op-center-action-0");
    assert!(progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
    assert!(!progress.pause.is_on(), "a cancel wakes it up to stop");
    assert!(
        cx.debug_bounds("op-center-row-0-pause").is_none(),
        "nothing to pause while it stops"
    );

    release.send(()).unwrap();
    wait_until(cx, &view, "copy done", |v| v.running.count() == 0);
}
