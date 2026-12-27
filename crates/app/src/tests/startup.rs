// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: starting up: restored sessions and how the cold start is timed.

use super::*;

#[gpui::test]
fn restores_last_session_tabs(cx: &mut TestAppContext) {
    use crate::settings::{Session, SessionTab};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
        crate::workspace::bind_keys(cx);
    });
    let session = Session {
        workspace: None,
        split: None,
        tabs: vec![
            SessionTab {
                panes: vec![PathBuf::from(r"C:\t")],
                active_pane: 0,
                ratio: 0.5,
                pinned: true,
                name: None,
                synced: false,
                home: false,
                page: None,
                expanded: Vec::new(),
                searches: Vec::new(),
                other: serde_json::Map::new(),
            },
            SessionTab {
                panes: vec![PathBuf::from(r"C:\t\one"), PathBuf::from(r"C:\t\two")],
                active_pane: 0,
                ratio: 0.3,
                pinned: false,
                name: None,
                synced: true,
                home: false,
                page: None,
                expanded: Vec::new(),
                searches: Vec::new(),
                other: serde_json::Map::new(),
            },
        ],
        active: 1,
        other: serde_json::Map::new(),
    };
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let restore = session.clone();
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            PathBuf::from(r"C:\t"),
            false,
            Some(restore),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(ws.active, 1, "last active tab should be restored");
        assert_eq!(
            ws.active_pane(),
            0,
            "active side of the split should be restored"
        );
        let panes: Vec<_> = ws
            .pane_views()
            .iter()
            .map(|v| v.read(cx).display_path().map(Path::to_path_buf))
            .collect();
        assert_eq!(
            panes,
            [
                Some(PathBuf::from(r"C:\t\one")),
                Some(PathBuf::from(r"C:\t\two"))
            ]
        );
        assert_eq!(
            ws.session_snapshot(cx),
            session,
            "snapshot should match the restored session"
        );
    });
}

/// A window closed while Home showed comes back on Home, over the folder it was opened from (#98).
#[gpui::test]
fn restores_home_from_the_last_session(cx: &mut TestAppContext) {
    use crate::settings::{Session, SessionTab};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one")]);
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
        crate::workspace::bind_keys(cx);
    });
    let session = Session {
        workspace: None,
        split: None,
        tabs: vec![SessionTab {
            panes: vec![PathBuf::from(r"C:\t")],
            active_pane: 0,
            ratio: 0.5,
            pinned: false,
            name: None,
            synced: false,
            home: true,
            page: None,
            expanded: Vec::new(),
            searches: Vec::new(),
            other: serde_json::Map::new(),
        }],
        active: 0,
        other: serde_json::Map::new(),
    };
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let restore = session.clone();
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            PathBuf::from(r"C:\t"),
            false,
            Some(restore),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(
        shown_page(cx),
        Some(rust_i18n::t!("home.title").into_owned()),
        "it opens on Home"
    );
    assert_eq!(ws.update(cx, |ws, cx| ws.session_snapshot(cx)), session);
    // Back (the mouse button, over the sidebar) shows the folder under it, which the session no
    // longer marks as Home.
    cx.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
        position: gpui::point(gpui::px(8.), gpui::px(300.)),
        modifiers: gpui::Modifiers::none(),
        click_count: 1,
    });
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None);
    assert!(!ws.update(cx, |ws, cx| ws.session_snapshot(cx)).tabs[0].home);
}

/// Only the window created with the process start time is a cold start, and only once. Any other
/// (a window opened later) would log hours as a cold start.
#[gpui::test]
fn only_the_process_start_window_is_a_cold_start(cx: &mut TestAppContext) {
    use crate::explorer::claim_cold_start;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 3);
    let process_start = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
    crate::explorer::mark_process_start(process_start);
    let (later, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\home");
    wait_until(cx, &later, "load C:\\home", loaded(r"C:\home"));
    assert_eq!(
        later.update(cx, |v, _| v.metrics.clock),
        StartClock::Untimed
    );
    assert!(!claim_cold_start(Instant::now()), "another time");
    assert!(claim_cold_start(process_start));
    assert!(!claim_cold_start(process_start), "once only");
}

