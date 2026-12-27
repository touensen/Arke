// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for items that don't fit the Recycle Bin: Arke asks about them before anything of the
//! delete moves (#1132), instead of Windows asking behind the window.

use super::*;
use crate::op_center::{Job, JobState, OpCenter};
use crate::shell::BinAnswer;

/// `C:\tb` with `names`, all deleted at once, of which `over` don't fit the Recycle Bin. Returns
/// once Arke asks, with nothing deleted.
fn delete_all<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
    names: &[&str],
    over: &[&str],
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    let dir = Path::new(r"C:\tb");
    fs.insert_dir(dir, names.iter().map(|name| file(name, 1)).collect());
    apply_to_fake_fs(&fs, shell);
    shell.fail_delete.lock().extend(
        over.iter()
            .map(|name| (dir.join(name), FailReason::TooBigForBin, Vec::new())),
    );
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(shell), r"C:\tb");
    wait_until(cx, &view, "load", loaded(r"C:\tb"));
    wait_watcher(&fs, dir);

    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "Arke asks", |v| v.confirm_title().is_some());
    let ops = shell.ops();
    assert!(
        ops.is_empty(),
        "nothing is deleted before the answer: {ops:?}"
    );
    (view, cx)
}

/// Twenty names, of which the last eleven are the ones that don't fit.
fn twenty() -> Vec<String> {
    (0..20).map(|i| format!("f{i:02}.bin")).collect()
}

/// [`delete_all`] of the [`twenty`].
fn delete_twenty<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let names = twenty();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    delete_all(cx, shell, &names, &names[9..])
}

fn delete<S: AsRef<str>>(names: &[S], recycle: bool) -> FileOp {
    let dir = Path::new(r"C:\tb");
    FileOp::Delete {
        paths: names.iter().map(|name| dir.join(name.as_ref())).collect(),
        recycle,
    }
}

fn answer(view: &Entity<Explorer>, cx: &mut VisualTestContext, answer: BinAnswer) {
    cx.update(|window, cx| view.update(cx, |v, cx| v.answer_bin(answer, window, cx)));
}

/// The delete and what follows it are over, and nothing more is asked.
fn over(view: &Entity<Explorer>, cx: &mut VisualTestContext, left: &[String]) {
    wait_until(cx, view, "the delete is over", |v| {
        v.running.count() == 0 && v.confirm_title().is_none() && names(v) == left
    });
}

/// The rows of the operation center: what they say they do.
fn rows(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| OpCenter::jobs(cx).iter().map(Job::title).collect())
}

/// #1132: the nine that fit were in the bin before Arke asked about the rest, so whoever said no
/// had half of them deleted. The question comes first, and Cancel leaves all twenty.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cancelling_when_some_dont_fit_deletes_nothing(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_twenty(cx, &shell);

    cx.simulate_keystrokes("escape");
    over(&view, cx, &twenty());
    let ops = shell.ops();
    assert!(ops.is_empty(), "nor after a no: {ops:?}");
    view.update(cx, |v, _| {
        assert_eq!(v.error, None);
        assert!(v.too_big_ask.is_none(), "not asked again");
    });
    cx.update(|_, cx| {
        let jobs = OpCenter::jobs(cx);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].state, JobState::Cancelled);
    });
}

/// The question says how many stay and how many go, and while it is up the card says that it
/// waits.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_question_counts_both_kinds(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_twenty(cx, &shell);
    let body = view.update(cx, |v, _| v.confirm_body()).unwrap();
    assert_eq!(
        body,
        "11 of the 20 items don't fit, so they can only be deleted permanently. This can't be \
         undone. The other 9 items go to the Recycle Bin."
    );
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("confirm.bin_some_title"))
        );
        assert_eq!(
            v.confirm_ok_label().as_deref(),
            Some(&*t!("confirm.bin_all"))
        );
    });
    // Three by name, one under the other, then how many more.
    let rows = [
        "confirm-bin-item-0",
        "confirm-bin-item-1",
        "confirm-bin-item-2",
        "confirm-bin-more",
    ]
    .map(|row| {
        cx.debug_bounds(row)
            .unwrap_or_else(|| panic!("{row} is drawn"))
    });
    assert!(rows.is_sorted_by(|a, b| a.bottom() <= b.top()), "{rows:?}");
    assert!(cx.debug_bounds("confirm-bin-item-3").is_none());
    // A file says how large it is, at the end of its row; all of it in one frame.
    let frame = cx.debug_bounds("confirm-bin-items").expect("the frame");
    let size = cx.debug_bounds("confirm-bin-size-0").expect("its size");
    assert!(rows[0].contains(&size.center()), "{size:?} in {rows:?}");
    assert!(size.right() <= frame.right() && rows[3].bottom() <= frame.bottom());
    let detail = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().detail());
    assert_eq!(detail, t!("ops.state_asking"));
    answer(&view, cx, BinAnswer::Cancel);
    over(&view, cx, &twenty());
}

