// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the folder a window is asked to open on, which is listed while the window is
//! made (`explorer/ahead.rs`): listed once, shown as it would be otherwise, and nothing of it left
//! when the window goes.

use super::*;
use crate::explorer::ahead;
use crate::folder_views::{FolderView, FolderViewStore, Picked};
use crate::instance::OpenRequest;
use crate::settings::{Settings, SettingsStore};

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

/// The app with no window yet, its settings read; each request opens a window of its own.
fn app(cx: &mut TestAppContext, fs: &Arc<FakeFs>, f: impl FnOnce(&mut Settings)) -> Services {
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
        crate::workspace::bind_keys(cx);
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.settings.single_window = false;
            f(&mut store.settings);
            store.mark_loaded(cx);
        });
    });
    Services {
        fs: Arc::clone(fs) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    }
}

fn until(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(2));
        cx.run_until_parked();
    }
}

type Window = gpui::WindowHandle<Workspace>;

/// Another `arke.exe` asks for a window on `path`. Only what happens at once has happened when
/// this returns: no background result was taken in since.
fn open(cx: &mut TestAppContext, services: &Services, path: &str) -> (Window, Entity<Explorer>) {
    let request = OpenRequest {
        path: Some(p(path)),
        bench: None,
        bench_out: None,
        launched_unix_ms: 0,
        page: None,
        new_window: true,
        from_handler: false,
    };
    let before = cx.windows();
    let opened =
        cx.update(|cx| crate::open_request::handle_open(cx, services, request, Instant::now()));
    assert!(opened);
    newest(cx, &before)
}

/// The window that isn't one of `before`, and its list.
fn newest(cx: &mut TestAppContext, before: &[gpui::AnyWindowHandle]) -> (Window, Entity<Explorer>) {
    let window = cx
        .windows()
        .into_iter()
        .filter(|w| !before.contains(w))
        .find_map(|w| w.downcast::<Workspace>())
        .expect("a window of its own");
    let view = cx.update(|cx| window.read(cx).unwrap().active_view().clone());
    (window, view)
}

/// The request for `path` has come, and the folder is listed before there is a window.
fn listed_ahead(cx: &mut TestAppContext, services: &Services, path: &str) {
    cx.update(|cx| ahead::begin(Path::new(path), services, cx));
    until(cx, "the listing", |cx| cx.update(|cx| ahead::listed(cx)));
}

fn read<R>(cx: &mut TestAppContext, view: &Entity<Explorer>, f: impl FnOnce(&Explorer) -> R) -> R {
    cx.update(|cx| f(view.read(cx)))
}

/// Listed by the time the window is there, the folder is in the window's first frame, and it is
/// enumerated once.
#[gpui::test]
fn the_first_frame_has_the_list(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many("/a", 3);
    let services = app(cx, &fs, |_| {});
    listed_ahead(cx, &services, "/a");
    let (_, view) = open(cx, &services, "/a");
    let (listed, frames) = read(cx, &view, |v| {
        (v.metrics.first_listing.is_some(), v.metrics.frames)
    });
    assert!(listed, "the list was drawn");
    assert_eq!(frames, 1, "in the first frame");
    cx.run_until_parked();
    read(cx, &view, |v| {
        assert_eq!(v.current_path(), Some(Path::new("/a")));
        assert_eq!(names(v).len(), 3);
        assert_eq!(v.cursor, None, "nothing is selected");
        assert!(!v.nav_state().0, "nothing to go back to");
    });
    assert_eq!(fs.listings_of(Path::new("/a")), 1);
}

/// The window is there first: the listing under way goes on, and the folder is enumerated once.
#[gpui::test]
fn a_folder_still_being_read_is_not_read_again(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many("/a", 3);
    fs.hang("/a");
    let services = app(cx, &fs, |_| {});
    let (_, view) = open(cx, &services, "/a");
    cx.run_until_parked();
    assert!(read(cx, &view, |v| v.current_path().is_none()));
    fs.release(Path::new("/a"));
    until(cx, "the list", |cx| read(cx, &view, loaded("/a")));
    assert_eq!(fs.listings_of(Path::new("/a")), 1);
}

/// A file made after the folder was read and before the window was there shows up.
#[gpui::test]
fn a_change_before_the_window_is_there_shows_up(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many("/a", 1);
    let services = app(cx, &fs, |_| {});
    listed_ahead(cx, &services, "/a");
    until(cx, "the watch", |_| fs.watcher_count(Path::new("/a")) == 1);
    fs.add_file(Path::new("/a"), "early.txt", 1);
    fs.emit_changed(Path::new("/a"), &["early.txt"]);
    let (_, view) = open(cx, &services, "/a");
    until(cx, "the new file", |cx| {
        read(cx, &view, |v| names(v).contains(&"early.txt".to_owned()))
    });
    assert_eq!(
        fs.listings_of(Path::new("/a")),
        1,
        "as a change, not by listing the folder again"
    );
}

