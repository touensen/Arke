// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a tab keeps its search (#1174): after a restart, in a saved workspace and when a
//! closed tab is reopened. It runs once the tab is shown, never before.

use super::tabs::save_workspace;
use super::*;
use crate::explorer::scope::Scope;
use crate::saved_workspaces::WorkspaceStore;
use crate::settings::{Session, SessionSearch, SessionTab, SettingsStore};

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

/// `C:\a` with a report further down, `C:\b` with a picture, `C:\c` with a note at each level.
fn fake_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("deep"), file("top.txt", 1)]);
    fs.insert_dir(
        r"C:\a\deep",
        vec![file("report.txt", 1), file("other.txt", 1)],
    );
    fs.insert_dir(r"C:\b", vec![file("pic.png", 1), file("a.txt", 1)]);
    fs.insert_dir(r"C:\c", vec![dir("sub"), file("note.md", 1)]);
    fs.insert_dir(r"C:\c\sub", vec![file("note.txt", 1), file("x.txt", 1)]);
    fs
}

fn search(text: &str, scope: Scope, within: Option<&str>) -> SessionSearch {
    SessionSearch {
        text: text.to_owned(),
        scope,
        within: within.map(PathBuf::from),
    }
}

/// The settings were read: from here on the session is kept.
fn settings_read(cx: &mut TestAppContext) {
    cx.update(|cx| SettingsStore::global(cx).update(cx, SettingsStore::mark_loaded));
}

/// A saved tab on `path`, searched for `search`.
fn searched_tab(path: &str, search: SessionSearch) -> SessionTab {
    SessionTab {
        searches: vec![Some(search)],
        ..saved_tab(path, false)
    }
}

fn session(tabs: Vec<SessionTab>, active: usize) -> Session {
    Session {
        tabs,
        active,
        ..Session::default()
    }
}

/// A window that comes back with `session`, wide enough for two sides.
fn restored(
    cx: &mut TestAppContext,
    fs: Arc<FakeFs>,
    session: Session,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let (ws, cx) = cold_window(cx, fs, session, Instant::now(), None);
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    cx.run_until_parked();
    (ws, cx)
}

fn tab_view(ws: &Entity<Workspace>, cx: &mut VisualTestContext, ix: usize) -> Entity<Explorer> {
    ws.update(cx, |ws, _| ws.tab_views().nth(ix).cloned())
        .expect("the tab is open")
}

fn snapshot(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Session {
    ws.update(cx, |ws, cx| ws.session_snapshot(cx))
}

/// After a restart both sides of the tab shown search again, each its own way, and a tab behind
/// it starts nothing until it is shown: it is only named for its search, and still saved with it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_restart_brings_the_searches_back(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let report = search("report", Scope::Subfolders, None);
    let split = SessionTab {
        panes: vec![p(r"C:\b"), p(r"C:\c")],
        searches: vec![
            Some(search("type:image", Scope::Here, None)),
            Some(search("note", Scope::Subfolders, Some(r"C:\c\sub"))),
        ],
        ..saved_tab(r"C:\b", false)
    };
    let last = session(vec![searched_tab(r"C:\a", report.clone()), split], 1);
    let (ws, cx) = restored(cx, Arc::clone(&fs), last.clone());

    let sides = ws.update(cx, |ws, _| ws.pane_views());
    assert_eq!(sides.len(), 2);
    wait_until(cx, &sides[0], "the left side filtered", |v| {
        view_names(v) == ["pic.png"]
    });
    wait_until(cx, &sides[1], "the right side searched", |v| {
        final_hits(v) == ["note.txt"]
    });
    sides[0].update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    sides[1].update(cx, |v, _| assert_eq!(v.scope(), Scope::Subfolders));

    // The tab behind: listed, nothing searched.
    let behind = tab_view(&ws, cx, 0);
    wait_until(cx, &behind, "the tab behind listed", loaded(r"C:\a"));
    behind.update(cx, |v, _| {
        assert!(!v.search.mode && v.search.results.is_none());
        assert!(v.query.is_empty());
        assert_eq!(v.stored_search(), Some(report));
        assert_eq!(
            v.tab_title().to_string(),
            t!("search.results_in", place = "a")
        );
    });
    assert_eq!(fs.listings_of(Path::new(r"C:\a\deep")), 0, "no disk work");
    assert_eq!(snapshot(&ws, cx), last, "saved as it was");

    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    wait_until(cx, &behind, "searched once shown", |v| {
        final_hits(v) == [r"deep\report.txt"]
    });
    assert_eq!(snapshot(&ws, cx).tabs, last.tabs, "the same once they ran");
}