/// A restored session whose active tab isn't the first: the cold start is timed on the tab that
/// is shown. The first tab may only be drawn hours later, when it is clicked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_cold_start_is_timed_on_the_tab_shown(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 3);
    fs.insert_many(r"C:\b", 4);
    let session = crate::settings::Session {
        workspace: None,
        split: None,
        tabs: vec![saved_tab(r"C:\a", false), saved_tab(r"C:\b", false)],
        active: 1,
        other: serde_json::Map::new(),
    };
    let process_start = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    let (ws, cx) = cold_window(cx, fs, session, process_start, None);
    cx.run_until_parked();
    let tabs: Vec<_> = ws.update(cx, |ws, _| ws.tab_views().cloned().collect());
    let clock =
        |tab: &Entity<Explorer>, cx: &mut VisualTestContext| tab.update(cx, |v, _| v.metrics.clock);
    assert_eq!(
        clock(&tabs[0], cx),
        StartClock::Untimed,
        "the hidden first tab"
    );
    assert_eq!(
        clock(&tabs[1], cx),
        StartClock::Cold(process_start),
        "the tab on screen"
    );
}

/// Started on Home: no folder is on screen, so no folder's first frame is a cold start.
#[gpui::test]
fn a_folder_under_home_is_not_a_cold_start(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 3);
    let session = crate::settings::Session {
        workspace: None,
        split: None,
        tabs: vec![saved_tab(r"C:\a", true)],
        active: 0,
        other: serde_json::Map::new(),
    };
    let process_start = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    let (ws, cx) = cold_window(cx, fs, session, process_start, None);
    cx.run_until_parked();
    let pane = ws.update(cx, |ws, _| ws.tab_views().next().cloned().unwrap());
    assert_eq!(pane.update(cx, |v, _| v.metrics.clock), StartClock::Untimed);
}

/// #343: the folder the first frame waited for never finished, and another one was opened later:
/// that listing isn't the start's, so it isn't logged as the cold start's first full listing
/// (the log said 703657 ms).
#[gpui::test]
fn a_later_folder_is_not_the_cold_starts_listing(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 3);
    fs.insert_many(r"C:\b", 4);
    fs.hang(r"C:\a");
    let session = crate::settings::Session {
        workspace: None,
        split: None,
        tabs: vec![saved_tab(r"C:\a", false)],
        active: 0,
        other: serde_json::Map::new(),
    };
    let process_start = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    let (ws, cx) = cold_window(cx, Arc::clone(&fs), session, process_start, None);
    cx.run_until_parked();
    let pane = ws.update(cx, |ws, _| ws.tab_views().next().cloned().unwrap());
    assert_eq!(
        pane.update(cx, |v, _| v.metrics.clock),
        StartClock::Cold(process_start)
    );
    pane.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), NavKind::New, cx);
    });
    wait_until(cx, &pane, "b listed", loaded(r"C:\b"));
    cx.run_until_parked();
    let (clock, first) = pane.update(cx, |v, _| (v.metrics.clock, v.metrics.first_listing));
    fs.release_all();
    assert!(first.is_some(), "the listing is noted");
    assert_eq!(clock, StartClock::Untimed, "but not as the cold start's");
}

/// A window the resident Arke opens on request, hours after it started: not a cold start, and
/// its first frame is timed from when the request arrived.
#[gpui::test]
fn a_window_opened_on_request_is_timed_from_the_request(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 3);
    let session = crate::settings::Session {
        workspace: None,
        split: None,
        tabs: vec![saved_tab(r"C:\a", false)],
        active: 0,
        other: serde_json::Map::new(),
    };
    let hours_ago = Instant::now().checked_sub(Duration::from_hours(2)).unwrap();
    crate::explorer::mark_process_start(hours_ago);
    // The client that asked was launched a moment ago.
    let launched = Instant::now()
        .checked_sub(Duration::from_millis(50))
        .unwrap();
    let received = Instant::now();
    let (ws, cx) = cold_window(cx, fs, session, launched, Some(received));
    cx.run_until_parked();
    let pane = ws.update(cx, |ws, _| ws.tab_views().next().cloned().unwrap());
    let (clock, first) = pane.update(cx, |v, _| (v.metrics.clock, v.metrics.clock_first_frame));
    assert_eq!(clock, StartClock::Request(received));
    let first = first.expect("first frame timed");
    assert!(first < Duration::from_secs(60), "{first:?}");
}
