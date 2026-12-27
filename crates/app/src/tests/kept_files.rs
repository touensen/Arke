// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the files Arke keeps for the user (`json_store.rs`, `settings.rs`) while another
//! program holds them: nothing in them is lost.

use std::fs::File;
use std::os::windows::fs::OpenOptionsExt as _;

use super::*;
use crate::folder_views::{FolderView, FolderViewStore, Picked};
use crate::json_store;
use crate::saved_workspaces::WorkspaceStore;
use crate::search_history::SearchHistory;
use crate::settings::SettingsStore;
use crate::shelf::ShelfStore;

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

/// Opens the file at `path` as a program that shares it with no one does.
fn hold(path: &Path) -> File {
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

/// Runs the app until `done`, which what happens on a thread of its own brings about.
fn run_until(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cx.update(&mut done) {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
}

fn holds(path: &Path, text: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|found| found.contains(text))
}

/// Adds something called `new` to the shelf and the folder views.
fn add_new(cx: &mut App) {
    ShelfStore::global(cx).update(cx, |s, cx| s.add([(p(r"C:\new.txt"), false)], cx));
    FolderViewStore::global(cx).update(cx, |s, cx| {
        let view = FolderView {
            view: crate::explorer::ViewMode::Icons,
            icons: crate::explorer::IconSize::default(),
            column: SortColumn::Name,
            ascending: true,
            then: std::array::from_fn(|_| None),
            picked: Picked::default(),
        };
        s.record(Path::new(r"C:\new"), view, cx);
    });
}

/// Every list another program holds at the start is read once it can be, and what changed
/// meanwhile is added to it.
#[gpui::test]
fn lists_held_at_the_start_keep_what_they_had(cx: &mut TestAppContext) {
    // The files are read on real threads.
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (
            "shelf.json",
            r#"{"version": 1, "items": [{"path": "C:\\old.txt"}]}"#,
        ),
        (
            "folder_views.json",
            r#"{"version": 1, "folders": [{"path": "C:\\old", "view": "icons", "sort_by": "name"}]}"#,
        ),
        (
            "workspaces.json",
            r#"{"version": 2, "workspaces": [{"name": "old", "tabs": [{"panes": ["C:\\a"]}]}]}"#,
        ),
        (
            "search_history.json",
            r#"{"version": 1, "items": [{"path": "C:\\old.txt", "weight": 1.0, "last": 4102444800}]}"#,
        ),
    ]
    .map(|(name, json)| {
        let path = dir.path().join(name);
        std::fs::write(&path, json).unwrap();
        (path, json)
    });
    let held = files.each_ref().map(|(path, _)| hold(path));
    let [shelf, views, workspaces, history] = files.each_ref().map(|(path, _)| Some(path.clone()));
    cx.update(|cx| {
        ShelfStore::init(shelf, cx);
        FolderViewStore::init(views, cx);
        add_new(cx);
        WorkspaceStore::init(workspaces, cx).update(cx, |s, cx| {
            let tabs = serde_json::json!([{"panes": ["C:\\a"]}]);
            let tabs = serde_json::from_value(tabs).unwrap();
            s.update(|w| w.save("new", tabs, 0), cx).unwrap();
        });
        SearchHistory::init(history, cx);
        SearchHistory::record(Path::new(r"C:\new.txt"), false, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    drop(held);
    for (path, before) in &files {
        assert_eq!(std::fs::read_to_string(path).unwrap(), *before);
    }
    for (path, _) in &files {
        run_until(cx, &format!("{} written", path.display()), |cx| {
            json_store::save_all(cx);
            holds(path, "new")
        });
        assert!(holds(path, "old"), "{} lost what it had", path.display());
    }
}

/// A change made right before Arke quits is in the files when it is gone.
#[gpui::test]
fn a_change_right_before_quitting_is_written(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let shelf = dir.path().join("shelf.json");
    let views = dir.path().join("folder_views.json");
    let written = shelf.clone();
    let shelf_store = cx.update(|cx| {
        FolderViewStore::init(Some(views.clone()), cx);
        ShelfStore::init(Some(shelf.clone()), cx)
    });
    // Written, so it was read.
    shelf_store.update(cx, |s, cx| s.add([(p(r"C:\first.txt"), false)], cx));
    run_until(cx, "both were read", |cx| {
        holds(&written, "first") && FolderViewStore::get(cx).is_some_and(FolderViewStore::loaded)
    });
    cx.update(add_new);
    cx.quit();
    // Quitting waits for the writing threads, but not under a test's clock.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(holds(&shelf, "new.txt") && holds(&views, "new")) {
        assert!(Instant::now() < deadline, "never written");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(holds(&shelf, "first.txt"));
}

/// A settings file another program holds at the start: the windows say that nothing is saved,
/// a change doesn't touch the file, not even one Arke makes by itself, and the user's settings are
/// used once it can be read.
#[gpui::test]
fn settings_held_at_the_start_are_used_later_and_never_lost(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let saved = r#"{"version": 4, "show_hidden": true, "pinned": ["C:\\mine"]}"#;
    std::fs::write(&path, saved).unwrap();
    let held = hold(&path);
    let store = cx.update(|cx| SettingsStore::init(Some(path.clone()), cx));
    run_until(cx, "the note", |cx| store.read(cx).unsaved_note);
    store.update(cx, |s, cx| {
        assert!(!s.loaded && !s.first_run && !s.settings.show_hidden);
        s.update(|st| st.whats_new_seen = Some("0.15.0".into()), cx);
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    drop(held);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    run_until(cx, "the settings were read", |cx| {
        crate::session_state::save_soon(cx);
        store.read(cx).loaded
    });
    store.update(cx, |s, cx| {
        assert!(!s.unsaved_note && !s.first_run && s.settings.show_hidden);
        s.update(|st| st.show_extensions = !st.show_extensions, cx);
    });
    run_until(cx, "the next change is written", |_| {
        holds(&path, "show_extensions")
    });
    assert!(holds(&path, r"C:\\mine"));
}
