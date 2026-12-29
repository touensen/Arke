// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for windows and sessions: single window mode routing what other programs and a
//! second `arke.exe` ask for (`open_request.rs`), and the last session saving and restoring
//! every window (`session.rs`).

use super::kit::p;
use super::*;
use crate::instance::OpenRequest;
use crate::session_state::SessionState;
use crate::settings::{
    Session, SessionTab, SessionWindow, SettingsStore, StartLocation, WindowPlace,
};

fn services(fs: &Arc<FakeFs>) -> Services {
    Services {
        fs: Arc::clone(fs) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    }
}

/// A window whose size changes as it is shown is laid out for the size it has then (#1756): one
/// that came back behind another had its contents too small until it was clicked.
#[gpui::test]
fn a_window_fills_the_size_it_is_shown_with(cx: &mut TestAppContext) {
    let shown = gpui::size(gpui::px(900.), gpui::px(700.));
    cx.resize_next_window_when_shown(shown);
    let (_ws, cx) = setup_workspace(cx, fake_fs(), r"C:\a");
    cx.run_until_parked();
    assert_eq!(cx.update(|window, _| window.viewport_size()), shown);
}

fn fake_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c", r"C:\d"] {
        fs.insert_many(dir, 1);
    }
    fs
}

/// Settings read, with `f` applied.
fn settings(cx: &mut TestAppContext, f: impl FnOnce(&mut crate::settings::Settings)) {
    cx.update(|cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            f(&mut store.settings);
            store.mark_loaded(cx);
        });
    });
}

/// The session state with `f` applied, as read with the settings: before [`settings`], which says
/// they were read.
fn last_session(cx: &mut TestAppContext, f: impl FnOnce(&mut SessionState)) {
    cx.update(|cx| SettingsStore::global(cx).read(cx).state.change(f));
}

fn saved_windows(cx: &mut TestAppContext) -> Vec<SessionWindow> {
    cx.update(|cx| {
        SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .session_windows
            .clone()
    })
}

/// The first folder of each saved window.
fn saved_firsts(cx: &mut TestAppContext) -> Vec<PathBuf> {
    saved_windows(cx)
        .iter()
        .filter_map(|w| w.first_folder().cloned())
        .collect()
}

fn workspaces(cx: &TestAppContext) -> Vec<gpui::WindowHandle<Workspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Workspace>())
        .collect()
}

/// The folder of each tab of `window`.
fn tabs_of(window: gpui::WindowHandle<Workspace>, cx: &mut TestAppContext) -> Vec<Option<PathBuf>> {
    cx.update(|cx| {
        let ws = window.read(cx).unwrap();
        tab_paths(ws, cx)
    })
}

/// The page the shown tab of `window` shows, read from its tabs as a screen reader does.
fn page_of(window: gpui::WindowHandle<Workspace>, cx: &mut TestAppContext) -> Option<String> {
    let mut window = VisualTestContext::from_window(window.into(), cx);
    shown_page(&mut window)
}

fn request(path: Option<&str>, new_window: bool) -> OpenRequest {
    OpenRequest {
        path: path.map(p),
        bench: None,
        bench_out: None,
        launched_unix_ms: 0,
        page: None,
        new_window,
        from_handler: false,
    }
}

fn tab(path: &str) -> SessionTab {
    SessionTab {
        panes: vec![p(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned: false,
        name: None,
        synced: false,
        home: false,
        page: None,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    }
}

/// The app with no window open yet.
fn no_window_yet(cx: &mut TestAppContext) {
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(crate::commands::bind_defaults);
}

/// Past the moment the windows opened behind the front one are up and it came forward again.
fn settle(cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.executor()
        .advance_clock(crate::app_windows::BEHIND_SETTLE + Duration::from_millis(50));
    cx.run_until_parked();
}

/// The window whose first tab shows `first`.
fn window_on(cx: &mut TestAppContext, first: &str) -> gpui::WindowHandle<Workspace> {
    workspaces(cx)
        .into_iter()
        .find(|w| tabs_of(*w, cx).first() == Some(&Some(p(first))))
        .unwrap_or_else(|| panic!("no window on {first}"))
}

fn last_active(cx: &mut TestAppContext) -> Option<gpui::AnyWindowHandle> {
    cx.update(|cx| {
        cx.try_global::<crate::workspace::LastActiveWindow>()
            .and_then(|l| l.0)
    })
}

/// "Last tabs" and a last session of two windows: one on `C:\a` and `C:\b` (used last), one on
/// `C:\c`.
fn two_saved_windows(cx: &mut TestAppContext, single_window: bool) {
    last_session(cx, |s| {
        s.session_windows = vec![
            saved_window(&[r"C:\a", r"C:\b"], None),
            saved_window(&[r"C:\c"], None),
        ];
    });
    settings(cx, |s| {
        s.start_location = StartLocation::LastSession;
        s.single_window = single_window;
    });
}

fn active_tab(window: gpui::WindowHandle<Workspace>, cx: &mut TestAppContext) -> Option<PathBuf> {
    cx.update(|cx| {
        let ws = window.read(cx).unwrap();
        ws.active_view()
            .read(cx)
            .display_path()
            .map(Path::to_path_buf)
    })
}

fn saved_window(paths: &[&str], place: Option<WindowPlace>) -> SessionWindow {
    SessionWindow {
        session: Session {
            workspace: None,
            split: None,
            tabs: paths.iter().map(|path| tab(path)).collect(),
            active: 0,
            other: serde_json::Map::new(),
        },
        place,
        taskbar: None,
    }
}

/// A folder from another program, a second `arke.exe <folder>` or Win+E while a window is open:
/// a tab in that window, no second window.
#[gpui::test]
fn single_window_mode_opens_what_comes_from_outside_as_tabs(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.start_location = StartLocation::HomePage);
    let services = services(&fs);
    let window = workspaces(cx)[0];

    let handled = cx.update(|cx| {
        crate::open_request::handle_open(
            cx,
            &services,
            request(Some(r"C:\b"), false),
            Instant::now(),
        )
    });
    assert!(handled);
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 1, "no second window");
    assert_eq!(tabs_of(window, cx), [Some(p(r"C:\a")), Some(p(r"C:\b"))]);

    // Win+E or Arke started again: a tab on Home, where new windows open.
    let handled = cx.update(|cx| {
        crate::open_request::handle_open(cx, &services, request(None, false), Instant::now())
    });
    assert!(handled);
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 1, "still one window");
    assert_eq!(tabs_of(window, cx).len(), 3);
    assert_eq!(page_of(window, cx), Some(t!("home.title").into_owned()));

    // "Open in new window" is a window all the same.
    let handled = cx.update(|cx| {
        crate::open_request::handle_open(
            cx,
            &services,
            request(Some(r"C:\c"), true),
            Instant::now(),
        )
    });
    assert!(handled);
    cx.run_until_parked();
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 2, "a window of its own");
    assert_eq!(tabs_of(windows[1], cx), [Some(p(r"C:\c"))]);
    assert_eq!(
        tabs_of(window, cx).len(),
        3,
        "the first window keeps its tabs"
    );

    // The folder handler's `opennewwindow`, which Windows also runs for a plain open: the
    // setting wins there (#2300).
    let handled = cx.update(|cx| {
        let from_handler = OpenRequest {
            from_handler: true,
            ..request(Some(r"C:\d"), true)
        };
        crate::open_request::handle_open(cx, &services, from_handler, Instant::now())
    });
    assert!(handled);
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 2, "no third window");
    let shown: usize = workspaces(cx)
        .into_iter()
        .map(|w| tabs_of(w, cx).len())
        .sum();
    assert_eq!(shown, 5, "a tab in the window used last");
}