/// Whatever the settings and the view remembered for a folder say, the listing started ahead is
/// the one its pane asks for: every folder is enumerated once, and shown in that order.
#[gpui::test]
fn the_pane_asks_for_what_was_listed(cx: &mut TestAppContext) {
    type Change = fn(&mut Settings);
    let plain: Change = |_| {};
    let cases: &[(&str, Change, Option<SortColumn>)] = &[
        ("/defaults", plain, None),
        (
            "/descending",
            |s| {
                s.sort_descending = true;
                s.show_hidden = true;
            },
            None,
        ),
        ("/grouped", |s| s.group_rows = true, None),
        (
            "/grouped-by-date",
            |s| {
                s.group_rows = true;
                s.sort_by = crate::settings::SortBy::Modified;
            },
            None,
        ),
        ("/remembered", plain, Some(SortColumn::Size)),
        (
            "/forgotten",
            |s| s.remember_folder_views = false,
            Some(SortColumn::Size),
        ),
    ];
    let fs = FakeFs::new();
    let services = app(cx, &fs, plain);
    for (path, change, remembered) in cases {
        fs.insert_many(*path, 3);
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.settings = Settings {
                    single_window: false,
                    ..Settings::default()
                };
                change(&mut store.settings);
                store.mark_loaded(cx);
            });
            if let Some(column) = *remembered {
                let view = FolderView {
                    view: crate::explorer::ViewMode::Icons,
                    icons: crate::explorer::IconSize::LARGE,
                    column,
                    ascending: false,
                    then: [None, None],
                    picked: Picked::default(),
                };
                FolderViewStore::global(cx)
                    .update(cx, |views, cx| views.record(Path::new(path), view, cx));
            }
        });
        cx.run_until_parked();
        let (window, view) = open(cx, &services, path);
        until(cx, path, |cx| read(cx, &view, loaded(path)));
        assert_eq!(fs.listings_of(Path::new(path)), 1, "{path}");
        read(cx, &view, |v| {
            assert_eq!(v.model.as_ref().unwrap().sorted_by, v.list_sort(), "{path}");
        });
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
}

/// The settings changed between the request and the window: the folder is listed as they say now.
#[gpui::test]
fn other_options_list_the_folder_again(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many("/a", 3);
    let services = app(cx, &fs, |_| {});
    listed_ahead(cx, &services, "/a");
    cx.update(|cx| {
        SettingsStore::global(cx).update(cx, |store, _| store.settings.sort_descending = true);
    });
    let (_, view) = open(cx, &services, "/a");
    until(cx, "the list", |cx| read(cx, &view, loaded("/a")));
    let first = read(cx, &view, |v| names(v).first().cloned());
    assert_eq!(first.as_deref(), Some("file_000002.txt"));
    assert_eq!(fs.listings_of(Path::new("/a")), 2);
    until(cx, "only the pane's watch", |_| {
        fs.watcher_count(Path::new("/a")) == 1
    });
}

/// "Show in folder": the item is selected and the cursor on it, also when the folder was listed
/// before the window was there.
#[gpui::test]
fn the_item_asked_for_is_selected(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many("/a", 300);
    let services = app(cx, &fs, |_| {});
    listed_ahead(cx, &services, "/a");
    let (reply, _) = flume::bounded(1);
    let request = crate::platform::takeover::OpenRequest {
        target: arke_core::takeover::Target::Folder(p("/a")),
        select: vec!["file_000200.txt".to_owned()],
        explorer_thread: 0,
        early: false,
        unchecked: false,
        reply,
        explorer_kept: Arc::default(),
    };
    let before = cx.windows();
    assert!(cx.update(|cx| crate::open_request::open_taken_over(cx, &services, &request)));
    let (_, view) = newest(cx, &before);
    until(cx, "the list", |cx| read(cx, &view, loaded("/a")));
    read(cx, &view, |v| {
        assert_eq!(selected_names(v), ["file_000200.txt"]);
        assert_eq!(selected_name(v).as_deref(), Some("file_000200.txt"));
    });
    assert_eq!(fs.listings_of(Path::new("/a")), 1);
}

/// A window closed at once leaves no listing and no watch behind, and neither does a listing no
/// window took.
#[gpui::test]
fn nothing_runs_on_without_the_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many("/a", 3);
    fs.insert_many("/b", 3);
    let services = app(cx, &fs, |_| {});
    fs.hang("/a");
    let (window, view) = open(cx, &services, "/a");
    let pane = view.downgrade();
    drop(view);
    // On Linux a window is brought to the front when it opens (`bring_to_front`), which makes it
    // the test platform's active window, and that one it keeps after the window is removed, with
    // the input handler the list set on it (a strong handle on the pane). A real platform drops
    // both with the window.
    VisualTestContext::from_window(window.into(), cx).deactivate_window();
    cx.run_until_parked();
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    fs.release(Path::new("/a"));
    // Any other folder listed and watched meanwhile shows the first one had its chance to.
    listed_ahead(cx, &services, "/b");
    until(cx, "the watch", |_| fs.watcher_count(Path::new("/b")) == 1);
    // One that was just opening as the window closed is let go of a moment later.
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(Path::new("/a")) != 0 {
        assert!(
            Instant::now() < deadline,
            "the closed window's folder is still watched; its pane is still alive: {}",
            pane.upgrade().is_some()
        );
        std::thread::sleep(Duration::from_millis(2));
        cx.run_until_parked();
    }

    cx.update(ahead::end);
    until(cx, "the watch to end", |_| {
        fs.watcher_count(Path::new("/b")) == 0
    });
}

/// A share isn't asked before its pane asks.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_share_waits_for_its_pane(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let share = r"\\server\share";
    fs.insert_many(share, 3);
    let services = app(cx, &fs, |_| {});
    cx.update(|cx| ahead::begin(Path::new(share), &services, cx));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(fs.listings_of(Path::new(share)), 0);
    let (_, view) = open(cx, &services, share);
    until(cx, "the list", |cx| read(cx, &view, loaded(share)));
    assert_eq!(fs.listings_of(Path::new(share)), 1);
}