/// When none of several fits, only Cancel and the permanent delete are offered.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn with_nothing_that_fits_there_are_two_answers(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let names = ["a.iso", "b.iso", "c.iso"];
    let (view, cx) = delete_all(cx, &shell, &names, &names);
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_body().as_deref(),
            Some(&*t!("confirm.bin_none", count = "3"))
        );
        assert_eq!(v.confirm_ok_label().as_deref(), Some(&*t!("recycle.purge")));
    });
    assert!(cx.debug_bounds("confirm-between").is_none());
    assert!(cx.debug_bounds("confirm-bin-item-2").is_some());
    assert!(cx.debug_bounds("confirm-bin-more").is_none());
    cx.simulate_keystrokes("right enter");
    over(&view, cx, &[]);
    assert_eq!(shell.ops(), [delete(&names, false)]);
}

/// While the question is up nothing is done yet, and the card's bar says so: it is empty. It was
/// drawn a third full, as for work of an unknown length.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_card_is_empty_while_it_asks(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_twenty(cx, &shell);
    cx.executor()
        .advance_clock(crate::op_center::TOAST_DELAY + Duration::from_millis(50));
    cx.run_until_parked();
    let bar = cx.debug_bounds("toast-bar").expect("the card is up");
    assert_eq!(bar.size.width, gpui::px(0.));
    answer(&view, cx, BinAnswer::Cancel);
    over(&view, cx, &twenty());
}

/// The dialog opens on Cancel, as nothing it offers can be undone and nobody asked for it: Enter
/// right after Delete deletes nothing, nor does Enter with the keyboard on the panel, and Y isn't
/// an answer.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_is_a_no(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_twenty(cx, &shell);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.confirm_title().is_some()),
        "still asking"
    );
    cx.simulate_keystrokes("enter");
    over(&view, cx, &twenty());
    assert!(shell.ops().is_empty());

    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "asks again", |v| v.confirm_title().is_some());
    let button = cx.debug_bounds("confirm-ok").expect("the button is drawn");
    // Under the buttons, on the panel: the keyboard goes to the panel itself.
    let under = gpui::point(button.origin.x, button.bottom() + gpui::px(4.));
    cx.simulate_click(under, gpui::Modifiers::none());
    cx.simulate_keystrokes("enter");
    over(&view, cx, &twenty());
    assert!(shell.ops().is_empty());
}

/// "Only what fits": the nine are recycled, the rest stays, and nothing more is asked. The notice
/// and the row count what went, and Ctrl+Z brings back just that.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn only_what_fits_leaves_the_rest(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_twenty(cx, &shell);
    // From Cancel to the button beside it.
    cx.simulate_keystrokes("right enter");
    let names = twenty();
    over(&view, cx, &names[9..]);
    assert_eq!(shell.ops(), [delete(&names[..9], true)]);
    view.update(cx, |v, _| {
        assert_eq!(v.notice.text.as_deref(), Some(&*tn!("notice.recycled", 9)));
        assert_eq!(v.error, None);
        assert_eq!(selected_names(v), names[9..], "what stays, stays selected");
    });
    let row = t!("ops.recycle_many", name = "f00.bin", count = "9").into_owned();
    assert_eq!(rows(cx), [row]);

    cx.simulate_keystrokes("ctrl-z");
    wait_shell_in(cx, "undone", || !shell.undone.lock().is_empty());
    assert!(
        matches!(&shell.undone.lock()[..], [crate::shell::Undo::PutBack(items)] if items.len() == 9)
    );
}

/// "All": what fits goes to the bin first, then exactly the rest is deleted permanently, with no
/// second question. Each has its own row, and the notice with Undo counts only what can be undone.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn all_recycles_what_fits_and_deletes_the_rest(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_twenty(cx, &shell);
    answer(&view, cx, BinAnswer::All);
    over(&view, cx, &[]);
    let names = twenty();
    assert_eq!(
        shell.ops(),
        [delete(&names[..9], true), delete(&names[9..], false)]
    );
    view.update(cx, |v, _| {
        assert_eq!(v.notice.text.as_deref(), Some(&*tn!("notice.recycled", 9)));
        assert_eq!(v.error, None);
    });
    let verb = t!("op.delete_permanently");
    assert_eq!(
        rows(cx),
        [
            t!("ops.recycle_many", name = "f00.bin", count = "9").into_owned(),
            t!(
                "ops.subject_many",
                op = verb,
                name = "f09.bin",
                count = "11"
            )
            .into_owned(),
        ]
    );
}

