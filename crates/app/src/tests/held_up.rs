// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a folder slow to open says why when its place knows (`explorer/held_up.rs`), the
//! tab can leave it, and leaving it gives up on it.

use arke_core::fs::HeldUp;

use super::*;

const PHONE: &str = "mtp://phone/Internal/DCIM";

/// A phone whose driver is reading it all again: after a second the status row says so instead
/// of only "Loading"; another folder opens meanwhile, and the phone's folder is given up on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_held_up_folder_says_why_and_is_given_up_on_when_left(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 3);
    fs.insert_many(r"C:\other", 5);
    fs.insert_dir(PHONE, vec![file("a.jpg", 100)]);
    fs.hang(PHONE);
    fs.hold_up(PHONE, Some(HeldUp::DeviceRereading));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\home");
    wait_until(cx, &view, "load C:\\home", loaded(r"C:\home"));
    let said = t!("info.device_rereading").into_owned();

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(PHONE), NavKind::New, cx);
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        assert!(v.show_loading);
        assert!(
            !v.info_parts(cx).contains(&said),
            "not asked within the first second"
        );
    });
    cx.executor().advance_clock(Duration::from_millis(700));
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        assert!(v.info_parts(cx).contains(&said), "{:?}", v.info_parts(cx));
    });
    assert!(fs.given_up().is_empty(), "still waited for");

    // The tab leaves: the other folder opens at once, and the phone's folder is given up on.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\other"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load C:\\other", loaded(r"C:\other"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs.given_up().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the phone's folder wasn't given up on"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fs.given_up(), [PathBuf::from(PHONE)]);
    view.update(cx, |v, cx| {
        assert!(!v.info_parts(cx).contains(&said));
    });
    fs.release_all();
}

/// A folder that is slow but says nothing of why shows only "Loading", and isn't given up on when
/// left: the place is asked, and nothing more happens.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_slow_folder_that_says_nothing_is_left_as_before(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 3);
    fs.insert_many(r"\\nas\share", 3);
    fs.hang(r"\\nas\share");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\home");
    wait_until(cx, &view, "load C:\\home", loaded(r"C:\home"));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\nas\share"), NavKind::New, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        assert_eq!(v.info_parts(cx), [t!("info.loading").into_owned()]);
    });
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\home"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load C:\\home", loaded(r"C:\home"));
    assert!(fs.given_up().is_empty());
    fs.release_all();
}
