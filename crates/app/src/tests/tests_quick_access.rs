// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the Quick Access sync (`quick_access.rs`, #45): the background read, the
//! favorites it adds to, and the pause between reads.

use std::time::{Duration, Instant};

use gpui::TestAppContext;

use super::*;
use crate::settings::{Settings, SettingsStore};

fn p(name: &str) -> PathBuf {
    PathBuf::from(r"C:\w").join(name)
}

fn current(cx: &mut TestAppContext) -> Settings {
    cx.update(|cx| SettingsStore::global(cx).read(cx).settings.clone())
}

/// The places read: Desktop, one of the default tiles.
fn places() -> Vec<crate::shell::Place> {
    vec![crate::shell::Place {
        label: "Desktop".into(),
        path: p("Desktop"),
        kind: crate::shell::PlaceKind::Folder(crate::shell::KnownFolder::Desktop),
    }]
}

/// Starts a read with the settings marked as read from the file.
fn refresh(cx: &mut TestAppContext, shell: &Arc<FakeShell>) {
    refresh_with(cx, shell, places());
}

fn refresh_with(cx: &mut TestAppContext, shell: &Arc<FakeShell>, places: Vec<crate::shell::Place>) {
    // The read runs on a thread of its own, like the real one.
    cx.executor().allow_parking();
    let shell: Arc<dyn Shell> = Arc::<FakeShell>::clone(shell);
    cx.update(|cx| {
        SettingsStore::global(cx).update(cx, SettingsStore::mark_loaded);
        crate::quick_access::refresh(&shell, places, cx);
    });
}

/// Before the places are read, the default tiles aren't known: Windows' pin of Desktop would be
/// listed again under its tile. The read waits for them.
#[gpui::test]
fn the_sync_waits_for_the_places(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = Some(vec![p("Desktop"), p("a")]);
    refresh_with(cx, &shell, Vec::new());
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(current(cx).quick_access_seen, None, "not read yet");
    refresh(cx, &shell);
    settle(cx, |st| st.quick_access_seen.is_some());
    assert_eq!(
        current(cx).pinned,
        vec![p("a")],
        "Desktop is a tile already"
    );
}

/// Lets the read thread and the update that follows it finish.
fn settle(cx: &mut TestAppContext, done: impl Fn(&Settings) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(&current(cx)) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for the sync");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn pins_from_windows_become_favorites(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = Some(vec![p("a")]);
    refresh(cx, &shell);
    settle(cx, |st| st.quick_access_seen.is_some());
    let st = current(cx);
    // Into the list under the tiles (#486).
    assert_eq!(st.pinned, vec![p("a")]);
    assert!(!st.tiles(&[]).contains(&p("a")));
    assert_eq!(st.quick_access_seen, Some(vec![p("a")]));
}

#[gpui::test]
fn an_unreadable_quick_access_changes_nothing(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = None;
    refresh(cx, &shell);
    // The read ends, then a later one is allowed to start again only after the pause.
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    let st = current(cx);
    assert_eq!(st.quick_access_seen, None);
    assert_eq!(st.favorites, None);
}

#[gpui::test]
fn reads_are_not_repeated_within_the_pause(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = Some(vec![p("a")]);
    refresh(cx, &shell);
    settle(cx, |st| st.quick_access_seen.is_some());

    *shell.quick_access.lock() = Some(vec![p("a"), p("b")]);
    refresh(cx, &shell);
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert!(!current(cx).is_pinned(&p("b"), &[]), "too soon");
}

/// A command of Windows' menu may have pinned a folder: the pins are read again at once, not
/// only when the window is activated (#1735).
#[gpui::test]
fn a_command_of_the_windows_menu_reads_again_at_once(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = Some(vec![p("a")]);
    refresh(cx, &shell);
    settle(cx, |st| st.quick_access_seen.is_some());

    *shell.quick_access.lock() = Some(vec![p("a"), p("b")]);
    cx.executor().allow_parking();
    let dynamic: Arc<dyn Shell> = Arc::<FakeShell>::clone(&shell);
    cx.update(|cx| crate::quick_access::refresh_after_command(&dynamic, places(), cx));
    settle(cx, |st| st.is_pinned(&p("b"), &[]));
}
