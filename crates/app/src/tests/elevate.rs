// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: "Continue as administrator" after an operation was refused for lack of permission
//! (#586). A copy, move or delete asks on its own card (its toast, and its row in the operation
//! center); a rename asks in a dialog. The fake shell stands in for the system's permission prompt
//! and the copy engine run as administrator; the platform layer's own part is tested in
//! `windows/fileops.rs`.

use super::*;
use crate::explorer::Choice;
use crate::explorer::ErrorAction;
use crate::op_center::{AdminAsk, AdminPhase, JobState, OpCenter};
use crate::shell::{Landing, Placed, SettledOp};

fn elevated(shell: &FakeShell) -> Vec<SettledOp> {
    shell.elevated.lock().clone()
}

/// The newest job: its id, state and what its card asks, if anything.
fn last_job(cx: &mut VisualTestContext) -> (u64, JobState, Option<AdminAsk>) {
    cx.update(|_, cx| {
        let job = OpCenter::jobs(cx).last().expect("a job");
        (job.id, job.state.clone(), job.admin.clone())
    })
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(at.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// A folder only administrators may change, with an item refused there (`locked.dll`) beside
/// others (`names`).
fn refusing_folder<'a>(
    cx: &'a mut TestAppContext,
    names: &[&str],
) -> (Entity<Explorer>, &'a mut VisualTestContext, Arc<FakeShell>) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\pf");
    let mut entries: Vec<Entry> = names.iter().map(|n| file(n, 1)).collect();
    entries.push(file("locked.dll", 1));
    fs.insert_dir(dir_path, entries);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.elevation.store(true, Ordering::Relaxed);
    shell.fail_delete.lock().push((
        PathBuf::from(r"C:\pf\locked.dll"),
        FailReason::AccessDenied,
        Vec::new(),
    ));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pf");
    wait_until(cx, &view, "load", loaded(r"C:\pf"));
    wait_watcher(&fs, dir_path);
    (view, cx, shell)
}

fn locked() -> FileOp {
    FileOp::Delete {
        paths: vec![PathBuf::from(r"C:\pf\locked.dll")],
        recycle: true,
    }
}

/// A recycle in a folder only administrators may change: once the other item is done, the
/// operation's card asks about the one refused, naming what and where, counting what waits and
/// what is done, and offering Continue and Skip. It is no error: the error toast stays away, and
/// the top bar's button shows a dot. Continue runs it as administrator: the card shows its
/// progress like any operation's, Cancel stops it, and it adds nothing to undo.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_refused_item_turns_the_card_into_a_request(cx: &mut TestAppContext) {
    let (view, cx, shell) = refusing_folder(cx, &["free.txt"]);
    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "refused", |v| v.running.count() == 0);
    cx.run_until_parked();
    let (id, state, ask) = last_job(cx);
    let ask = ask.expect("the card asks");
    assert!(matches!(state, JobState::Failed(_)), "{state:?}");
    assert_eq!(ask.op, locked());
    assert_eq!(ask.phase, AdminPhase::Asking);
    assert_eq!((ask.of, ask.waiting(), ask.done), (2, 1, 1));
    assert_eq!(
        crate::explorer::elevate::sentence(&ask.op),
        t!("elevate.title_delete", name = "locked.dll")
    );
    assert_eq!(
        crate::explorer::elevate::status(&ask),
        tn!("elevate.waiting", 1, done = "1")
    );
    // With nothing done, the line only counts what waits.
    let mut none_done = ask;
    none_done.done = 0;
    assert_eq!(
        crate::explorer::elevate::status(&none_done),
        tn!("elevate.items_waiting", 1)
    );
    view.update(cx, |v, _| {
        assert_eq!(v.error, None, "permission is all it lacked");
        assert_eq!(v.error_action, None);
    });
    assert!(cx.update(|_, cx| OpCenter::asking_admin(cx)));
    for drawn in [
        "toast-admin",
        "toast-admin-continue",
        "toast-admin-skip",
        "toast-admin-cancel",
    ] {
        assert!(cx.debug_bounds(drawn).is_some(), "{drawn}");
    }

    // What was done before (free.txt) can be undone; running as administrator adds nothing.
    let undo_before = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().undo);
    assert!(undo_before.is_some());

    // Continue: it runs as administrator (no conflicts to settle for a delete), on the same job.
    let (release, gate) = flume::unbounded();
    *shell.elevate_gate.lock() = Some(gate);
    click(cx, "toast-admin-continue");
    wait_until(cx, &view, "running as administrator", |_| {
        !elevated(&shell).is_empty()
    });
    assert_eq!(elevated(&shell), [SettledOp::plain(locked())]);
    let progress = cx.update(|_, cx| {
        let job = OpCenter::jobs(cx).last().unwrap();
        assert_eq!(job.id, id, "the same job runs again");
        assert!(job.running(), "{:?}", job.state);
        assert_eq!(
            job.admin.as_ref().map(|a| a.phase),
            Some(AdminPhase::Approving)
        );
        (job.fraction(), job.done_items(), Arc::clone(&job.progress))
    });
    assert_eq!((progress.0, progress.1), (Some(0.25), 1));
    // The operation center's tick redraws the pane while a job runs; the test clock doesn't
    // move, so it is redrawn here.
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("toast-admin").is_none(),
        "approved: no longer asks"
    );
    assert!(
        cx.debug_bounds("toast-ops-text").is_some(),
        "its progress instead"
    );
    assert!(!cx.update(|_, cx| OpCenter::asking_admin(cx)));

    // Cancel: the engine stops before its next item.
    progress.2.cancel.store(true, Ordering::Relaxed);
    wait_until(cx, &view, "cancelled", |v| v.running.count() == 0);
    let (_, state, ask) = last_job(cx);
    assert_eq!((state, ask.is_none()), (JobState::Cancelled, true));
    let undo = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().undo);
    assert_eq!(undo, undo_before, "nothing more to undo");
    view.update(cx, |v, _| {
        assert_eq!(
            v.notice.text.as_deref(),
            Some(&*t!("ops.cancelled", op = t!("op.recycle")))
        );
        assert_eq!(v.error, None);
    });
    drop(release);
}