/// "Show in folder" for a folder an older window shows too: what is selected is in the tab the
/// request just opened, and the other window stays where it is (#3065).
#[gpui::test]
fn show_in_folder_selects_where_the_folder_opened(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.start_location = StartLocation::HomePage);
    let services = services(&fs);
    let used = workspaces(cx)[0];
    let open = |cx: &mut TestAppContext, new_window| {
        let asked = request(Some(r"C:\b"), new_window);
        cx.update(|cx| crate::open_request::handle_open(cx, &services, asked, Instant::now()))
    };
    let selected = |cx: &mut TestAppContext, window: gpui::WindowHandle<Workspace>| {
        cx.update(|cx| {
            let ws = window.read(cx).unwrap();
            selected_name(ws.active_view().read(cx))
        })
    };

    // The newest window shows the folder; the older one was used last.
    assert!(open(cx, true));
    cx.run_until_parked();
    let other = workspaces(cx)[1];
    cx.update(|cx| crate::session::activated(used.into(), cx));
    assert!(open(cx, false));
    assert_eq!(active_tab(used, cx), Some(p(r"C:\b")), "a tab there");
    let item = p(r"C:\b").join("file_000000.txt");
    let done = cx
        .update(|cx| crate::open_request::select_items(cx, &services, Path::new(r"C:\b"), &[item]));
    assert!(done);
    let mut shown = VisualTestContext::from_window(used.into(), cx);
    let view = used
        .update(cx, |ws, _, _| ws.active_view().clone())
        .unwrap();
    wait_until(&mut shown, &view, "selected", |v| {
        selected_name(v).as_deref() == Some("file_000000.txt")
    });
    assert_eq!(selected(cx, other), None, "nothing in the other window");
    assert_eq!(workspaces(cx).len(), 2);
}

/// Single window mode off: as before, each folder from outside gets a window of its own.
#[gpui::test]
fn with_single_window_off_each_folder_gets_a_window(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);
    let handled = cx.update(|cx| {
        crate::open_request::handle_open(
            cx,
            &services,
            request(Some(r"C:\b"), false),
            Instant::now(),
        )
    });
    assert!(handled);
    cx.run_until_parked();
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 2);
    assert_eq!(tabs_of(windows[0], cx), [Some(p(r"C:\a"))]);
    assert_eq!(tabs_of(windows[1], cx), [Some(p(r"C:\b"))]);
}

/// What "Open folders in Arke" asks for: from the early path (File Explorer's launcher ended) or
/// from the watcher (a File Explorer window).
fn taken_over(path: &str, select: &[&str], early: bool) -> crate::platform::takeover::OpenRequest {
    let (reply, _) = flume::bounded(1);
    crate::platform::takeover::OpenRequest {
        target: arke_core::takeover::Target::Folder(p(path)),
        select: select.iter().map(|name| (*name).to_owned()).collect(),
        explorer_thread: 0,
        early,
        unchecked: false,
        reply,
        explorer_kept: Arc::default(),
    }
}

fn until(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The window `open` made, among those not in `before`.
fn opened_window(
    cx: &mut TestAppContext,
    before: &[gpui::WindowId],
    open: impl FnOnce(&mut TestAppContext) -> bool,
) -> gpui::WindowHandle<Workspace> {
    assert!(open(cx));
    cx.run_until_parked();
    workspaces(cx)
        .into_iter()
        .find(|w| !before.contains(&w.window_id()))
        .expect("a window of its own")
}

fn window_ids(cx: &TestAppContext) -> Vec<gpui::WindowId> {
    workspaces(cx).iter().map(|w| w.window_id()).collect()
}

/// The active list of `window`, once it shows `path`.
fn loaded_view(
    cx: &mut TestAppContext,
    window: gpui::WindowHandle<Workspace>,
    path: &str,
) -> Entity<Explorer> {
    let view = cx.update(|cx| window.read(cx).unwrap().active_view().clone());
    let done = loaded(path);
    until(cx, path, |cx| cx.update(|cx| done(view.read(cx))));
    view
}

fn selection(cx: &mut TestAppContext, view: &Entity<Explorer>) -> Vec<String> {
    cx.update(|cx| selected_names(view.read(cx)))
}

/// #285, single window mode off: the folder the early path opened gets a window. A File Explorer
/// window on it that comes anyway (its launcher had handed it over already) shows in that tab with
/// its selection instead of in a window of its own, once: the next one opens as any other. A tab
/// that went elsewhere keeps no mark, even once it is back.
#[gpui::test]
fn a_late_explorer_window_uses_the_early_tab_once(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);
    let open = |cx: &mut TestAppContext, request: crate::platform::takeover::OpenRequest| {
        cx.update(|cx| crate::open_request::open_taken_over(cx, &services, &request))
    };

    let before = window_ids(cx);
    let early = opened_window(cx, &before, |cx| open(cx, taken_over(r"C:\b", &[], true)));
    let view = loaded_view(cx, early, r"C:\b");

    // The window comes anyway, with the item selected.
    assert!(open(cx, taken_over(r"C:\b", &["file_000000.txt"], false)));
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 2, "no window of its own");
    assert_eq!(tabs_of(early, cx), [Some(p(r"C:\b"))], "no second tab");
    until(cx, "the window's selection", |cx| {
        cx.update(|cx| selected_names(view.read(cx)) == ["file_000000.txt"])
    });
    // The mark is used up: the next window on it opens as usual.
    assert!(open(cx, taken_over(r"C:\b", &[], false)));
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 3, "a window as usual");

    // A tab that goes elsewhere loses its mark, even once it is back.
    let before = window_ids(cx);
    let early = opened_window(cx, &before, |cx| open(cx, taken_over(r"C:\c", &[], true)));
    let view = loaded_view(cx, early, r"C:\c");
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.navigate(p(r"C:\d"), arke_core::NavKind::New, cx);
        });
    });
    let _ = loaded_view(cx, early, r"C:\d");
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.navigate(p(r"C:\c"), arke_core::NavKind::New, cx);
        });
    });
    let _ = loaded_view(cx, early, r"C:\c");
    assert!(open(cx, taken_over(r"C:\c", &[], false)));
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 5, "not marked any more");
}

/// #285: two quick `explorer.exe C:\b`, both launchers ended, the second just too late, so its
/// window comes anyway. Each launch has a window, and the late window goes to the second's (the
/// newest mark), not the first's: no duplicate. Each mark is used once.
#[gpui::test]
fn two_quick_launches_each_get_their_own_merge(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);
    let open = |cx: &mut TestAppContext, request: crate::platform::takeover::OpenRequest| {
        cx.update(|cx| crate::open_request::open_taken_over(cx, &services, &request))
    };

    let before = window_ids(cx);
    let one = opened_window(cx, &before, |cx| open(cx, taken_over(r"C:\b", &[], true)));
    let before = window_ids(cx);
    let two = opened_window(cx, &before, |cx| open(cx, taken_over(r"C:\b", &[], true)));
    let one_view = loaded_view(cx, one, r"C:\b");
    let two_view = loaded_view(cx, two, r"C:\b");
    assert_eq!(workspaces(cx).len(), 3);

    // The second launch's window, with its item selected: the newest mark.
    assert!(open(cx, taken_over(r"C:\b", &["file_000000.txt"], false)));
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 3, "no duplicate");
    until(cx, "the second tab's selection", |cx| {
        cx.update(|cx| selected_names(two_view.read(cx)) == ["file_000000.txt"])
    });
    assert!(
        selection(cx, &one_view).is_empty(),
        "the first tab untouched"
    );

    // One more on it goes to the first launch's tab, whose mark is left; then none are.
    assert!(open(cx, taken_over(r"C:\b", &["file_000000.txt"], false)));
    cx.run_until_parked();
    assert_eq!(workspaces(cx).len(), 3);
    until(cx, "the first tab's selection", |cx| {
        cx.update(|cx| selected_names(one_view.read(cx)) == ["file_000000.txt"])
    });
    assert!(open(cx, taken_over(r"C:\b", &[], false)));
    cx.run_until_parked();
    assert_eq!(
        workspaces(cx).len(),
        4,
        "every mark used: a window as usual"
    );
}