/// One item too big by itself: the question names it, and only its permanent delete is listed
/// after a yes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn one_item_too_big_is_asked_about_and_deleted(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_all(cx, &shell, &["big.iso"], &["big.iso"]);
    let body = view.update(cx, |v, _| v.confirm_body()).unwrap();
    assert_eq!(body, t!("confirm.too_big_one", name = "big.iso"));
    assert!(
        cx.debug_bounds("confirm-bin-item-0").is_none(),
        "named in the sentence already"
    );
    // From Cancel to the button that deletes.
    cx.simulate_keystrokes("tab enter");
    over(&view, cx, &[]);
    assert_eq!(shell.ops(), [delete(&["big.iso"], false)]);
    let row = t!(
        "ops.subject_one",
        op = t!("op.delete_permanently"),
        name = "big.iso"
    )
    .into_owned();
    assert_eq!(rows(cx), [row]);
}

/// Too big and in use in the same delete: the big one is asked about, and the in-use one still
/// gets its error toast with Retry (for it alone).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn too_big_and_in_use_ask_for_one_and_report_the_other(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let locked = PathBuf::from(r"C:\tb\locked.docx");
    shell
        .fail_delete
        .lock()
        .push((locked.clone(), FailReason::InUse, Vec::new()));
    let names = ["a.txt", "big.iso", "locked.docx"];
    let (view, cx) = delete_all(cx, &shell, &names, &["big.iso"]);
    answer(&view, cx, BinAnswer::All);
    over(&view, cx, &["locked.docx".to_owned()]);
    assert_eq!(
        shell.ops(),
        [
            delete(&["a.txt", "locked.docx"], true),
            delete(&["big.iso"], false)
        ]
    );
    view.update(cx, |v, _| {
        let error = v.error.clone().expect("the in-use item's toast");
        assert!(
            error.contains(&*t!("fail.in_use", name = "locked.docx")),
            "{error}"
        );
        assert!(!error.contains("big.iso"), "{error}");
        assert_eq!(
            v.error_action,
            Some(crate::explorer::ErrorAction::RetryOp(Box::new(
                FileOp::Delete {
                    paths: vec![locked],
                    recycle: true,
                }
            )))
        );
    });
}

/// Cancel on the delete's card closes the question, as a no.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cancelling_the_card_closes_the_question(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = delete_twenty(cx, &shell);
    let progress = cx.update(|_, cx| Arc::clone(&OpCenter::jobs(cx).last().unwrap().progress));
    progress.request_cancel();
    over(&view, cx, &twenty());
    assert!(shell.ops().is_empty());
}

/// An item found too big only once it was its turn (the bin's settings changed since) is kept back
/// and asked about then.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_item_kept_back_after_all_is_asked_about_then(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.weighs_late.store(true, Ordering::Relaxed);
    let fs = FakeFs::new();
    let dir = Path::new(r"C:\tb");
    fs.insert_dir(dir, vec![file("a.txt", 1), file("big.iso", 1)]);
    apply_to_fake_fs(&fs, &shell);
    shell
        .fail_delete
        .lock()
        .push((dir.join("big.iso"), FailReason::TooBigForBin, Vec::new()));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\tb");
    wait_until(cx, &view, "load", loaded(r"C:\tb"));
    wait_watcher(&fs, dir);
    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "recycled, and Arke asks", |v| {
        v.running.count() == 0 && v.confirm_title().is_some() && names(v) == ["big.iso"]
    });
    let body = view.update(cx, |v, _| v.confirm_body()).unwrap();
    assert!(
        body.contains(&*t!("confirm.too_big_one", name = "big.iso")),
        "{body}"
    );
    cx.simulate_keystrokes("escape");
    over(&view, cx, &["big.iso".to_owned()]);
    assert_eq!(shell.ops().len(), 1, "nothing else runs");
}

/// #2143: an item no Recycle Bin takes, as only trying it tells (a phone's folder), is asked about
/// like one on a drive without a bin instead of failing, and nothing is deleted on a no.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_item_no_bin_takes_is_asked_about(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let fs = FakeFs::new();
    let dir = Path::new(r"C:\tb");
    fs.insert_dir(dir, vec![file("photo.jpg", 1)]);
    apply_to_fake_fs(&fs, &shell);
    shell
        .fail_delete
        .lock()
        .push((dir.join("photo.jpg"), FailReason::NoRecycleBin, Vec::new()));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\tb");
    wait_until(cx, &view, "load", loaded(r"C:\tb"));
    wait_watcher(&fs, dir);
    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "Arke asks", |v| {
        v.running.count() == 0 && v.confirm_title().is_some()
    });
    view.update(cx, |v, _| {
        let body = v.confirm_body().unwrap();
        assert!(
            body.contains(&*t!("confirm.no_bin_one", name = "photo.jpg")),
            "{body}"
        );
        assert_eq!(v.error, None, "asked, not reported");
    });
    cx.simulate_keystrokes("escape");
    over(&view, cx, &["photo.jpg".to_owned()]);
    assert_eq!(shell.ops(), [delete(&["photo.jpg"], true)]);
}