/// A search is saved with its tab as it is typed, and no longer once it is cleared.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_search_is_saved_as_typed(cx: &mut TestAppContext) {
    settings_read(cx);
    let (ws, cx) = setup_workspace(cx, fake_fs(), r"C:\a");
    let view = tab_view(&ws, cx, 0);
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    assert!(snapshot(&ws, cx).tabs[0].searches.is_empty());

    cx.dispatch_action(FocusSearch);
    cx.run_until_parked();
    assert!(
        snapshot(&ws, cx).tabs[0].searches.is_empty(),
        "a scope with nothing typed is no search"
    );
    cx.simulate_input("report");
    wait_until(cx, &view, "found", |v| final_hits(v).len() == 1);
    assert_eq!(
        snapshot(&ws, cx).tabs[0].searches,
        [Some(search("report", Scope::Subfolders, None))]
    );
    let state = session_state(cx);
    assert_eq!(
        state.session_windows[0].session.tabs[0].searches.len(),
        1,
        "in the session"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(snapshot(&ws, cx).tabs[0].searches.is_empty());
}

/// A search is saved in a workspace, and runs again when it opens, only in the tab shown.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_workspace_brings_its_searches_back(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, fake_fs(), r"C:\a");
    let view = tab_view(&ws, cx, 0);
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "found", |v| final_hits(v).len() == 1);
    save_workspace(cx, "Reports");

    // A second tab with a search, behind the one saved.
    let note = search("note", Scope::Subfolders, None);
    let second = searched_tab(r"C:\c", note.clone());
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(
                |w| {
                    let mut tabs = w.get("Reports").expect("saved").tabs.clone();
                    assert_eq!(
                        tabs[0].searches,
                        [Some(search("report", Scope::Subfolders, None))]
                    );
                    tabs.push(second);
                    let _ = w.save("Reports", tabs, 0);
                },
                cx,
            );
        });
    });

    super::tabs::keep_as_saved(cx, "Reports");
    ws.update_in(cx, |ws, window, cx| {
        ws.open_saved_workspace("Reports", window, cx);
    });
    cx.run_until_parked();
    let first = tab_view(&ws, cx, 0);
    wait_until(cx, &first, "searched again", |v| {
        final_hits(v) == [r"deep\report.txt"]
    });
    let second = tab_view(&ws, cx, 1);
    wait_until(cx, &second, "listed", loaded(r"C:\c"));
    second.update(cx, |v, _| {
        assert!(!v.search.mode);
        assert_eq!(v.stored_search(), Some(note));
    });
}

/// Two tabs on one folder, one of them searched, and the shelf's list, which is on a folder too:
/// back from another workspace each is what it was.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tabs_on_one_folder_are_told_apart(cx: &mut TestAppContext) {
    let report = search("report", Scope::Subfolders, None);
    let mut list = saved_tab(r"C:\a", false);
    list.page = Some(crate::settings::SessionPage::Shelf);
    let tabs = vec![
        searched_tab(r"C:\a", report),
        saved_tab(r"C:\a", false),
        list,
        saved_tab(r"C:\a", false),
    ];
    let (ws, cx) = restored(cx, fake_fs(), session(tabs, 1));
    let kinds = |cx: &mut VisualTestContext| -> Vec<(bool, bool)> {
        let tabs = snapshot(&ws, cx).tabs;
        tabs.iter()
            .map(|t| (!t.searches.is_empty(), t.page.is_some()))
            .collect()
    };
    let before = [(true, false), (false, false), (false, true), (false, false)];
    assert_eq!(kinds(cx), before);
    save_workspace(cx, "One");
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(|w| w.save("Other", vec![saved_tab(r"C:\b", false)], 0), cx)
        })
    })
    .expect("saved");
    for name in ["Other", "One"] {
        ws.update_in(cx, |ws, window, cx| {
            ws.open_saved_workspace(name, window, cx);
        });
        cx.run_until_parked();
    }
    assert_eq!(kinds(cx), before);
}