/// A network folder the early path took without looking (#285), with the receiver of its answer.
fn unchecked(
    path: &str,
) -> (
    crate::platform::takeover::OpenRequest,
    flume::Receiver<bool>,
) {
    let (reply, answer) = flume::bounded(1);
    let request = crate::platform::takeover::OpenRequest {
        target: arke_core::takeover::Target::Folder(p(path)),
        select: Vec::new(),
        explorer_thread: 0,
        early: true,
        unchecked: true,
        reply,
        explorer_kept: Arc::default(),
    };
    (request, answer)
}

/// Arke's answer to a request, once it comes.
fn answer(cx: &mut TestAppContext, reply: &flume::Receiver<bool>) -> bool {
    let mut got = None;
    until(cx, "Arke's answer", |_| {
        got = got.or_else(|| reply.try_recv().ok());
        got.is_some()
    });
    got.unwrap_or_default()
}

/// #285: a network folder the early path took without looking is checked first. A folder opens
/// as usual and is answered `true`; a missing folder or a file opens nothing and is answered
/// `false` (File Explorer gets it back); one nobody waits for any more opens nothing.
#[gpui::test]
fn an_unchecked_folder_opens_only_once_it_is_found(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);

    for missing in [r"C:\missing", r"C:\b\file_000000.txt"] {
        let (request, reply) = unchecked(missing);
        cx.update(|cx| crate::open_request::answer_taken_over(cx, &services, request));
        assert!(!answer(cx, &reply), "{missing}: given back");
        settle(cx);
        assert_eq!(workspaces(cx).len(), 1, "{missing}: nothing opened");
    }

    // Nobody waits any more: File Explorer has it already.
    let (request, reply) = unchecked(r"C:\c");
    drop(reply);
    cx.update(|cx| crate::open_request::answer_taken_over(cx, &services, request));
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(workspaces(cx).len(), 1, "not opened behind File Explorer");

    let before = window_ids(cx);
    let (request, reply) = unchecked(r"C:\b");
    cx.update(|cx| crate::open_request::answer_taken_over(cx, &services, request));
    assert!(answer(cx, &reply), "found and opened");
    let window = opened_window(cx, &before, |_| true);
    let _ = loaded_view(cx, window, r"C:\b");
    assert_eq!(workspaces(cx).len(), 2);
}

/// The forum report: with two windows open, the second one's tabs no longer replace the
/// first's. Each window is saved; closing one of several drops it, closing the last keeps it.
#[gpui::test]
fn every_open_window_is_saved_and_closing_one_drops_only_it(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (_, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);
    cx.update(|cx| {
        crate::open_request::handle_open(
            cx,
            &services,
            request(Some(r"C:\b"), true),
            Instant::now(),
        )
    });
    cx.run_until_parked();
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 2);
    // A tab more in the first window changes only its part of the session.
    windows[0]
        .update(cx, |ws, window, cx| {
            ws.open_tab(p(r"C:\c"), 1, true, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    let saved = saved_windows(cx);
    assert_eq!(saved.len(), 2, "{saved:?}");
    let tabs = |w: &SessionWindow| -> Vec<PathBuf> {
        w.session.tabs.iter().map(|t| t.panes[0].clone()).collect()
    };
    let mut all: Vec<Vec<PathBuf>> = saved.iter().map(tabs).collect();
    all.sort();
    assert_eq!(all, [vec![p(r"C:\a"), p(r"C:\c")], vec![p(r"C:\b")]]);
    assert!(
        saved.iter().all(|w| w.place.is_some()),
        "each window's place"
    );

    // Closing one of the two: the other is the session.
    windows[1]
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(saved_firsts(cx), [p(r"C:\a")]);
    // Closing the last one keeps it for the next start.
    windows[0]
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(workspaces(cx).is_empty());
    assert_eq!(saved_firsts(cx), [p(r"C:\a")]);
    assert_eq!(saved_windows(cx)[0].session.tabs.len(), 2);
}

/// "New windows open to: Last tabs" brings back every window of the last session, each with its
/// tabs, the one used last in front.
#[gpui::test]
fn last_tabs_restores_every_window(cx: &mut TestAppContext) {
    let fs = fake_fs();
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(crate::commands::bind_defaults);
    let place = WindowPlace {
        x: 40.,
        y: 50.,
        width: 900.,
        height: 700.,
        maximized: false,
        other: serde_json::Map::new(),
    };
    last_session(cx, |s| {
        s.session_windows = vec![
            saved_window(&[r"C:\a", r"C:\b"], None),
            saved_window(&[r"C:\c"], Some(place)),
            saved_window(&[r"C:\d"], None),
        ];
    });
    settings(cx, |s| s.start_location = StartLocation::LastSession);
    let services = services(&fs);
    let opened = cx
        .update(|cx| crate::app_windows::open_explorer(cx, &services, None, None, Instant::now()));
    assert!(opened);
    settle(cx);
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 3, "every window comes back");
    let mut all: Vec<Vec<Option<PathBuf>>> = windows.iter().map(|w| tabs_of(*w, cx)).collect();
    all.sort();
    assert_eq!(
        all,
        [
            vec![Some(p(r"C:\a")), Some(p(r"C:\b"))],
            vec![Some(p(r"C:\c"))],
            vec![Some(p(r"C:\d"))],
        ]
    );
    // Saved again in the same order, the front window first.
    assert_eq!(saved_firsts(cx), [p(r"C:\a"), p(r"C:\c"), p(r"C:\d")]);
    let saved = saved_windows(cx);
    assert_eq!(
        saved[1].place.as_ref().map(|p| (p.x, p.width)),
        Some((40., 900.))
    );
}

/// Settings read only after the first window opened (a slow disk): that window takes the window
/// used last and the others open beside it then.
#[gpui::test]
fn last_tabs_restores_every_window_when_settings_arrive_late(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = {
        arke_core::fs::mark_ui_thread();
        rust_i18n::set_locale("en");
        cx.executor().allow_parking();
        cx.update(crate::commands::bind_defaults);
        let services = services(&fs);
        cx.add_window_view(move |window, cx| {
            Workspace::new(
                services,
                p(r"C:\a"),
                true,
                None,
                None,
                Instant::now(),
                window,
                cx,
            )
        })
    };
    let cx = &mut vcx.cx;
    last_session(cx, |s| {
        s.session_windows = vec![
            saved_window(&[r"C:\b", r"C:\c"], None),
            saved_window(&[r"C:\d"], None),
        ];
    });
    settings(cx, |s| s.start_location = StartLocation::LastSession);
    settle(cx);
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 2);
    assert_eq!(
        cx.update(|cx| windows[0].read(cx).unwrap().active_view().entity_id()),
        cx.update(|cx| ws.read(cx).active_view().entity_id()),
        "the window that was open took the window used last"
    );
    assert_eq!(
        tabs_of(windows[0], cx),
        [Some(p(r"C:\b")), Some(p(r"C:\c"))]
    );
    assert_eq!(tabs_of(windows[1], cx), [Some(p(r"C:\d"))]);
    assert_eq!(saved_firsts(cx), [p(r"C:\b"), p(r"C:\d")]);
}