/// A "no" at the system's prompt changes nothing: the card asks again, saying so, with no error.
/// Asked again and approved, the item goes, with nothing more to undo.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_no_at_the_prompt_asks_again(cx: &mut TestAppContext) {
    let (view, cx, shell) = refusing_folder(cx, &["free.txt"]);
    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "refused", |v| v.running.count() == 0);
    let (id, _, _) = last_job(cx);
    let undo_before = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().undo);

    shell.refuse_elevation.store(true, Ordering::Relaxed);
    view.update(cx, |v, cx| v.continue_admin(id, cx));
    wait_until(cx, &view, "answered no", |v| v.running.count() == 0);
    cx.run_until_parked();
    let (_, state, ask) = last_job(cx);
    let ask = ask.expect("asks again");
    assert!(matches!(state, JobState::Failed(_)), "{state:?}");
    assert_eq!(ask.phase, AdminPhase::NotApproved);
    assert_eq!(
        crate::explorer::elevate::status(&ask),
        t!("elevate.not_approved")
    );
    assert!(elevated(&shell).is_empty(), "nothing ran");
    view.update(cx, |v, _| {
        assert_eq!(v.error, None);
        assert_eq!(v.notice.text, None, "no \"cancelled\" either");
    });
    assert!(cx.debug_bounds("toast-admin-continue").is_some());

    shell.refuse_elevation.store(false, Ordering::Relaxed);
    click(cx, "toast-admin-continue");
    wait_until(cx, &view, "done", |v| {
        v.running.count() == 0 && elevated(&shell).len() == 1
    });
    let (_, state, ask) = last_job(cx);
    assert!(matches!(state, JobState::Done { .. }), "{state:?}");
    assert!(ask.is_none());
    let undo = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().undo);
    assert_eq!(undo, undo_before, "nothing more to undo");
    cx.run_until_parked();
    assert!(cx.debug_bounds("toast-admin").is_none());
}

