// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for how the notice toast closes by itself (#887): after its usual time, also the
//! second time the same text is shown, with animations on or off, and only after the pointer has
//! left it.

use std::time::Duration;

use gpui::Modifiers;

use super::*;

const TEXT: &str = "Moved to Recycle Bin";

fn show(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    view.update(cx, |v, cx| {
        v.notice.text = Some(TEXT.to_owned());
        cx.notify();
    });
    cx.run_until_parked();
}

fn wait(cx: &mut VisualTestContext, secs: u64) {
    cx.executor().advance_clock(Duration::from_secs(secs));
    cx.run_until_parked();
}

fn shown(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.notice.text.is_some())
}

/// The notice closes after its time, and showing the same text again later (deleting a second
/// file) closes it again: the finished countdown used to be remembered, so the second notice never
/// got a timer and stayed for good.
#[gpui::test]
fn the_same_notice_closes_every_time_it_is_shown(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\nt", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\nt");
    wait_until(cx, &view, "load", loaded(r"C:\nt"));
    for round in 1..=3 {
        show(&view, cx);
        assert!(shown(&view, cx), "round {round}: shown");
        wait(cx, 3);
        assert!(shown(&view, cx), "round {round}: still up after 3 s");
        wait(cx, 3);
        assert!(!shown(&view, cx), "round {round}: closed by itself");
    }
}

/// A second notice with the same words while the first still counts down (two deletes a few
/// seconds apart) counts down from the start: its Undo gets its whole time, not what the first one
/// left.
#[gpui::test]
fn a_second_notice_with_the_same_words_counts_from_the_start(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\nt", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\nt");
    wait_until(cx, &view, "load", loaded(r"C:\nt"));
    show(&view, cx);
    wait(cx, 4);
    show(&view, cx);
    wait(cx, 4);
    assert!(
        shown(&view, cx),
        "8 s after the first, 4 s after the second: still up"
    );
    wait(cx, 2);
    assert!(!shown(&view, cx), "closed 5 s after the second");
}

/// With animations off (Windows' "Show animations" off) the notice still closes.
#[gpui::test]
fn the_notice_closes_with_animations_off(cx: &mut TestAppContext) {
    crate::motion::force_for_test(false);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\nt", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\nt");
    wait_until(cx, &view, "load", loaded(r"C:\nt"));
    show(&view, cx);
    // No frame is drawn while it waits: the countdown does not depend on one.
    wait(cx, 6);
    assert!(!shown(&view, cx));
}

/// With animations on it closes too, and its fading ghost goes away after the fade.
#[gpui::test]
fn the_notice_closes_with_animations_on(cx: &mut TestAppContext) {
    crate::motion::force_for_test(true);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\nt", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\nt");
    wait_until(cx, &view, "load", loaded(r"C:\nt"));
    show(&view, cx);
    wait(cx, 6);
    assert!(!shown(&view, cx));
    wait(cx, 1);
    assert!(view.update(cx, |v, _| v.notice.toast.closing.is_none()));
    crate::motion::force_for_test(false);
}

/// The countdown waits while the pointer is on the notice and starts over when it leaves.
#[gpui::test]
fn the_notice_waits_for_the_pointer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\nt", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\nt");
    wait_until(cx, &view, "load", loaded(r"C:\nt"));
    show(&view, cx);
    let on = cx
        .debug_bounds("toast-notice-text")
        .expect("the notice is drawn")
        .center();
    cx.simulate_mouse_move(on, None, Modifiers::none());
    cx.run_until_parked();
    wait(cx, 30);
    assert!(shown(&view, cx), "kept while the pointer is on it");
    cx.simulate_mouse_move(
        gpui::point(gpui::px(2.), gpui::px(2.)),
        None,
        Modifiers::none(),
    );
    cx.run_until_parked();
    wait(cx, 3);
    assert!(
        shown(&view, cx),
        "the time starts over when the pointer leaves"
    );
    wait(cx, 3);
    assert!(!shown(&view, cx), "and then it closes");
}

/// A press on the notice is the notice's: it doesn't go through to the list (and its scroll bars)
/// under it. With "double-click empty space to go up" on, a quick second press there went up a
/// folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_press_on_the_notice_does_not_reach_the_list_under_it(cx: &mut TestAppContext) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("child")]);
    fs.insert_many(r"C:\p\child", 2);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\p\child");
    wait_until(cx, &view, "load", loaded(r"C:\p\child"));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.double_click_up = true, cx));
    });
    show(&view, cx);
    let at = cx
        .debug_bounds("toast-notice-text")
        .expect("the notice is drawn")
        .center();
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    assert!(list.contains(&at), "the notice is over the list: {list:?}");
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
        });
    }
    // Long enough for a folder opened by mistake to be listed.
    let until = std::time::Instant::now() + Duration::from_secs(1);
    while std::time::Instant::now() < until && view.update(cx, |v, _| loaded(r"C:\p\child")(v)) {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        view.update(cx, |v, _| loaded(r"C:\p\child")(v)),
        "the pane stays in its folder"
    );
}
