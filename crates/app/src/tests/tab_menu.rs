// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the tab menu's closing rows (#457, #440), naming a pinned tab, and the tabs
//! keeping their widths while several are closed with the mouse (#488): `workspace/tabs.rs`,
//! `workspace/tab_rename.rs`, `workspace/tabstrip.rs`.

use gpui::{Modifiers, MouseButton, point, px, size};

use super::*;
use crate::settings::{Session, SessionTab, SettingsStore, TabLayout};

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

/// A window on `dirs[0]` with a tab on each of the other folders after it, the last one shown.
/// Folders may be spelled differently from each other (`C:\Work`, `c:\work`): each is its own
/// folder in the fake file system.
fn window<'a>(
    cx: &'a mut TestAppContext,
    dirs: &[&str],
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let (ws, cx) = setup_workspace(cx, folders(dirs), dirs[0]);
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "the first folder", loaded(dirs[0]));
    for path in &dirs[1..] {
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(p(path), at, true, window, cx);
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, path, loaded(path));
    }
    (ws, cx)
}

fn layout(cx: &mut VisualTestContext, layout: TabLayout) {
    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(move |st| st.tab_layout = layout, cx));
    });
    cx.run_until_parked();
}

/// The folder of each tab, as written.
fn shown(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    ws.update(cx, |ws, cx| {
        tab_paths(ws, cx)
            .into_iter()
            .map(|path| path.expect("a folder").display().to_string())
            .collect()
    })
}

/// The name each tab was given, as the session saves it.
fn given_names(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<Option<String>> {
    ws.update(cx, |ws, cx| {
        ws.session_snapshot(cx)
            .tabs
            .into_iter()
            .map(|t| t.name)
            .collect()
    })
}

/// Tab `ix`'s menu rows, read and closed again.
fn menu(cx: &mut VisualTestContext, ix: usize) -> Vec<String> {
    let labels = side_menus::tab_menu_labels(cx, ix);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    labels
}

fn pin(ws: &Entity<Workspace>, cx: &mut VisualTestContext, ix: usize) {
    ws.update(cx, |ws, cx| ws.toggle_pin(ix, cx));
    cx.run_until_parked();
}

/// "Close tabs to the right" says "below" in the vertical list, closes the tabs after the one
/// asked, and is not offered where there is nothing after it (#457).
#[gpui::test]
fn close_tabs_to_the_right_closes_what_follows(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\a", r"C:\b", r"C:\c", r"C:\d"]);
    let right = t!("sidebar.close_tabs_right").into_owned();
    let below = t!("sidebar.close_tabs_below").into_owned();

    layout(cx, TabLayout::Horizontal);
    let labels = menu(cx, 1);
    assert!(
        labels.contains(&right) && !labels.contains(&below),
        "{labels:?}"
    );
    assert!(
        !menu(cx, 3).contains(&right),
        "nothing is after the last tab"
    );

    layout(cx, TabLayout::Vertical);
    let labels = menu(cx, 1);
    assert!(
        labels.contains(&below) && !labels.contains(&right),
        "{labels:?}"
    );
    side_menus::run_tab_menu(cx, 1, &below);
    assert_eq!(shown(&ws, cx), [r"C:\a", r"C:\b"]);
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1, "the tab asked stays");
}

/// The tabs closed to the right are brought back by Ctrl+Shift+T, and the pinned ones after the
/// tab asked (it is pinned too) stay: "Close other tabs" spares pinned tabs and so do these.
#[gpui::test]
fn closing_to_the_right_spares_pinned_tabs(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\a", r"C:\b", r"C:\c", r"C:\d"]);
    // c, then d: pinned tabs go first, so the order is c, d, a, b.
    pin(&ws, cx, 2);
    pin(&ws, cx, 3);
    assert_eq!(shown(&ws, cx), [r"C:\c", r"C:\d", r"C:\a", r"C:\b"]);

    layout(cx, TabLayout::Horizontal);
    side_menus::run_tab_menu(cx, 0, &t!("sidebar.close_tabs_right"));
    assert_eq!(
        shown(&ws, cx),
        [r"C:\c", r"C:\d"],
        "the pinned tab after it stays"
    );
    assert_eq!(ws.update(cx, |ws, cx| pinned_tabs(ws, cx)), [true, true]);

    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert_eq!(shown(&ws, cx).len(), 3, "a closed tab comes back");
}