/// Where the first window goes once settings that were slow to read arrive: where the last window
/// was, whatever it opens on. Read in time, it opened there and nothing moves it.
#[gpui::test]
fn a_window_opened_before_the_settings_goes_where_the_last_one_was(cx: &mut TestAppContext) {
    let at = |x: f32| WindowPlace {
        x,
        y: 50.,
        width: 900.,
        height: 700.,
        maximized: true,
        other: serde_json::Map::new(),
    };
    let fs = fake_fs();
    no_window_yet(cx);
    let open = |cx: &mut TestAppContext| {
        let services = services(&fs);
        assert!(cx.update(|cx| crate::app_windows::open_explorer(
            cx,
            &services,
            None,
            None,
            Instant::now()
        )));
        workspaces(cx)[0]
    };
    // Not run until parked: the window hasn't looked at the settings yet.
    let late = open(cx);
    let goes = |cx: &mut TestAppContext, window: gpui::WindowHandle<Workspace>, asked, start| {
        let mut saved = crate::settings::Settings {
            single_window: true,
            ..Default::default()
        };
        let last = SessionState {
            window: Some(at(40.)),
            session_windows: vec![saved_window(&[r"C:\a"], Some(at(80.)))],
            ..Default::default()
        };
        let place = |saved: &crate::settings::Settings, cx: &mut TestAppContext| {
            cx.update(|cx| {
                let ws = window.read(cx).unwrap();
                ws.place_on_reading(asked, start, saved, &last, cx)
                    .map(|p| p.x)
            })
        };
        let single = place(&saved, cx);
        saved.single_window = false;
        (single, place(&saved, cx))
    };
    let (home, session) = (StartLocation::HomePage, StartLocation::LastSession);
    assert_eq!(goes(cx, late, false, home), (Some(40.), Some(40.)));
    assert_eq!(goes(cx, late, true, home), (Some(40.), Some(40.)));
    assert_eq!(goes(cx, late, false, session), (Some(80.), Some(80.)));
    assert_eq!(
        goes(cx, late, true, session),
        (Some(80.), Some(40.)),
        "a window of its own for the folder asked for"
    );
    settings(cx, |_| {});
    settle(cx);
    window_close(cx);
    let in_time = open(cx);
    assert_eq!(goes(cx, in_time, false, home), (None, None));
    assert_eq!(goes(cx, in_time, true, home), (None, None));
}

/// #1185: each window opened after the first is a step to the lower right of the one in use, in the
/// remembered size, not in the middle of the main screen.
#[gpui::test]
fn each_later_window_opens_a_step_beside_the_one_in_use(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    last_session(cx, |s| {
        s.window = Some(WindowPlace {
            x: 40.,
            y: 50.,
            width: 900.,
            height: 700.,
            maximized: false,
            other: serde_json::Map::new(),
        });
    });
    settings(cx, |_| {});
    let services = services(&fs);
    let mut places = Vec::new();
    for _ in 0..3 {
        let before = workspaces(cx);
        assert!(cx.update(|cx| crate::app_windows::open_explorer(
            cx,
            &services,
            Some(p(r"C:\a")),
            None,
            Instant::now()
        )));
        settle(cx);
        let opened = workspaces(cx)
            .into_iter()
            .find(|w| !before.contains(w))
            .unwrap();
        let bounds = opened
            .update(cx, |_, window, _| window.bounds())
            .unwrap()
            .map(f32::from);
        places.push((
            bounds.origin.x,
            bounds.origin.y,
            bounds.size.width,
            bounds.size.height,
        ));
    }
    assert_eq!(
        places,
        [
            (40., 50., 900., 700.),
            (72., 82., 900., 700.),
            (104., 114., 900., 700.)
        ]
    );
}

/// "Show in folder" or "Open folder with Arke" while Arke isn't running: the first window opens
/// on a folder, and the last session comes back all the same, the folder a tab of the window used
/// last. It used to open alone and save itself over the session.
#[gpui::test]
fn a_folder_from_outside_with_no_window_brings_back_the_last_session(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    two_saved_windows(cx, true);
    let services = services(&fs);
    let handled = cx.update(|cx| {
        crate::open_request::handle_open(
            cx,
            &services,
            request(Some(r"C:\d"), false),
            Instant::now(),
        )
    });
    assert!(handled);
    settle(cx);
    assert_eq!(workspaces(cx).len(), 2);
    let front = window_on(cx, r"C:\a");
    assert_eq!(
        tabs_of(front, cx),
        [Some(p(r"C:\a")), Some(p(r"C:\b")), Some(p(r"C:\d"))]
    );
    assert_eq!(active_tab(front, cx), Some(p(r"C:\d")));
    assert_eq!(tabs_of(window_on(cx, r"C:\c"), cx), [Some(p(r"C:\c"))]);
    assert_eq!(last_active(cx), Some(front.into()));
    assert_eq!(saved_firsts(cx), [p(r"C:\a"), p(r"C:\c")]);
}

/// Single window mode off: the folder gets a window of its own, in front of the last session's.
#[gpui::test]
fn with_single_window_off_the_folder_opens_in_front_of_the_last_session(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    two_saved_windows(cx, false);
    let services = services(&fs);
    let opened = cx.update(|cx| {
        crate::app_windows::open_explorer(cx, &services, Some(p(r"C:\d")), None, Instant::now())
    });
    assert!(opened);
    settle(cx);
    assert_eq!(workspaces(cx).len(), 3);
    let asked = window_on(cx, r"C:\d");
    assert_eq!(tabs_of(asked, cx), [Some(p(r"C:\d"))]);
    assert_eq!(
        tabs_of(window_on(cx, r"C:\a"), cx),
        [Some(p(r"C:\a")), Some(p(r"C:\b"))]
    );
    assert_eq!(last_active(cx), Some(asked.into()));
    assert_eq!(saved_firsts(cx), [p(r"C:\d"), p(r"C:\a"), p(r"C:\c")]);
}

/// Win+E (File Explorer's Home) with no window open is Arke starting: the last session, without
/// a Home tab beside it.
#[gpui::test]
fn win_e_with_no_window_open_brings_back_the_last_session(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    two_saved_windows(cx, true);
    let services = services(&fs);
    let home = OpenRequest {
        page: Some(crate::instance::Page::Home),
        ..request(None, false)
    };
    let handled =
        cx.update(|cx| crate::open_request::handle_open(cx, &services, home, Instant::now()));
    assert!(handled);
    settle(cx);
    assert_eq!(workspaces(cx).len(), 2);
    let front = window_on(cx, r"C:\a");
    assert_eq!(tabs_of(front, cx), [Some(p(r"C:\a")), Some(p(r"C:\b"))]);
    assert_eq!(page_of(front, cx), None);
    assert_eq!(saved_firsts(cx), [p(r"C:\a"), p(r"C:\c")]);
}

/// #2953: a window with a pinned tab is closed while another is open, then that one: the pinned tab
/// comes back at the next start, in front of what the last window had. Unpinned there, it is gone
/// for good.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_tab_outlives_its_window(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    last_session(cx, |s| {
        s.session_windows = vec![
            saved_window(&[r"C:\c", r"C:\d"], None),
            saved_window_with_pins(&[r"C:\a", r"C:\b"], &[r"C:\a"]),
        ];
        s.session_windows[0].session.active = 1;
    });
    settings(cx, |s| s.start_location = StartLocation::LastSession);
    let services = services(&fs);
    let start = |cx: &mut TestAppContext| {
        let opened = cx.update(|cx| {
            crate::app_windows::open_explorer(cx, &services, None, None, Instant::now())
        });
        assert!(opened);
        settle(cx);
    };
    let close = |window: gpui::WindowHandle<Workspace>, cx: &mut TestAppContext| {
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    };
    let pins = |cx: &mut TestAppContext| -> Vec<(PathBuf, bool)> {
        let windows = saved_windows(cx);
        assert_eq!(windows.len(), 1);
        let tabs = windows[0].session.tabs.iter();
        tabs.map(|t| (t.panes[0].clone(), t.pinned)).collect()
    };
    start(cx);
    assert_eq!(workspaces(cx).len(), 2);

    close(window_on(cx, r"C:\a"), cx);
    let kept = [(p(r"C:\a"), true), (p(r"C:\c"), false), (p(r"C:\d"), false)];
    assert_eq!(pins(cx), kept);
    assert_eq!(saved_windows(cx)[0].session.active, 2, "the tab shown");
    let last = workspaces(cx)[0];
    assert_eq!(
        tabs_of(last, cx),
        [Some(p(r"C:\c")), Some(p(r"C:\d"))],
        "the window still open is left alone"
    );
    close(last, cx);
    assert_eq!(pins(cx), kept);

    start(cx);
    let window = workspaces(cx)[0];
    let all = [Some(p(r"C:\a")), Some(p(r"C:\c")), Some(p(r"C:\d"))];
    assert_eq!(tabs_of(window, cx), all);
    assert_eq!(active_tab(window, cx), Some(p(r"C:\d")));
    window.update(cx, |ws, _, cx| ws.toggle_pin(0, cx)).unwrap();
    cx.run_until_parked();
    close(window, cx);
    assert!(pins(cx).iter().all(|(_, pinned)| !pinned));
}