/// Skip, on a card about several items, and Cancel (its ✕), on a card about one, leave the
/// refused item as it is: the job is the failure it was, and nothing runs as administrator. A
/// card about one item offers no Skip.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn skip_and_cancel_leave_the_refused_item(cx: &mut TestAppContext) {
    let (view, cx, shell) = refusing_folder(cx, &["free.txt"]);
    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "refused", |v| v.running.count() == 0);
    cx.run_until_parked();
    click(cx, "toast-admin-skip");
    let (_, state, ask) = last_job(cx);
    assert!(matches!(state, JobState::Failed(_)), "{state:?}");
    assert!(ask.is_none());
    assert!(cx.debug_bounds("toast-admin").is_none());
    assert!(!cx.update(|_, cx| OpCenter::asking_admin(cx)));

    // free.txt went: only the refused item is left to delete.
    wait_until(cx, &view, "free.txt recycled", |v| {
        v.model.as_ref().is_some_and(|m| m.entries.len() == 1)
    });
    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "refused again", |v| v.running.count() == 0);
    cx.run_until_parked();
    let (_, _, ask) = last_job(cx);
    assert_eq!(ask.map(|a| (a.of, a.done)), Some((1, 0)));
    assert!(
        cx.debug_bounds("toast-admin-skip").is_none(),
        "one item: no Skip"
    );
    assert_eq!(
        crate::explorer::elevate::status(&last_job(cx).2.unwrap()),
        "locked.dll"
    );
    click(cx, "toast-admin-cancel");
    let (_, state, ask) = last_job(cx);
    assert!(matches!(state, JobState::Failed(_)), "{state:?}");
    assert!(ask.is_none());
    assert!(elevated(&shell).is_empty());
}

/// Items that failed for other reasons beside the refused one are still reported, on the error
/// toast with Retry for them, while the card asks about the refused one; its count of items done
/// leaves out the ones that failed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn other_failures_beside_a_refused_item_are_still_reported(cx: &mut TestAppContext) {
    let (view, cx, shell) = refusing_folder(cx, &["busy.txt", "free.txt"]);
    let busy = PathBuf::from(r"C:\pf\busy.txt");
    shell
        .fail_delete
        .lock()
        .push((busy.clone(), FailReason::InUse, Vec::new()));
    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "failed", |v| {
        v.running.count() == 0 && v.error.is_some()
    });
    cx.run_until_parked();
    let (_, _, ask) = last_job(cx);
    let ask = ask.expect("the card asks about the refused item");
    assert_eq!(ask.op, locked());
    assert_eq!((ask.of, ask.waiting(), ask.done), (3, 1, 1));
    view.update(cx, |v, _| {
        let error = v.error.clone().unwrap();
        assert!(error.contains("busy.txt"), "{error}");
        assert!(!error.contains("locked.dll"), "{error}");
        assert_eq!(
            v.error_action,
            Some(ErrorAction::RetryOp(Box::new(FileOp::Delete {
                paths: vec![busy.clone()],
                recycle: true,
            })))
        );
    });
    assert!(cx.debug_bounds("toast-admin").is_some());
    assert!(cx.debug_bounds("toast-error-text").is_some());
}