/// "Close duplicate tabs" closes the tabs on a folder an earlier tab shows, whatever the spelling
/// of its path, keeping the first of each (#440). It is only offered where it would close one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
fn close_duplicate_tabs_keeps_the_first_of_each_folder(cx: &mut TestAppContext) {
    let (ws, cx) = window(
        cx,
        &[r"C:\Work", r"C:\Other", r"c:\work", r"C:\Solo", r"C:\WORK"],
    );
    let dups = t!("sidebar.close_duplicate_tabs").into_owned();
    ws.update_in(cx, |ws, window, cx| ws.activate(1, window, cx));
    assert!(menu(cx, 1).contains(&dups));
    side_menus::run_tab_menu(cx, 1, &dups);
    assert_eq!(shown(&ws, cx), [r"C:\Work", r"C:\Other", r"C:\Solo"]);
    assert!(
        !menu(cx, 0).contains(&dups),
        "no duplicates left: no such row"
    );
}

/// The active tab stays even when an earlier tab shows the same folder; that one closes instead.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
fn close_duplicate_tabs_keeps_the_active_one(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\Work", r"C:\Other", r"c:\work"]);
    // The last tab (c:\work) is the active one.
    assert_eq!(ws.update(cx, |ws, _| ws.active), 2);
    ws.update_in(cx, Workspace::close_duplicate_tabs);
    cx.run_until_parked();
    assert_eq!(shown(&ws, cx), [r"C:\Other", r"c:\work"]);
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1, "still the active tab");
}

/// A pinned tab is never closed as a duplicate, and an unpinned tab on its folder is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
fn close_duplicate_tabs_spares_pinned_tabs(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\Work", r"C:\Other", r"c:\work", r"C:\Work"]);
    // The third tab pinned: it goes first.
    pin(&ws, cx, 2);
    ws.update_in(cx, |ws, window, cx| ws.activate(2, window, cx));
    assert_eq!(
        shown(&ws, cx),
        [r"c:\work", r"C:\Work", r"C:\Other", r"C:\Work"]
    );
    ws.update_in(cx, Workspace::close_duplicate_tabs);
    cx.run_until_parked();
    assert_eq!(shown(&ws, cx), [r"c:\work", r"C:\Other"]);
    assert_eq!(ws.update(cx, |ws, cx| pinned_tabs(ws, cx)), [true, false]);
}

/// Only a pinned tab has "Rename"; the name replaces the folder's, is saved with the pin, and goes
/// when it is cleared (#roadmap: rename pinned tabs).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_tab_is_renamed_from_its_menu(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\a", r"C:\b"]);
    layout(cx, TabLayout::Horizontal);
    let rename = t!("menu.rename").into_owned();
    assert!(!menu(cx, 1).contains(&rename), "an unpinned tab has none");

    // b pinned: it goes first.
    pin(&ws, cx, 1);
    assert!(menu(cx, 0).contains(&rename));
    side_menus::run_tab_menu(cx, 0, &rename);
    cx.simulate_input("Docs");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(tab_names(cx), ["Docs", "a"]);
    assert_eq!(
        given_names(&ws, cx),
        [Some("Docs".to_owned()), None],
        "saved with the pin"
    );

    // Escape leaves it as it was.
    side_menus::run_tab_menu(cx, 0, &rename);
    cx.simulate_input("Other");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(tab_names(cx), ["Docs", "a"]);

    // The box starts with the name; emptied, the folder's name is back.
    side_menus::run_tab_menu(cx, 0, &rename);
    cx.simulate_keystrokes("backspace enter");
    cx.run_until_parked();
    assert_eq!(tab_names(cx), ["b", "a"]);
    assert_eq!(given_names(&ws, cx), [None, None]);
}

/// A name goes with the pin: unpinning drops it, and a closed named tab comes back named.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_name_goes_with_the_pin(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\a", r"C:\b"]);
    let rename = t!("menu.rename").into_owned();
    pin(&ws, cx, 1);
    side_menus::run_tab_menu(cx, 0, &rename);
    cx.simulate_input("Docs");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    ws.update_in(cx, |ws, window, cx| ws.close_tab(0, window, cx));
    cx.run_until_parked();
    assert_eq!(tab_names(cx), ["a"]);
    cx.simulate_keystrokes("ctrl-shift-t");
    cx.run_until_parked();
    assert_eq!(
        tab_names(cx),
        ["Docs", "a"],
        "named again when it comes back"
    );

    pin(&ws, cx, 0);
    assert_eq!(tab_names(cx), ["b", "a"], "unpinned: the folder's name");
    pin(&ws, cx, 0);
    assert_eq!(tab_names(cx), ["b", "a"], "pinned again: not named");
}

