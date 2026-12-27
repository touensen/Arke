// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for saved workspaces beyond saving and opening them (`workspace/saved.rs`): updating
//! one with the open tabs (#445), the folders expanded in the Details list coming back with it
//! (#760), and the tab menu's way in, with a name made from the tabs (#829).

use std::sync::Arc;

use super::tabs::{keep_as_saved, pick_for_workspace, save_workspace, workspace_card_shown};
use super::*;
use crate::saved_workspaces::{SavedWorkspace, WorkspaceStore};
use crate::settings::SettingsStore;

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

fn folders(paths: &[&str]) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    for path in paths {
        fs.insert_many(*path, 1);
    }
    fs
}

/// A window on `start`, listed.
fn window<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    start: &str,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let (ws, cx) = setup_workspace(cx, fs, start);
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, start, loaded(start));
    (ws, cx)
}

/// Opens a tab on each of `paths` after the others and waits for each to list.
fn open_tabs(ws: &Entity<Workspace>, cx: &mut VisualTestContext, paths: &[&str]) {
    for path in paths {
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(p(path), at, true, window, cx);
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, path, loaded(path));
    }
}

/// The saved workspace `name`, as the store has it.
fn saved(cx: &mut VisualTestContext, name: &str) -> Option<SavedWorkspace> {
    cx.update(|_, cx| {
        WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get(name)
            .cloned()
    })
}

fn saved_names(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .list()
            .iter()
            .map(|w| w.name.clone())
            .collect()
    })
}

/// The first folder of each tab of a saved workspace.
fn saved_folders(saved: &SavedWorkspace) -> Vec<PathBuf> {
    saved.tabs.iter().map(|t| t.panes[0].clone()).collect()
}

fn shown(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<PathBuf> {
    ws.update(cx, |ws, cx| {
        tab_paths(ws, cx)
            .into_iter()
            .map(|path| path.expect("a folder"))
            .collect()
    })
}

/// "Update with current tabs" in a saved workspace's menu puts the open tabs in it, under its own
/// name and in its place; the toast's Undo puts back the tabs it had (#445).
#[gpui::test]
fn a_saved_workspace_is_updated_with_the_open_tabs(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, folders(&[r"C:\w", r"C:\x", r"C:\y"]), r"C:\w");
    for name in ["Work", "Other"] {
        save_workspace(cx, name);
        keep_as_saved(cx, name);
    }
    open_tabs(&ws, cx, &[r"C:\x", r"C:\y"]);

    pick_for_workspace(cx, "Work", &t!("workspaces.update"));
    assert_eq!(saved_names(cx), ["Work", "Other"], "same name, same place");
    let work = saved(cx, "Work").expect("still saved");
    assert_eq!(saved_folders(&work), [p(r"C:\w"), p(r"C:\x"), p(r"C:\y")]);
    assert_eq!(work.active, 2, "the tab active now");
    let other = saved(cx, "Other").expect("still saved");
    assert_eq!(
        saved_folders(&other),
        [p(r"C:\w")],
        "the others are left alone"
    );

    // The toast says so, and its Undo brings back what it held.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let undo = cx
        .debug_bounds("toast-notice-action-0")
        .expect("the toast offers Undo")
        .center();
    cx.simulate_click(undo, gpui::Modifiers::none());
    cx.run_until_parked();
    let work = saved(cx, "Work").expect("still saved");
    assert_eq!(saved_folders(&work), [p(r"C:\w")], "back as it was");
    assert_eq!(saved_names(cx), ["Work", "Other"]);
}

fn tree_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    // Joined as the list joins them: on Linux `C:\t` is a folder name of its own.
    let t = Path::new(r"C:\t");
    fs.insert_dir(t, vec![dir("alpha"), dir("beta"), file("top.txt", 1)]);
    fs.insert_dir(t.join("alpha"), vec![dir("inner"), file("a1.txt", 1)]);
    fs.insert_dir(t.join("alpha").join("inner"), vec![file("deep.md", 1)]);
    fs.insert_dir(t.join("beta"), vec![file("b1.txt", 1)]);
    fs.insert_many(r"C:\x", 1);
    fs
}

fn sep(parts: &[&str]) -> String {
    parts.join(&arke_core::tree::SEP.to_string())
}