/// Failures permission doesn't fix (an item in use, gone, a path too long) offer only what they
/// offered before, and so does "access denied" where asking for permission can't help (Arke runs
/// as administrator already, or the place is on the network): no card asks.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn other_failures_offer_no_administrator(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\pf");
    fs.insert_dir(dir_path, vec![file("busy.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let busy = PathBuf::from(r"C:\pf\busy.txt");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pf");
    wait_until(cx, &view, "load", loaded(r"C:\pf"));
    let retry = FileOp::Delete {
        paths: vec![busy.clone()],
        recycle: true,
    };
    // Why it failed, whether asking for permission could help, and whether Retry is offered.
    let cases = [
        (FailReason::InUse, true, true),
        (FailReason::Gone, true, false),
        (FailReason::PathTooLong, true, false),
        // Asking for permission can't help here (already administrator, or on the network).
        (FailReason::AccessDenied, false, true),
    ];
    for (reason, can_elevate, retried) in cases {
        shell.elevation.store(can_elevate, Ordering::Relaxed);
        *shell.fail_delete.lock() = vec![(busy.clone(), reason, Vec::new())];
        view.update(cx, |v, _| {
            v.error = None;
            v.error_action = None;
        });
        cx.simulate_keystrokes("ctrl-a delete");
        wait_until(cx, &view, "failed", |v| {
            v.running.count() == 0 && v.error.is_some()
        });
        view.update(cx, |v, _| {
            let expected = retried.then(|| ErrorAction::RetryOp(Box::new(retry.clone())));
            assert_eq!(v.error_action, expected, "{reason:?}");
        });
        let (_, _, ask) = last_job(cx);
        assert!(ask.is_none(), "{reason:?}");
    }
    assert!(elevated(&shell).is_empty());
}

/// A rename has no card: refused for lack of permission, it asks in a dialog naming the item and
/// where it is. Continue waits on the system's prompt with its buttons off; a "no" there comes
/// back to the dialog with no error, and a yes renames it as administrator and closes it. Nothing
/// is listed in the operation center.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_refused_rename_asks_in_a_dialog(cx: &mut TestAppContext) {
    let (view, cx, shell) = refusing_folder(cx, &[]);
    let jobs_before = cx.update(|_, cx| OpCenter::jobs(cx).len());
    cx.simulate_keystrokes("home f2");
    cx.simulate_input("unlocked");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "asks", |v| v.confirm_title().is_some());
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title(),
            Some(t!("elevate.title_rename", name = "locked.dll").into_owned())
        );
        assert_eq!(
            v.confirm_ok_label(),
            Some(t!("elevate.continue").into_owned())
        );
        assert_eq!(v.error, None);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("confirm-admin-item").is_some());
    assert!(cx.debug_bounds("confirm-admin-waiting").is_none());

    // A no at the prompt: back to the dialog, nothing renamed, no error.
    shell.refuse_elevation.store(true, Ordering::Relaxed);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "answered no", |v| v.running.count() == 0);
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert!(v.confirm_title().is_some(), "the dialog stays");
        assert_eq!(v.error, None);
    });
    assert!(cx.debug_bounds("confirm-admin-waiting").is_none());
    assert!(elevated(&shell).is_empty());

    // Yes: renamed as administrator, and the dialog closes.
    shell.refuse_elevation.store(false, Ordering::Relaxed);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "renamed", |v| {
        v.running.count() == 0 && v.confirm_title().is_none()
    });
    let ran = elevated(&shell);
    assert!(
        matches!(
            ran.as_slice(),
            [SettledOp { op: FileOp::Rename { path, new_name }, .. }]
                if path == Path::new(r"C:\pf\locked.dll") && new_name.starts_with("unlocked")
        ),
        "{ran:?}"
    );
    assert_eq!(cx.update(|_, cx| OpCenter::jobs(cx).len()), jobs_before);
}