/// A named pinned tab in a saved session comes back named, and a session saved before names
/// existed still loads.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_name_is_saved_and_loaded(cx: &mut TestAppContext) {
    let tab = |path: &str, pinned: bool, name: Option<&str>| SessionTab {
        panes: vec![p(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned,
        name: name.map(str::to_owned),
        synced: false,
        home: false,
        page: None,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    };
    let session = Session {
        workspace: None,
        split: None,
        tabs: vec![tab(r"C:\p", true, Some("Docs")), tab(r"C:\q", false, None)],
        active: 0,
        other: serde_json::Map::new(),
    };
    // Written and read back as a file does.
    let text = serde_json::to_string(&session).expect("a session is written");
    let read: Session = serde_json::from_str(&text).expect("and read back");
    assert_eq!(read, session);
    assert!(text.contains(r#""name":"Docs""#), "{text}");
    let old: SessionTab =
        serde_json::from_str(r#"{"panes":["C:\\p"],"pinned":true}"#).expect("an old file loads");
    assert_eq!(old.name, None);

    let services = Services {
        fs: folders(&[r"C:\p", r"C:\q"]),
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
        crate::workspace::bind_keys(cx);
    });
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            p(r"C:\p"),
            false,
            Some(read),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(tab_names(cx), ["Docs", "q"]);
    assert_eq!(given_names(&ws, cx), [Some("Docs".to_owned()), None]);
}

fn tab_width(cx: &mut VisualTestContext, ix: usize) -> gpui::Pixels {
    let id: &'static str = format!("tab-{ix}").leak();
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("tab {ix} should be drawn"))
        .size
        .width
}

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// Closing tabs in a row with the mouse on the horizontal strip: the tabs left keep their widths
/// (so the next tab's close button is under the pointer), until the pointer leaves the strip
/// (#488). The vertical list is not affected.
#[gpui::test]
fn tabs_keep_their_widths_while_closing_with_the_mouse(cx: &mut TestAppContext) {
    let dirs = [
        r"C:\a", r"C:\b", r"C:\c", r"C:\d", r"C:\e", r"C:\f", r"C:\g",
    ];
    let (ws, cx) = window(cx, &dirs);
    // Seven tabs are squeezed here (the strip is the window less the sidebar); four aren't.
    cx.simulate_resize(size(px(1400.), px(700.)));
    layout(cx, TabLayout::Horizontal);
    settle(cx);

    // The pointer rests on the tab, which is closed as its close button or a middle click closes
    // it.
    let middle_click = |cx: &mut VisualTestContext, ix: usize| {
        let id: &'static str = format!("tab-{ix}").leak();
        let at = cx.debug_bounds(id).expect("the tab is drawn").center();
        cx.simulate_mouse_move(at, None, Modifiers::none());
        settle(cx);
        ws.update_in(cx, |ws, window, cx| ws.close_tab_with_mouse(ix, window, cx));
        settle(cx);
    };
    let before = tab_width(cx, 1);
    middle_click(cx, 1);
    assert_eq!(shown(&ws, cx).len(), 6);
    assert_eq!(
        tab_width(cx, 1),
        before,
        "the next tab has the width of the closed one"
    );
    middle_click(cx, 1);
    middle_click(cx, 1);
    assert_eq!(shown(&ws, cx).len(), 4);
    assert_eq!(tab_width(cx, 1), before, "still, after closing several");

    // The pointer leaves the strip: the tabs take their normal widths.
    cx.simulate_mouse_move(point(px(500.), px(650.)), None, Modifiers::none());
    settle(cx);
    let after = tab_width(cx, 1);
    assert!(
        after > before,
        "fewer tabs share the strip again: {before:?} then {after:?}"
    );
}

/// With the tabs in the sidebar's list nothing is held: the rows keep their size anyway, and no
/// width is left behind for the strip if the layout changes later.
#[gpui::test]
fn the_vertical_list_holds_nothing(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\a", r"C:\b", r"C:\c", r"C:\d"]);
    layout(cx, TabLayout::Vertical);
    settle(cx);
    let id: &'static str = "tab-1";
    let at = cx.debug_bounds(id).expect("the tab is drawn").center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
    settle(cx);
    assert_eq!(shown(&ws, cx).len(), 3);
    layout(cx, TabLayout::Horizontal);
    settle(cx);
    let normal = tab_width(cx, 1);
    cx.simulate_mouse_move(point(px(500.), px(650.)), None, Modifiers::none());
    settle(cx);
    assert_eq!(
        tab_width(cx, 1),
        normal,
        "no held width came out of the vertical list"
    );
}