/// The "Search this PC" key with no window open, new windows opening to Home: the window opens on
/// the search with the cursor in its box, and Home doesn't open over it once the window is up
/// (#708).
#[gpui::test]
fn the_search_key_with_no_window_open_types_into_the_search(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    settings(cx, |s| s.start_location = StartLocation::HomePage);
    let services = services(&fs);
    cx.update(|cx| crate::open_request::bring_forward_to_search(cx, &services));
    settle(cx);
    let window = workspaces(cx)[0];
    assert_eq!(page_of(window, cx), None, "Home opened over the search");
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    assert!(super::search::in_search_box(&mut vcx));
}

/// The first window opened on a folder before the settings were read (a slow disk): once they
/// are, the last session comes back around it instead of being saved over.
#[gpui::test]
fn a_folder_opened_before_the_settings_are_read_keeps_the_last_session(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    let services = services(&fs);
    let opened = cx.update(|cx| {
        crate::app_windows::open_explorer(cx, &services, Some(p(r"C:\d")), None, Instant::now())
    });
    assert!(opened);
    cx.run_until_parked();
    let window = workspaces(cx)[0];
    two_saved_windows(cx, true);
    settle(cx);
    assert_eq!(workspaces(cx).len(), 2);
    assert_eq!(
        tabs_of(window, cx),
        [Some(p(r"C:\a")), Some(p(r"C:\b")), Some(p(r"C:\d"))]
    );
    assert_eq!(
        active_tab(window, cx),
        Some(p(r"C:\d")),
        "the folder in front"
    );
    assert_eq!(tabs_of(window_on(cx, r"C:\c"), cx), [Some(p(r"C:\c"))]);
    assert_eq!(saved_firsts(cx), [p(r"C:\a"), p(r"C:\c")]);
}

/// Windows activates a maximized window when it shows it, even one opened behind, a moment after
/// it opened. The window used last still ends up in front, and first in the session.
#[gpui::test]
fn the_front_window_stays_in_front_when_windows_behind_activate(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    // What `ShowWindowAsync(SW_MAXIMIZE)` does to every window: activates it a little later.
    cx.update(|cx| {
        cx.observe_new(|_: &mut Workspace, window, cx| {
            let Some(window) = window else {
                return;
            };
            cx.spawn_in(window, async move |_, cx| {
                let _ = cx.update(|window, _| window.activate_window());
            })
            .detach();
        })
        .detach();
    });
    last_session(cx, |s| {
        s.session_windows = vec![
            saved_window(&[r"C:\a"], None),
            saved_window(&[r"C:\b"], None),
            saved_window(&[r"C:\c"], None),
        ];
    });
    settings(cx, |s| s.start_location = StartLocation::LastSession);
    let services = services(&fs);
    cx.update(|cx| crate::app_windows::open_explorer(cx, &services, None, None, Instant::now()));
    settle(cx);
    let front = window_on(cx, r"C:\a");
    assert_eq!(last_active(cx), Some(front.into()));
    assert_eq!(saved_firsts(cx), [p(r"C:\a"), p(r"C:\b"), p(r"C:\c")]);
}

/// The last session's windows open in the order they had in the taskbar, the one used last ends up
/// in front, and both orders are saved again as they were, so the next start is the same (#1730).
/// They used to open by last use, which turned the taskbar around at every restart.
#[gpui::test]
fn restored_windows_keep_their_order_in_the_taskbar(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    let at = |taskbar: u32, path: &str| SessionWindow {
        taskbar: Some(taskbar),
        ..saved_window(&[path], None)
    };
    last_session(cx, |s| {
        // Used last first: c, a, b. In the taskbar: a, b, c.
        s.session_windows = vec![at(2, r"C:\c"), at(0, r"C:\a"), at(1, r"C:\b")];
    });
    settings(cx, |s| s.start_location = StartLocation::LastSession);
    let services = services(&fs);
    cx.update(|cx| crate::app_windows::open_explorer(cx, &services, None, None, Instant::now()));
    settle(cx);
    let opened: Vec<Vec<Option<PathBuf>>> =
        workspaces(cx).into_iter().map(|w| tabs_of(w, cx)).collect();
    assert_eq!(
        opened,
        [
            vec![Some(p(r"C:\a"))],
            vec![Some(p(r"C:\b"))],
            vec![Some(p(r"C:\c"))],
        ],
        "opened in the taskbar's order"
    );
    let front = window_on(cx, r"C:\c");
    assert_eq!(last_active(cx), Some(front.into()), "the one used last");
    assert_eq!(saved_firsts(cx), [p(r"C:\c"), p(r"C:\a"), p(r"C:\b")]);
    let taskbar: Vec<Option<u32>> = saved_windows(cx).iter().map(|w| w.taskbar).collect();
    assert_eq!(taskbar, [Some(2), Some(0), Some(1)]);
}

/// A second `arke.exe` waits for its answer for 2 s, then opens a window of its own: the request
/// that restores the session is answered once the front window is up, the others open after, and
/// at most 20 come back.
#[gpui::test]
fn restoring_answers_after_the_front_window_and_opens_at_most_twenty(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    last_session(cx, |s| {
        s.session_windows = (0..25)
            .map(|i| saved_window(&[[r"C:\a", r"C:\b", r"C:\c"][i % 3]], None))
            .collect();
    });
    settings(cx, |s| s.start_location = StartLocation::LastSession);
    let services = services(&fs);
    let handled = cx.update(|cx| {
        crate::open_request::handle_open(cx, &services, request(None, false), Instant::now())
    });
    assert!(handled);
    assert_eq!(
        workspaces(cx).len(),
        1,
        "answered with only the front window open"
    );
    settle(cx);
    assert_eq!(workspaces(cx).len(), crate::settings::RESTORED_WINDOWS_MAX);
}

fn settings_file(name: &str, json: &str) -> (PathBuf, tempfile::TempDir) {
    let guard = tempfile::Builder::new()
        .prefix(&format!("arke-{name}-"))
        .tempdir()
        .unwrap();
    let path = guard.path().join("settings.json");
    std::fs::write(&path, json).unwrap();
    (path, guard)
}

