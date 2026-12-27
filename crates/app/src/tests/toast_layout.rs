// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for how a toast lays out its message and buttons: a message too long to sit beside
//! its buttons gets the toast's whole width with the buttons on a line below, and a short notice
//! keeps its buttons beside it on one line; a progress toast keeps its text on one line.

use gpui::{Bounds, Pixels, px};

use super::*;

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"))
}

/// The error for an archive Arke can't read has two buttons, which used to share the message's
/// row and leave it a narrow column clamped at four lines ("…WavPack, which Ar"). The buttons now
/// move below and the message spans the toast. "Copied" keeps Close beside it, one line tall.
#[gpui::test]
fn a_long_error_gets_the_whole_width_and_a_short_notice_stays_on_one_line(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\tl", vec![file("wavpack.zip", 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\tl");
    wait_until(cx, &view, "load", loaded(r"C:\tl"));
    view.update(cx, |v, cx| {
        v.notice.text = Some("Copied".to_owned());
        v.error = Some(
            "Couldn't extract wavpack.zip: Compressed with WavPack, which Arke can't read"
                .to_owned(),
        );
        v.error_action = Some(crate::explorer::ErrorAction::OpenDefault(PathBuf::from(
            r"C:\tl\wavpack.zip",
        )));
        cx.notify();
    });
    cx.run_until_parked();

    let notice = bounds(cx, "toast-notice-text");
    let notice_close = bounds(cx, "toast-notice-action-0");
    assert!(
        notice_close.left() >= notice.right() && notice_close.top() < notice.bottom(),
        "Close beside the notice: {notice:?} / {notice_close:?}"
    );
    assert!(
        notice.size.height < notice_close.size.height * 2.,
        "one line: {notice:?}"
    );

    let text = bounds(cx, "toast-error-text");
    let open = bounds(cx, "toast-error-action-0");
    let close = bounds(cx, "toast-error-action-1");
    assert!(
        open.top() >= text.bottom() && close.top() >= text.bottom(),
        "the buttons are below the message: {text:?} / {open:?} / {close:?}"
    );
    assert!(
        text.left() < open.left() && text.right() >= close.right() - px(1.),
        "the message spans the toast above them: {text:?} / {open:?} / {close:?}"
    );
    assert!(close.left() > open.right(), "Close last, at the right");
    assert!(
        text.size.height > notice.size.height * 1.5,
        "the message wraps rather than running off: {text:?}"
    );
}

/// A progress toast keeps its text on one line, ending in "…" when it is too long for the toast,
/// with the icon on its middle (#403); the time left and speed have the line below to themselves,
/// and Cancel sits on the bar's line, at its end. It used to wrap to two lines with the icon and
/// Cancel off the text.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_progress_toast_keeps_its_text_on_one_line(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let shell = Arc::new(FakeShell::default());
    let release = super::quiet_toasts::hold_operations(&shell);
    let (view, cx) = super::quiet_toasts::start_paste(cx, &shell);
    // A count this long doesn't fit beside Cancel.
    view.update(cx, |v, cx| {
        let (progress, _) = v
            .running
            .progress
            .as_ref()
            .expect("the paste reports progress");
        progress.done.store(10u64.pow(18), Ordering::Relaxed);
        cx.notify();
    });
    cx.executor()
        .advance_clock(crate::op_center::TOAST_DELAY + std::time::Duration::from_millis(50));
    cx.run_until_parked();

    let text = bounds(cx, "toast-ops-text");
    let cancel = bounds(cx, "toast-ops-action-0");
    let under = bounds(cx, "toast-ops-under");
    assert!(
        text.size.height < cancel.size.height * 2.,
        "one line: {text:?} / {cancel:?}"
    );
    assert!(
        cancel.top() >= under.bottom() - px(0.5),
        "Cancel below the time left and speed: {under:?} / {cancel:?}"
    );
    let bar = bounds(cx, "toast-bar");
    assert!(
        (bar.center().y - cancel.center().y).abs() <= px(1.) && bar.right() < cancel.left(),
        "Cancel at the end of the bar's line: {bar:?} / {cancel:?}"
    );

    // The text opens the list of operations; Cancel only cancels.
    let open = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.ops_list.is_open());
    cx.simulate_click(text.center(), gpui::Modifiers::default());
    assert!(open(cx));
    cx.simulate_click(gpui::point(px(5.), px(5.)), gpui::Modifiers::default());
    assert!(!open(cx), "closed by a click elsewhere");
    let cancel = bounds(cx, "toast-ops-action-0");
    cx.simulate_click(cancel.center(), gpui::Modifiers::default());
    assert!(!open(cx));

    release.send(()).unwrap();
    wait_until(cx, &view, "copy done", |v| v.running.count() == 0);
}