/// The search of the folder beside the shelf's list stays on that side.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_search_beside_the_shelf_keeps_its_side(cx: &mut TestAppContext) {
    let mut tab = saved_tab(r"C:\b", false);
    tab.panes.push(p(r"C:\a"));
    let report = Some(search("report", Scope::Subfolders, None));
    tab.searches = vec![None, report.clone()];
    let (ws, cx) = restored(cx, fake_fs(), session(vec![tab], 0));
    let list = ws.update(cx, |ws, _| ws.active_view().clone());
    list.update(cx, Explorer::show_shelf_items);
    cx.run_until_parked();
    assert_eq!(snapshot(&ws, cx).tabs[0].searches, [None, report]);
}

/// A closed tab comes back with its search, as it does with its history.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_reopened_tab_searches_again(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, fake_fs(), r"C:\b");
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(p(r"C:\a"), 1, true, window, cx);
    });
    let view = tab_view(&ws, cx, 1);
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "found", |v| final_hits(v).len() == 1);

    ws.update_in(cx, |ws, window, cx| ws.close_tab(1, window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-t");
    let view = tab_view(&ws, cx, 1);
    wait_until(cx, &view, "searched again", |v| {
        final_hits(v) == [r"deep\report.txt"]
    });
}

/// A tab left on Home over a folder that was searched: the search waits until Home is left.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_search_under_home_waits(cx: &mut TestAppContext) {
    let tab = SessionTab {
        home: true,
        ..searched_tab(r"C:\a", search("report", Scope::Subfolders, None))
    };
    let (ws, cx) = restored(cx, fake_fs(), session(vec![tab], 0));
    let view = tab_view(&ws, cx, 0);
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    assert!(shown_page(cx).is_some(), "it opens on Home");
    view.update(cx, |v, _| assert!(!v.search.mode));

    cx.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
        position: gpui::point(gpui::px(8.), gpui::px(300.)),
        modifiers: gpui::Modifiers::none(),
        click_count: 1,
    });
    wait_until(cx, &view, "searched once Home is left", |v| {
        final_hits(v) == [r"deep\report.txt"]
    });
}

/// The tab's folder is gone, or its drive isn't connected: the page says so, nothing is searched,
/// and the search stays with the tab. Tried again once the folder is back, it runs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_missing_folder_keeps_its_search(cx: &mut TestAppContext) {
    let fs = fake_fs();
    let report = search("report", Scope::Subfolders, None);
    let last = session(vec![searched_tab(r"C:\a\gone", report.clone())], 0);
    let (ws, cx) = restored(cx, Arc::clone(&fs), last.clone());
    let view = tab_view(&ws, cx, 0);
    wait_until(cx, &view, "error page", |v| v.failed.is_some());
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert!(!v.search.mode);
        assert_eq!(v.stored_search(), Some(report.clone()));
        assert_eq!(v.tab_title().as_ref(), "gone", "named for the folder");
    });
    assert_eq!(snapshot(&ws, cx), last);

    // Still gone: Retry doesn't lose it either.
    view.update(cx, |v, cx| {
        v.navigate(p(r"C:\a\gone"), NavKind::New, cx);
        assert_eq!(v.stored_search(), Some(report));
    });
    wait_until(cx, &view, "error page again", |v| v.failed.is_some());

    fs.insert_dir(r"C:\a\gone", vec![file("report.txt", 1)]);
    view.update(cx, |v, cx| v.navigate(p(r"C:\a\gone"), NavKind::New, cx));
    wait_until(cx, &view, "searched once it opens", |v| {
        final_hits(v) == ["report.txt"]
    });

    // Another folder: the search belonged to this one.
    view.update(cx, |v, cx| v.navigate(p(r"C:\b"), NavKind::New, cx));
    wait_until(cx, &view, "elsewhere", loaded(r"C:\b"));
    assert!(snapshot(&ws, cx).tabs[0].searches.is_empty());
}