/// Waits until `done` holds, which a thread of its own makes so.
fn wait_for_thread(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The settings file read slowly (%APPDATA% on a network share): a folder visited and Arke
/// quitting before it is read leave the files as they were, instead of the defaults.
#[gpui::test]
fn nothing_is_written_before_the_settings_file_is_read(cx: &mut TestAppContext) {
    let saved = r#"{"show_hidden": true, "recent": ["C:\\old"]}"#;
    let (path, _guard) = settings_file("unread", saved);
    let store = cx.update(|cx| SettingsStore::reading_slowly(path.clone(), cx));
    store.update(cx, |s, _| s.state.remember(Path::new(r"C:\new"), true));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update(crate::session_state::save_soon);
    // A write would run on a thread of its own.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    cx.quit();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    assert!(!crate::session_state::path_beside(&path).exists());
}

/// An older version's settings file read late: its recent folders move to the session file with
/// the folders visited before it was read in front, written even when Arke quits right after, and
/// the settings file keeps its settings without them.
#[gpui::test]
fn folders_visited_before_the_file_is_read_are_written_with_it(cx: &mut TestAppContext) {
    let (path, _guard) = settings_file("late", r#"{"show_hidden": true, "recent": ["C:\\old"]}"#);
    let store = cx.update(|cx| SettingsStore::reading_slowly(path.clone(), cx));
    store.update(cx, |s, _| s.state.remember(Path::new(r"C:\new"), true));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(200));
    store.update(cx, |s, cx| s.finish_reading(&path, cx));
    cx.quit();
    let session = crate::session_state::path_beside(&path);
    wait_for_thread("the session written at quit", || {
        std::fs::read_to_string(&session).is_ok_and(|text| text.contains("new"))
    });
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&session).unwrap()).unwrap();
    assert_eq!(
        written["recent"],
        serde_json::json!([r"C:\new", r"C:\old"]),
        "{written}"
    );
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(settings["show_hidden"], true, "{settings}");
    assert!(settings.get("recent").is_none(), "{settings}");
}

/// The unsaved tabs opened again leave the workspaces' file for the session's, which has them by
/// the time they are gone from the other.
#[gpui::test]
fn opened_unsaved_tabs_are_in_one_file_or_the_other(cx: &mut TestAppContext) {
    use crate::saved_workspaces::WorkspaceStore;
    let (path, guard) = settings_file("unsaved", "{}");
    let workspaces = guard.path().join("workspaces.json");
    std::fs::write(
        &workspaces,
        r#"{"version": 2, "workspaces": [], "unsaved": {"tabs": [{"panes": ["C:\\b"]}]}}"#,
    )
    .unwrap();
    let session = crate::session_state::path_beside(&path);
    let store = cx.update(|cx| SettingsStore::reading_slowly(path.clone(), cx));
    store.update(cx, |s, cx| s.finish_reading(&path, cx));
    let kept = cx.update(|cx| WorkspaceStore::init(Some(workspaces.clone()), cx));
    let (ws, vcx) = setup_workspace(cx, fake_fs(), r"C:\a");
    let view = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &view, "a", loaded(r"C:\a"));
    let deadline = Instant::now() + Duration::from_secs(10);
    let wait = |vcx: &mut VisualTestContext| {
        assert!(Instant::now() < deadline, "the files weren't used");
        std::thread::sleep(Duration::from_millis(5));
        vcx.executor().advance_clock(Duration::from_secs(1));
        vcx.run_until_parked();
    };
    while !kept.read_with(vcx, |s, _| s.loaded()) {
        wait(vcx);
    }
    ws.update_in(vcx, Workspace::open_unsaved_tabs);
    let text = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    while !text(&workspaces).contains("workspaces") || text(&workspaces).contains(r"C:\\b") {
        wait(vcx);
    }
    assert!(text(&session).contains(r"C:\\b"), "{}", text(&session));
}

/// Opening folders writes no file (0.14.2): the recent folders and the tabs change in memory and
/// are written once, when no Arke window is in front any more, and not again while nothing
/// changed; a window closing writes what changed since. The settings file isn't written at all.
#[gpui::test]
fn opening_folders_writes_nothing_until_arke_is_left(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let session = crate::session_state::path_beside(&path);
    let store = cx.update(|cx| SettingsStore::reading_slowly(path.clone(), cx));
    store.update(cx, |s, cx| s.finish_reading(&path, cx));
    let writes = move |cx: &mut TestAppContext| store.read_with(cx, |s, _| s.state.writes());
    let (ws, vcx) = setup_workspace(cx, fake_fs(), r"C:\a");
    let view = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &view, "a", loaded(r"C:\a"));
    vcx.update(|window, _| window.activate_window());
    vcx.run_until_parked();
    // 52 folders opened, the last one `C:\a`.
    for round in 0..52 {
        let to = [r"C:\b", r"C:\c", r"C:\d", r"C:\a"][round % 4];
        view.update(vcx, |v, cx| v.navigate(p(to), arke_core::NavKind::New, cx));
        wait_until(vcx, &view, to, loaded(to));
    }
    vcx.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(writes(&mut vcx.cx), 0, "nothing written while browsing");
    assert!(!session.exists() && !path.exists());

    // Another program comes in front: written once.
    vcx.deactivate_window();
    wait_for_thread("written on leaving Arke", || session.exists());
    wait_for_thread("counted", || writes(&mut vcx.cx) == 1);
    let text = std::fs::read_to_string(&session).unwrap();
    let written: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(written["recent"][0], r"C:\a", "{text}");
    assert_eq!(
        written["session_windows"][0]["tabs"][0]["panes"][0], r"C:\a",
        "{text}"
    );

    // Back and away again with nothing changed: not written again.
    vcx.update(|window, _| window.activate_window());
    vcx.run_until_parked();
    vcx.deactivate_window();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(writes(&mut vcx.cx), 1, "nothing changed");

    // One more folder, then the window closes: written again.
    vcx.update(|window, _| window.activate_window());
    view.update(vcx, |v, cx| {
        v.navigate(p(r"C:\c"), arke_core::NavKind::New, cx);
    });
    wait_until(vcx, &view, "c", loaded(r"C:\c"));
    vcx.update(|window, _| window.remove_window());
    vcx.run_until_parked();
    wait_for_thread("written on closing", || writes(&mut vcx.cx) == 2);
    assert!(
        std::fs::read_to_string(&session)
            .unwrap()
            .contains(r"C:\\c")
    );
    assert!(!path.exists(), "the settings file is never written");
}

/// #1107: a tab pinned in the window, which is then closed, comes back in the next window with
/// "The last folder" as the start location, in single window mode, and so after every close.
#[gpui::test]
fn a_tab_pinned_then_closed_with_the_window_comes_back(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    settings(cx, |s| {
        s.start_location = StartLocation::LastFolder;
        s.single_window = true;
    });
    let services = services(&fs);
    let open = |cx: &mut TestAppContext, at: Option<&str>| {
        assert!(cx.update(|cx| crate::app_windows::open_explorer(
            cx,
            &services,
            at.map(p),
            None,
            Instant::now()
        )));
        settle(cx);
        workspaces(cx)[0]
    };
    let window = open(cx, Some(r"C:\a"));
    // The last folder is remembered once a folder lands, from a listing on a thread of its own
    // that parking doesn't wait for: a's before b's, and b's before the window is closed.
    loaded_view(cx, window, r"C:\a");
    window
        .update(cx, |ws, window, cx| {
            ws.open_tab(p(r"C:\b"), 1, true, window, cx);
        })
        .unwrap();
    settle(cx);
    loaded_view(cx, window, r"C:\b");
    window.update(cx, |ws, _, cx| ws.toggle_pin(1, cx)).unwrap();
    settle(cx);
    for round in 0..2 {
        let _ = window_close(cx);
        assert!(workspaces(cx).is_empty());
        let reopened = open(cx, None);
        let tabs = tabs_of(reopened, cx);
        // The last folder is the pinned tab's: one tab, pinned.
        assert_eq!(tabs, [Some(p(r"C:\b"))], "round {round}");
        cx.update(|cx| {
            let ws = reopened.read(cx).unwrap();
            assert!(
                pinned_tabs(ws, cx).contains(&true),
                "round {round}: still pinned"
            );
        });
    }
    // The last folder is another one: it opens beside the pinned tab, which stays in front.
    window_close(cx);
    last_session(cx, |s| s.recent.insert(0, p(r"C:\c")));
    let reopened = open(cx, None);
    assert_eq!(
        tabs_of(reopened, cx),
        [Some(p(r"C:\b")), Some(p(r"C:\c"))],
        "the pinned tab, then the last folder"
    );
}