/// The folders expanded in the Details list are saved with the workspace and expanded again when
/// it opens, the nested one once its folder is listed (#760). The last session doesn't keep them.
#[gpui::test]
fn a_workspace_brings_back_the_expanded_folders(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, tree_fs(), r"C:\t");
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.details_tree = true, cx));
    });
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update_in(cx, |v, window, cx| {
        let list = gpui::Focusable::focus_handle(v, cx);
        window.focus(&list, cx);
    });
    let deep = sep(&["alpha", "inner", "deep.md"]);
    // alpha, then its folder inner.
    cx.simulate_keystrokes("home right");
    wait_until(cx, &view, "alpha listed", |v| {
        view_names(v).contains(&sep(&["alpha", "inner"]))
    });
    cx.simulate_keystrokes("right right");
    wait_until(cx, &view, "inner listed", |v| view_names(v).contains(&deep));
    let expanded = vec!["alpha".to_owned(), sep(&["alpha", "inner"])];
    assert_eq!(view.update(cx, |v, _| v.tree_expanded()), expanded);

    save_workspace(cx, "Tree");
    let tree = saved(cx, "Tree").expect("saved");
    assert_eq!(tree.tabs[0].expanded, std::slice::from_ref(&expanded));
    assert!(
        ws.update(cx, |ws, cx| ws
            .session_snapshot(cx)
            .tabs
            .iter()
            .all(|t| t.expanded.is_empty())),
        "the last session keeps none"
    );
    keep_as_saved(cx, "Tree");

    // Elsewhere, then the workspace again: a new tab, with the same folders expanded.
    open_tabs(&ws, cx, &[r"C:\x"]);
    ws.update_in(cx, |ws, window, cx| ws.close_tab(0, window, cx));
    cx.run_until_parked();
    ws.update_in(cx, |ws, window, cx| {
        ws.open_saved_workspace("Tree", window, cx);
    });
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "the expanded folders back", |v| {
        view_names(v).contains(&deep)
    });
    assert_eq!(view.update(cx, |v, _| v.tree_expanded()), expanded);
    assert_eq!(
        view.update(cx, |v, _| view_names(v)),
        [
            "alpha".to_owned(),
            sep(&["alpha", "inner"]),
            deep,
            sep(&["alpha", "a1.txt"]),
            "beta".to_owned(),
            "top.txt".to_owned(),
        ]
    );
}

/// A saved folder that is gone is skipped, and with the tree off nothing is expanded: the
/// workspace still opens on its folder (#760).
#[gpui::test]
fn expanded_folders_that_cannot_come_back_are_dropped(cx: &mut TestAppContext) {
    use crate::settings::SessionTab;
    let (ws, cx) = window(cx, tree_fs(), r"C:\x");
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.details_tree = true, cx));
    });
    cx.run_until_parked();
    let tab = SessionTab {
        panes: vec![p(r"C:\t")],
        active_pane: 0,
        ratio: 0.5,
        pinned: false,
        name: None,
        synced: false,
        home: false,
        page: None,
        expanded: vec![vec![
            "gone".to_owned(),
            sep(&["gone", "deeper"]),
            "beta".to_owned(),
        ]],
        searches: Vec::new(),
        other: serde_json::Map::new(),
    };
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(
                |w| {
                    let _ = w.save("Partly", vec![tab], 0);
                },
                cx,
            );
        });
    });
    ws.update_in(cx, |ws, window, cx| {
        ws.open_saved_workspace("Partly", window, cx);
    });
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "beta expanded", |v| {
        view_names(v).contains(&sep(&["beta", "b1.txt"]))
    });
    assert_eq!(view.update(cx, |v, _| v.tree_expanded()), ["beta"]);
    assert_eq!(
        view.update(cx, |v, _| v.expanded_folders()),
        ["beta"],
        "nothing left waiting"
    );
}