/// Going elsewhere from a folder that couldn't be opened drops the search that waited for it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_waiting_search_does_not_follow_to_another_folder(cx: &mut TestAppContext) {
    let tab = searched_tab(r"C:\a\gone", search("report", Scope::Subfolders, None));
    let (ws, cx) = restored(cx, fake_fs(), session(vec![tab], 0));
    let view = tab_view(&ws, cx, 0);
    wait_until(cx, &view, "error page", |v| v.failed.is_some());
    view.update(cx, |v, cx| v.navigate(p(r"C:\a"), NavKind::New, cx));
    wait_until(cx, &view, "elsewhere", loaded(r"C:\a"));
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert!(!v.search.mode);
        assert_eq!(v.stored_search(), None);
    });
}

/// The folder "Search in this folder" searched is gone while the tab's own is there: the search
/// ends, and counts as one that couldn't look rather than one that found nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_missing_scope_ends_the_search(cx: &mut TestAppContext) {
    let tab = searched_tab(
        r"C:\c",
        search("note", Scope::Subfolders, Some(r"C:\c\gone")),
    );
    let (ws, cx) = restored(cx, fake_fs(), session(vec![tab], 0));
    let view = tab_view(&ws, cx, 0);
    wait_until(cx, &view, "it ends", |v| {
        v.search
            .results
            .as_ref()
            .is_some_and(|r| !r.searching && r.hits.is_empty() && r.errors > 0 && r.scanned == 0)
    });
    // Drawn with its message.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.tab_title().to_string()),
        t!("search.results_in", place = "gone")
    );
}

/// "Remember visited folders" off: the tabs still come back, as they did, and so do their
/// searches; the search goes nowhere else, neither in the recent folders nor in the history.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn with_remembering_off_only_the_tab_keeps_it(cx: &mut TestAppContext) {
    use crate::search_history::SearchHistory;
    settings_read(cx);
    let (ws, cx) = setup_workspace(cx, fake_fs(), r"C:\a");
    let view = tab_view(&ws, cx, 0);
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.remember_folders = false;
                    st.search_history = false;
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    let before = session_state(cx);
    let opened = cx.update(|_, cx| SearchHistory::global(cx).read(cx).len());

    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "found", |v| final_hits(v).len() == 1);
    let after = session_state(cx);
    assert_eq!(after.recent, before.recent);
    assert_eq!(after.net_places, before.net_places);
    assert_eq!(
        cx.update(|_, cx| SearchHistory::global(cx).read(cx).len()),
        opened
    );
    assert_eq!(
        after.session_windows[0].session.tabs[0].searches,
        [Some(search("report", Scope::Subfolders, None))]
    );
}

/// Files of older versions read as before, a tab without a search is written as they write it,
/// and what this version can't read of a search loses only that.
#[test]
fn searches_in_older_and_later_files() {
    let old = r#"{"panes": ["C:\\a"], "active_pane": 0, "ratio": 0.5}"#;
    let tab: SessionTab = serde_json::from_str(old).expect("an older tab is read");
    assert!(tab.searches.is_empty() && tab.other.is_empty());
    let text = serde_json::to_string(&tab).expect("it is written");
    assert!(!text.contains("searches"), "{text}");

    let tab = SessionTab {
        searches: vec![
            None,
            Some(search("type:image cat", Scope::Subfolders, Some("sub"))),
        ],
        ..tab
    };
    let text = serde_json::to_string(&tab).expect("it is written");
    let back: SessionTab = serde_json::from_str(&text).expect("and read back");
    assert_eq!(back, tab);

    let read = |searches: &str| -> SessionTab {
        serde_json::from_str(&format!(
            r#"{{"panes": ["C:\\a"], "searches": {searches}}}"#
        ))
        .expect("the tab is read")
    };
    assert_eq!(
        read(r#"[{"text": "cat", "scope": "planet"}]"#).searches,
        [Some(search("cat", Scope::Here, None))]
    );
    let broken = read(r#""broken""#);
    assert!(broken.searches.is_empty());
    assert_eq!(broken.panes, [p(r"C:\a")]);
}