/// Closes every window, as their close buttons do.
fn window_close(cx: &mut TestAppContext) -> usize {
    let windows = workspaces(cx);
    for window in &windows {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
    settle(cx);
    windows.len()
}

/// A saved window whose tabs are the given folders, the ones in `pinned` pinned.
fn saved_window_with_pins(paths: &[&str], pinned: &[&str]) -> SessionWindow {
    SessionWindow {
        session: Session {
            workspace: None,
            split: None,
            tabs: paths
                .iter()
                .map(|path| SessionTab {
                    pinned: pinned.contains(path),
                    ..tab(path)
                })
                .collect(),
            active: 0,
            other: serde_json::Map::new(),
        },
        place: None,
        taskbar: None,
    }
}

/// Pinned tabs come back like a browser's even when the start location is not "Last tabs" (#298):
/// pinned, in their order, in front of the usual start tab, which is the active one.
#[gpui::test]
fn pinned_tabs_come_back_when_last_tabs_is_off(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    last_session(cx, |s| {
        s.session_windows = vec![saved_window_with_pins(
            &[r"C:\a", r"C:\b", r"C:\c"],
            &[r"C:\a", r"C:\c"],
        )];
    });
    settings(cx, |s| s.start_location = StartLocation::Home);
    let services = services(&fs);
    assert!(cx.update(|cx| crate::app_windows::open_explorer(
        cx,
        &services,
        None,
        None,
        Instant::now()
    )));
    settle(cx);
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 1, "only the window of the start location");
    let window = windows[0];
    let tabs = tabs_of(window, cx);
    assert_eq!(tabs.len(), 3, "two pinned tabs and the start tab: {tabs:?}");
    assert_eq!(tabs[..2], [Some(p(r"C:\a")), Some(p(r"C:\c"))]);
    // The unpinned tab stays closed.
    assert!(!tabs.contains(&Some(p(r"C:\b"))));
    cx.update(|cx| {
        let ws = window.read(cx).unwrap();
        assert_eq!(pinned_tabs(ws, cx), [true, true, false]);
        assert_eq!(ws.active, 2, "the start tab is the active one");
    });
}

/// Opened on a folder (Win+E with Arke as the default, "Open in Arke"), the pinned tabs come back
/// in front of it too, and the folder asked for is the active tab (#298).
#[gpui::test]
fn pinned_tabs_come_back_around_a_folder_asked_for(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    last_session(cx, |s| {
        s.session_windows = vec![saved_window_with_pins(
            &[r"C:\a", r"C:\b", r"C:\c"],
            &[r"C:\a", r"C:\c"],
        )];
    });
    settings(cx, |s| s.start_location = StartLocation::Home);
    let services = services(&fs);
    let opened = cx.update(|cx| {
        crate::app_windows::open_explorer(cx, &services, Some(p(r"C:\d")), None, Instant::now())
    });
    assert!(opened);
    settle(cx);
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 1);
    let window = windows[0];
    let tabs = tabs_of(window, cx);
    assert_eq!(
        tabs,
        [Some(p(r"C:\a")), Some(p(r"C:\c")), Some(p(r"C:\d"))],
        "pinned tabs, then the folder asked for"
    );
    cx.update(|cx| {
        let ws = window.read(cx).unwrap();
        assert_eq!(pinned_tabs(ws, cx), [true, true, false]);
        assert_eq!(ws.active, 2, "the folder asked for is the active tab");
    });
}

/// #2604: a tab pinned on Home came back as the folder under Home, and one on the Recycle Bin as
/// the folder under that. A pinned folder isn't the Home tab a window starts with either, though
/// Home lies over that folder.
#[gpui::test]
fn a_pinned_page_comes_back_as_the_page(cx: &mut TestAppContext) {
    use crate::settings::SessionPage;
    let fs = fake_fs();
    let home = crate::app_windows::home_folder();
    fs.insert_many(&home, 1);
    let pinned = |path: &Path| SessionTab {
        pinned: true,
        ..tab(&path.to_string_lossy())
    };
    let on_home = SessionTab {
        home: true,
        ..pinned(Path::new(r"C:\a"))
    };
    let bin = SessionTab {
        page: Some(SessionPage::Recycle),
        ..pinned(Path::new(r"C:\a"))
    };
    no_window_yet(cx);
    let services = services(&fs);
    let start = |cx: &mut TestAppContext, at, tabs: Vec<SessionTab>, asked: Option<PathBuf>| {
        last_session(cx, |s| {
            let session = Session {
                tabs,
                ..Session::default()
            };
            s.session_windows = vec![SessionWindow {
                session,
                ..saved_window(&[], None)
            }];
        });
        settings(cx, |s| s.start_location = at);
        assert!(cx.update(|cx| {
            crate::app_windows::open_explorer(cx, &services, asked, None, Instant::now())
        }));
        settle(cx);
        let window = workspaces(cx)[0];
        let shown: Vec<_> = cx.update(|cx| {
            let ws = window.read(cx).unwrap();
            let tabs = ws.session_snapshot(cx).tabs;
            tabs.into_iter()
                .map(|t| (t.pinned, t.home, t.page, t.panes[0].clone()))
                .collect()
        });
        window_close(cx);
        shown
    };
    let a = p(r"C:\a");

    let tabs = vec![on_home.clone(), bin, pinned(&a)];
    let shown = start(cx, StartLocation::Home, tabs, None);
    assert_eq!(
        shown,
        [
            (true, true, None, a.clone()),
            (true, false, Some(SessionPage::Recycle), a.clone()),
            (true, false, None, a.clone()),
            (false, false, None, home.clone()),
        ]
    );
    // The folder under it asked for: not that tab.
    let asked = Some(a.clone());
    let shown = start(cx, StartLocation::Home, vec![on_home.clone()], asked);
    assert_eq!(
        shown,
        [(true, true, None, a.clone()), (false, false, None, a)]
    );
    // Starting on Home: the pinned tab on Home is the one it starts with, one on a folder isn't.
    let shown = start(cx, StartLocation::HomePage, vec![on_home], None);
    assert_eq!(shown, [(true, true, None, home.clone())]);
    let shown = start(cx, StartLocation::HomePage, vec![pinned(&home)], None);
    assert_eq!(
        shown,
        [(true, false, None, home.clone()), (false, true, None, home)]
    );
}

/// Without a pinned tab in the last session, the start location alone decides, as before.
#[gpui::test]
fn no_pinned_tabs_leaves_the_start_alone(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    last_session(cx, |s| {
        s.session_windows = vec![saved_window(&[r"C:\a", r"C:\b"], None)];
    });
    settings(cx, |s| s.start_location = StartLocation::Home);
    let services = services(&fs);
    assert!(cx.update(|cx| crate::app_windows::open_explorer(
        cx,
        &services,
        None,
        None,
        Instant::now()
    )));
    settle(cx);
    let windows = workspaces(cx);
    assert_eq!(windows.len(), 1);
    assert_eq!(tabs_of(windows[0], cx).len(), 1);
}