/// Leaving a workspace that keeps the tabs it was saved with closes the open ones: one
/// Ctrl+Shift+T brings all of them back, however many they were, in their places, with the one
/// that was shown in front again. The tab closed before that comes back with the next.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tabs_a_workspace_replaced_come_back_together(cx: &mut TestAppContext) {
    let names: Vec<String> = (0..22).map(|n| format!(r"C:\t{n}")).collect();
    let mut paths: Vec<&str> = names.iter().map(String::as_str).collect();
    paths.extend([r"C:\closed", r"C:\saved"]);
    let (ws, cx) = window(cx, folders(&paths), paths[0]);
    let open = |cx: &mut VisualTestContext, path: &str| {
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(p(path), at, true, window, cx);
        });
        cx.run_until_parked();
    };
    save_workspace(cx, "Start");
    keep_as_saved(cx, "Start");
    for path in &names[1..] {
        open(cx, path);
    }
    open(cx, r"C:\closed");
    cx.simulate_keystrokes("ctrl-w");
    cx.simulate_keystrokes("ctrl-3");
    cx.run_until_parked();
    let before = shown(&ws, cx);
    assert_eq!(before.len(), names.len());

    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(
                |w| {
                    let _ = w.save("Saved", vec![saved_tab(r"C:\saved", false)], 0);
                },
                cx,
            );
        });
    });
    ws.update_in(cx, |ws, window, cx| {
        ws.open_saved_workspace("Saved", window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown(&ws, cx), [p(r"C:\saved")]);

    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    let mut all = before;
    all.push(p(r"C:\saved"));
    assert_eq!(shown(&ws, cx), all);
    assert_eq!(ws.update(cx, |ws, _| ws.active), 2, "the tab shown before");

    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert!(shown(&ws, cx).contains(&p(r"C:\closed")));
}

/// A tab's menu has "Save tabs as workspace…": the card opens offering a name made from the tabs
/// (the first one that isn't pinned, and how many more), and the saved workspace is then listed in
/// the menu, opened with one pick (#829).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tab_menu_saves_and_opens_workspaces(cx: &mut TestAppContext) {
    let (ws, cx) = window(
        cx,
        folders(&[r"C:\Downloads", r"C:\b", r"C:\c"]),
        r"C:\Downloads",
    );
    open_tabs(&ws, cx, &[r"C:\b", r"C:\c"]);
    // c pinned: it goes first, and doesn't name the workspace (it stays in every one).
    ws.update(cx, |ws, cx| ws.toggle_pin(2, cx));
    cx.run_until_parked();
    assert_eq!(shown(&ws, cx), [p(r"C:\c"), p(r"C:\Downloads"), p(r"C:\b")]);

    let save = t!("workspaces.save_tabs").into_owned();
    side_menus::run_tab_menu(cx, 0, &save);
    assert!(workspace_card_shown(cx), "the card opens");
    // The offered name is kept as it is.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(saved_names(cx), ["Downloads + 2"]);
    keep_as_saved(cx, "Downloads + 2");

    // Its tabs closed but the pinned one: the menu lists it with its tab count, and one pick
    // brings it back.
    ws.update_in(cx, |ws, window, cx| {
        ws.close_tab(2, window, cx);
        ws.close_tab(1, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown(&ws, cx), [p(r"C:\c")]);
    let drawn = side_menus::tab_menu_drawn(cx, 0);
    let at = drawn
        .iter()
        .position(|row| *row == save)
        .unwrap_or_else(|| panic!("{drawn:?}"));
    assert_eq!(drawn[at - 1], "-", "a group of its own: {drawn:?}");
    assert_eq!(drawn[at + 1], "Downloads + 2", "{drawn:?}");
    side_menus::pick(cx, "Downloads + 2");
    assert_eq!(
        shown(&ws, cx),
        [p(r"C:\c"), p(r"C:\Downloads"), p(r"C:\b")],
        "the pinned tab isn't doubled"
    );
}

/// The Tabs heading's menu in the sidebar has the same rows, and past eight saved workspaces
/// the rest are behind "More workspaces…", which lists them all (#829).
#[gpui::test]
fn the_tabs_heading_lists_the_first_workspaces(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, folders(&[r"C:\w"]), r"C:\w");
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.tab_layout = crate::settings::TabLayout::Vertical,
                cx,
            );
        });
    });
    cx.run_until_parked();
    for ix in 1..=9 {
        save_workspace(cx, &format!("W{ix}"));
    }
    side_menus::right_click(cx, "tabs-header");
    let labels = side_menus::labels(cx).expect("the heading's menu opens");
    let more = t!("workspaces.more").into_owned();
    assert_eq!(labels[0], t!("workspaces.save_tabs"), "{labels:?}");
    assert!(labels.contains(&"W8".to_owned()), "{labels:?}");
    assert!(!labels.contains(&"W9".to_owned()), "{labels:?}");
    side_menus::pick(cx, &more);
    let all = side_menus::labels(cx).expect("the list opens");
    assert!(all.contains(&"W9".to_owned()), "{all:?}");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
}