/// How wide `text` is in the UI font at `size`.
fn text_width(cx: &mut VisualTestContext, text: &str, size: Pixels) -> Pixels {
    cx.update(|window, _| {
        let run = gpui::TextRun {
            len: text.len(),
            font: crate::theme::ui_font_at(gpui::FontWeight::NORMAL),
            color: gpui::Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(
                gpui::SharedString::from(text.to_owned()),
                size,
                &[run],
                None,
            )
            .width
    })
}

/// A paste's progress toast in every language: what is done stays whole across the toast, and the
/// time left and the speed get a smaller line of their own under it, beside Cancel, where the
/// longest they get fits whole. They were all on the one line, which was cut off
/// ("粘贴：已处理 226 项 · 每秒 68 MB · 剩余…"). The line under is there before they are known, so
/// the toast doesn't grow when they come or when the numbers change.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_progress_toast_gives_the_time_left_and_speed_a_line_of_their_own(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let shell = Arc::new(FakeShell::default());
    let release = super::quiet_toasts::hold_operations(&shell);
    let (view, cx) = super::quiet_toasts::start_paste(cx, &shell);
    let set_done = |view: &Entity<Explorer>, cx: &mut VisualTestContext, done: u64| {
        view.update(cx, |v, cx| {
            let (progress, _) = v
                .running
                .progress
                .as_ref()
                .expect("the paste reports progress");
            progress.done.store(done, Ordering::Relaxed);
            cx.notify();
        });
        cx.run_until_parked();
    };
    set_done(&view, cx, 3);
    cx.executor()
        .advance_clock(crate::op_center::TOAST_DELAY + std::time::Duration::from_millis(50));
    cx.run_until_parked();
    // The stack sits on the pane's bottom edge: a taller toast would start higher.
    let first = bounds(cx, "toast-ops-text");
    assert!(
        cx.debug_bounds("toast-ops-under").is_some(),
        "the line under is there"
    );

    let mut wrong = Vec::new();
    for locale in arke_lang::codes() {
        rust_i18n::set_locale(locale);
        set_done(&view, cx, 1_226);
        let text = bounds(cx, "toast-ops-text");
        let cancel = bounds(cx, "toast-ops-action-0");
        let under = bounds(cx, "toast-ops-under");
        // What is done: across the whole toast, on one line, and not cut (the text ends before
        // the room it has does, which ends where Cancel below it ends).
        if text.right() >= cancel.right() - px(0.5) {
            wrong.push(format!(
                "{locale}: what is done is cut: {text:?} / {cancel:?}"
            ));
        }
        if text.size.height >= cancel.size.height * 2. {
            wrong.push(format!("{locale}: what is done takes two lines"));
        }
        // Under it, a line to itself, one line tall, Cancel lower still by the bar; the toast as
        // tall as with three items done.
        if under.top() < text.bottom() - px(0.5) || cancel.top() < text.bottom() - px(0.5) {
            wrong.push(format!(
                "{locale}: not below: {under:?} / {cancel:?} / {text:?}"
            ));
        }
        if under.size.height >= text.size.height * 1.5 {
            wrong.push(format!(
                "{locale}: the line under takes two lines: {under:?}"
            ));
        }
        if (text.top() - first.top()).abs() >= px(0.5) {
            wrong.push(format!(
                "{locale}: the toast changed height: {text:?} / {first:?}"
            ));
        }
        // Under an hour left at the fastest speed fits that line whole; hours left at that speed
        // (terabytes) may end in "…".
        let longest = std::time::Duration::from_mins(50);
        let time = crate::op_center::duration_text(longest);
        let pace = [
            t!("ops.eta", time = time).into_owned(),
            t!(
                "ops.rate_bytes",
                size = arke_core::format::format_size(999 << 20)
            )
            .into_owned(),
        ]
        .join(&t!("ops.separator"));
        let room = under.size.width - (crate::theme::icon() + crate::theme::s_8());
        let wide = text_width(cx, &pace, crate::theme::fs_12());
        if wide > room {
            wrong.push(format!("{locale}: {pace:?} is {wide:?}, the line {room:?}"));
        }
    }
    rust_i18n::set_locale("en");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    release.send(()).unwrap();
    wait_until(cx, &view, "copy done", |v| v.running.count() == 0);
}