/// A pinned tab is saved in the session whatever the start location is, so the next start can
/// bring it back.
#[gpui::test]
fn a_pinned_tab_is_saved_when_last_tabs_is_off(cx: &mut TestAppContext) {
    let fs = fake_fs();
    no_window_yet(cx);
    settings(cx, |s| s.start_location = StartLocation::Home);
    let services = services(&fs);
    assert!(cx.update(|cx| crate::app_windows::open_explorer(
        cx,
        &services,
        None,
        None,
        Instant::now()
    )));
    settle(cx);
    let window = workspaces(cx)[0];
    window
        .update(cx, |ws, window, cx| {
            ws.open_tab(p(r"C:\a"), 1, true, window, cx);
            ws.toggle_pin(1, cx);
        })
        .unwrap();
    settle(cx);
    // The next start brings that tab back.
    let pinned = cx.update(|cx| {
        SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .last_pinned_tabs()
    });
    assert_eq!(
        pinned
            .tabs
            .iter()
            .map(|t| t.panes.clone())
            .collect::<Vec<_>>(),
        [vec![p(r"C:\a")]]
    );
}

/// The emailed log (#913's kind): files set to open with Arke, which has nothing to open them with.
/// Arke started with one shows it selected in its folder and says why it doesn't open it, instead
/// of handing it back to Windows, which started Arke with it again every 130 ms, a window each
/// time. A file of another type still opens with its program. The `.7z` of that log is an archive
/// Arke goes into by now (`archives::an_archive_opens_as_its_type_does`).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_that_opens_with_arke_is_shown_not_handed_back(cx: &mut TestAppContext) {
    let fs = fake_fs();
    fs.insert_dir(r"C:\dl", vec![file("w.cab", 1), file("n.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.arke_types.lock().push("cab".to_owned());
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = Services {
        fs: Arc::clone(&fs) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
        remotes: crate::remote_shell::test_remotes(),
    };
    let open = |cx: &mut TestAppContext, path: &str| {
        let asked = request(Some(path), false);
        cx.update(|cx| crate::open_request::handle_open(cx, &services, asked, Instant::now()))
    };

    let before = window_ids(cx);
    let window = opened_window(cx, &before, |cx| open(cx, r"C:\dl\w.cab"));
    let view = loaded_view(cx, window, r"C:\dl");
    until(cx, "the file selected, with a note", |cx| {
        cx.update(|cx| {
            let v = view.read(cx);
            selected_names(v) == ["w.cab"] && v.error.is_some()
        })
    });
    assert!(shell.opened.lock().is_empty(), "not handed back to Windows");
    let note = cx.update(|cx| view.read(cx).error.clone().unwrap_or_default());
    assert!(note.contains(&*t!("error.opens_with_arke")), "{note}");

    let before = window_ids(cx);
    let _ = opened_window(cx, &before, |cx| open(cx, r"C:\dl\n.txt"));
    until(cx, "n.txt opened", |_| !shell.opened.lock().is_empty());
    assert_eq!(*shell.opened.lock(), [p(r"C:\dl\n.txt")]);
}

/// #913's hard stop: the same folder asked for again and again within a few seconds (Arke and the
/// shell handing it to each other) opens a window the first few times, then nothing more. Each
/// request is still answered as handled, or the `arke.exe` that sent it would open a window
/// itself. Another folder opens as usual.
#[gpui::test]
fn a_request_that_keeps_coming_back_stops_opening_windows(cx: &mut TestAppContext) {
    use arke_core::takeover::REPEAT_LIMIT;
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);
    let open = |cx: &mut gpui::App, path: &str| {
        let asked = request(Some(path), false);
        crate::open_request::handle_open(cx, &services, asked, Instant::now())
    };

    // All at once, as a loop sends them: well within the few seconds.
    let answers: Vec<bool> =
        cx.update(|cx| (0..REPEAT_LIMIT + 3).map(|_| open(cx, r"C:\b")).collect());
    assert!(answers.iter().all(|handled| *handled), "{answers:?}");
    cx.run_until_parked();
    assert_eq!(
        workspaces(cx).len(),
        1 + REPEAT_LIMIT,
        "no window past the limit"
    );

    assert!(cx.update(|cx| open(cx, r"C:\c")));
    cx.run_until_parked();
    assert_eq!(
        workspaces(cx).len(),
        2 + REPEAT_LIMIT,
        "another folder opens"
    );
}

/// #1335: "Open folders in Arke" isn't held to #913's limit. A link to a folder clicked many times
/// within a second or two (File Explorer's launcher ended each time, the early path) and the
/// windows of launchers that had handed over already (the watcher) all open in Arke; none is
/// answered `false`, which gave the folder to File Explorer, its window in front of Arke's.
#[gpui::test]
fn a_taken_over_folder_asked_for_again_and_again_always_opens(cx: &mut TestAppContext) {
    use arke_core::takeover::REPEAT_LIMIT;
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);

    // One after another as the takeover sends them, well within #913's few seconds: twice its
    // limit, early and late in turn.
    let asked = 2 * (REPEAT_LIMIT + 1);
    let replies: Vec<flume::Receiver<bool>> = (0..asked)
        .map(|ix| {
            let (reply, answer) = flume::bounded(1);
            let request = crate::platform::takeover::OpenRequest {
                target: arke_core::takeover::Target::Folder(p(r"C:\b")),
                select: vec!["file_000000.txt".to_owned()],
                explorer_thread: 0,
                early: ix % 2 == 0,
                unchecked: false,
                reply,
                explorer_kept: Arc::default(),
            };
            cx.update(|cx| crate::open_request::answer_taken_over(cx, &services, request));
            cx.run_until_parked();
            answer
        })
        .collect();
    let got: Vec<bool> = replies.iter().map(|reply| answer(cx, reply)).collect();
    assert_eq!(got, vec![true; asked], "every one opened in Arke");
    cx.run_until_parked();
    // Each late window went to the tab its launch opened early: one window per launch.
    assert_eq!(workspaces(cx).len(), 1 + asked / 2);
}

/// #1336: Arke busy for longer than the watcher waits. The watcher showed File Explorer's window
/// again and said so (`explorer_kept`): the request that comes through afterwards opens nothing,
/// or the folder would show in Arke and in File Explorer, whose window stays once Arke's closes.
/// The early path never says so: its launcher was ended, so its folder opens however late, even
/// when nobody waits for the answer any more. A window still waited for opens as usual.
#[gpui::test]
fn a_takeover_file_explorer_kept_does_not_open_in_arke_as_well(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let (ws, vcx) = setup_workspace(cx, Arc::clone(&fs), r"C:\a");
    let first = ws.update(vcx, |ws, _| ws.active_view().clone());
    wait_until(vcx, &first, "a", loaded(r"C:\a"));
    let cx = &mut vcx.cx;
    settings(cx, |s| s.single_window = false);
    let services = services(&fs);
    let ask = |cx: &mut TestAppContext, request: crate::platform::takeover::OpenRequest| {
        cx.update(|cx| crate::open_request::answer_taken_over(cx, &services, request));
        settle(cx);
    };

    // The watcher gave up first: it dropped its receiver and marked the request.
    let kept = taken_over(r"C:\b", &["file_000000.txt"], false);
    kept.explorer_kept
        .store(true, std::sync::atomic::Ordering::SeqCst);
    ask(cx, kept);
    assert_eq!(
        workspaces(cx).len(),
        1,
        "File Explorer shows it: nothing here"
    );

    // From the early path, with nobody waiting any more (`taken_over` drops the receiver).
    let before = window_ids(cx);
    let window = opened_window(cx, &before, |cx| {
        ask(cx, taken_over(r"C:\c", &[], true));
        true
    });
    let _ = loaded_view(cx, window, r"C:\c");

    // A window the watcher still waits for.
    let (reply, answered) = flume::bounded(1);
    let waited = crate::platform::takeover::OpenRequest {
        reply,
        ..taken_over(r"C:\d", &[], false)
    };
    let before = window_ids(cx);
    cx.update(|cx| crate::open_request::answer_taken_over(cx, &services, waited));
    assert!(answer(cx, &answered), "opened and answered");
    let window = opened_window(cx, &before, |_| true);
    let _ = loaded_view(cx, window, r"C:\d");
    assert_eq!(workspaces(cx).len(), 3);
}