/// The dialog asking about a rename closes only by its buttons or Esc: a click outside leaves it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_rename_dialog_ignores_a_click_outside(cx: &mut TestAppContext) {
    let (view, cx, shell) = refusing_folder(cx, &[]);
    cx.simulate_keystrokes("home f2");
    cx.simulate_input("unlocked");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "asks", |v| v.confirm_title().is_some());
    cx.run_until_parked();
    cx.simulate_click(
        gpui::point(gpui::px(4.), gpui::px(4.)),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    view.update(cx, |v, _| assert!(v.confirm_title().is_some()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.update(cx, |v, _| assert!(v.confirm_title().is_none()));
    assert!(elevated(&shell).is_empty());
}

/// Before a copy runs as administrator, where the engine would replace anything with an item's
/// name without asking, the names taken in the destination are asked about in the same dialog as
/// any copy: nothing runs until the user answers, Cancel runs nothing, and each answer reaches the
/// engine for the item in conflict (Keep both under a free name, Replace, Skip), while the free
/// item goes as it is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn name_conflicts_are_settled_before_running_as_administrator(cx: &mut TestAppContext) {
    let at = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\src", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(
        r"C:\pf",
        vec![Entry::new("A.txt", EntryKind::File, 7, at, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    shell.elevation.store(true, Ordering::Relaxed);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    let (a, b) = (
        PathBuf::from(r"C:\src\a.txt"),
        PathBuf::from(r"C:\src\b.txt"),
    );
    let pf = PathBuf::from(r"C:\pf");
    let op = FileOp::Copy {
        sources: vec![a.clone(), b.clone()],
        dest: pf.clone(),
    };
    let ask = |cx: &mut VisualTestContext| {
        // Earlier runs stay recorded; what counts is that this one adds none before the answer.
        let before = elevated(&shell).len();
        view.update(cx, |v, cx| v.run_elevated_for_test(op.clone(), cx));
        wait_until(cx, &view, "asks about the names", |v| {
            v.conflict_rows().is_some()
        });
        view.update(cx, |v, _| {
            assert_eq!(
                v.conflict_rows(),
                Some(vec![("a.txt".to_owned(), true, Choice::KeepBoth)])
            );
            let (title, body, _) = v.conflict_text().unwrap();
            assert_eq!(title, t!("conflict.title"));
            assert_eq!(body, t!("conflict.one", name = "a.txt", dest = "pf"));
        });
        assert_eq!(
            elevated(&shell).len(),
            before,
            "nothing runs before the answer"
        );
    };
    let placed = |source: &PathBuf, landing: Landing| Placed {
        source: source.clone(),
        folder: pf.clone(),
        landing,
    };

    ask(cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "cancelled", |v| v.running.count() == 0);
    assert!(elevated(&shell).is_empty(), "Cancel runs nothing");

    let settled = |cx: &mut VisualTestContext, count: usize| {
        wait_until(cx, &view, "runs as administrator", |v| {
            v.running.count() == 0 && elevated(&shell).len() == count
        });
        elevated(&shell).pop().unwrap()
    };
    // Enter: Keep both, the choice each item starts with.
    ask(cx);
    cx.simulate_keystrokes("enter");
    let both = settled(cx, 1);
    assert_eq!(both.op, op);
    assert_eq!(
        both.items,
        [
            placed(&a, Landing::Renamed("a (2).txt".into())),
            placed(&b, Landing::Free),
        ]
    );
    // Replace, by its key: on the file as the dialog listed it.
    ask(cx);
    cx.simulate_keystrokes("2 enter");
    let replace = settled(cx, 2);
    assert_eq!(
        replace.items,
        [placed(&a, Landing::Replaces), placed(&b, Landing::Free)]
    );
    assert_eq!(
        replace.replaced,
        [crate::shell::Seen {
            path: pf.join("a.txt"),
            size: 7,
            modified: at,
        }]
    );
    // Skip, by its button: only the free item goes.
    ask(cx);
    let skip = cx.debug_bounds("conflict-0-2").expect("Skip is drawn");
    cx.simulate_click(skip.center(), gpui::Modifiers::none());
    cx.simulate_keystrokes("enter");
    let skipped = settled(cx, 3);
    assert_eq!(
        skipped.op,
        FileOp::Copy {
            sources: vec![b.clone()],
            dest: pf.clone(),
        }
    );
    assert_eq!(skipped.items, [placed(&b, Landing::Free)]);
    assert!(shell.unsettled.lock().is_empty());
}

/// #575: a failure on several items shows a summary, and the toast and the operation center offer
/// the full list of every failed item behind it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_failure_summary_offers_the_full_list(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\many");
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    fs.insert_dir(dir_path, names.iter().map(|n| file(n, 1)).collect());
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    for name in names {
        shell.fail_delete.lock().push((
            PathBuf::from(format!(r"C:\many\{name}")),
            FailReason::InUse,
            Vec::new(),
        ));
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\many");
    wait_until(cx, &view, "load", loaded(r"C:\many"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "refused", |v| {
        v.running.count() == 0 && v.error.is_some()
    });
    cx.run_until_parked();
    // The toast names three of them; the list behind it has all five.
    let lines = view.update(cx, |v, _| {
        let (text, list) = v.error_failures.clone().expect("a list behind the summary");
        assert_eq!(Some(text), v.error);
        assert!(!list.open);
        list.lines
    });
    assert_eq!(lines.len(), names.len());
    for name in names {
        assert!(
            lines.iter().any(|l| l.contains(name)),
            "{name} in {lines:?}"
        );
    }
    assert!(
        cx.debug_bounds("toast-failures").is_none(),
        "closed at first"
    );
    let shown = cx.update(|_, cx| {
        OpCenter::jobs(cx)
            .last()
            .and_then(|job| job.failures.as_ref().map(|l| l.lines.len()))
    });
    assert_eq!(shown, Some(names.len()), "the operation center has it too");

    // Its button opens the list under the summary.
    let button = cx
        .debug_bounds("toast-error-action-0")
        .expect("the list's button comes first");
    cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("toast-failures").is_some(),
        "the list is open"
    );
}

/// A folder that can't be read deep in one being copied: Continue copies that folder alone, to its
/// place in the copy (#2698). The rest arrived the first time, so nothing asks about its names and
/// nothing is copied twice.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_item_refused_inside_a_folder_runs_again_alone(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\src", vec![dir("Tools")]);
    fs.insert_dir(r"C:\src\Tools", vec![dir("D_save"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\src\Tools\D_save", vec![dir("Rule")]);
    fs.insert_dir(r"C:\dst", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell.elevation.store(true, Ordering::Relaxed);
    let rule = PathBuf::from(r"C:\src\Tools\D_save\Rule");
    // As the engine reports it: once for listing it, once for the folder.
    *shell.deny_settled.lock() = vec![rule.clone(), rule.clone()];
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\src\Tools")],
            cut: false,
        },
        1,
    ));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\dst");
    wait_until(cx, &view, "load", loaded(r"C:\dst"));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "refused", |v| v.running.count() == 0);
    // What arrived the first time.
    fs.insert_dir(r"C:\dst", vec![dir("Tools")]);
    fs.insert_dir(r"C:\dst\Tools", vec![dir("D_save"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\dst\Tools\D_save", Vec::new());
    cx.run_until_parked();
    let (_, _, ask) = last_job(cx);
    assert_eq!(
        ask.expect("the card asks").op,
        FileOp::Copy {
            sources: vec![rule.clone()],
            dest: PathBuf::from(r"C:\dst"),
        }
    );

    click(cx, "toast-admin-continue");
    wait_until(cx, &view, "ran as administrator", |v| {
        v.running.count() == 0 && !elevated(&shell).is_empty()
    });
    view.update(cx, |v, _| {
        assert!(v.conflict_rows().is_none(), "no name is asked about");
    });
    let ran = elevated(&shell);
    assert_eq!(ran.len(), 1);
    assert_eq!(
        ran[0].items,
        [Placed {
            source: rule,
            folder: PathBuf::from(r"C:\dst\Tools\D_save"),
            landing: Landing::Free,
        }]
    );
}

/// A paste that met a taken name and was then refused for lack of permission doesn't ask about
/// the name again once Continue runs it as administrator: the Replace the user chose reaches the
/// engine as it was. The question comes back only for a name that changed in between.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn names_settled_before_continue_are_not_asked_again(cx: &mut TestAppContext) {
    let at = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\src", vec![file("a.txt", 1)]);
    fs.insert_dir(
        r"C:\pf",
        vec![Entry::new("a.txt", EntryKind::File, 7, at, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    shell.elevation.store(true, Ordering::Relaxed);
    let a = PathBuf::from(r"C:\src\a.txt");
    shell.deny_settled.lock().push(a.clone());
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![a.clone()],
            cut: false,
        },
        1,
    ));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pf");
    wait_until(cx, &view, "load", loaded(r"C:\pf"));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    // Replace (Right from Keep both), then go.
    cx.simulate_keystrokes("right enter");
    wait_until(cx, &view, "refused", |v| v.running.count() == 0);
    cx.run_until_parked();
    let (_, _, ask) = last_job(cx);
    assert!(ask.is_some(), "the card asks to continue as administrator");

    click(cx, "toast-admin-continue");
    wait_until(cx, &view, "ran as administrator", |v| {
        v.running.count() == 0 && !elevated(&shell).is_empty()
    });
    view.update(cx, |v, _| {
        assert!(v.conflict_rows().is_none(), "the name isn't asked again");
    });
    let ran = elevated(&shell);
    assert_eq!(
        ran[0].items,
        vec![Placed {
            source: a,
            folder: PathBuf::from(r"C:\pf"),
            landing: Landing::Replaces,
        }]
    );
}
