// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the keyboard in the sidebar, F6 between the parts of the window and Tab and
//! Shift+Tab between its stops (`workspace/sidebar_keys.rs`, #322): a screen reader user couldn't
//! reach the sidebar at all, not even to switch drives.

use std::sync::Arc;

use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};

use super::*;
use crate::shell::{Place, PlaceKind};

/// `C:\` with `music` and `work`, and `D:\` with `games`.
fn fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("music"), dir("work")]);
    fs.insert_dir(r"C:\work", vec![dir("reports"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\work\reports", Vec::new());
    fs.insert_dir(r"C:\music", Vec::new());
    fs.insert_dir(r"D:\", vec![dir("games")]);
    fs.insert_dir(r"D:\games", Vec::new());
    fs
}

fn drive(letter: char) -> Place {
    Place {
        label: format!("Local Disk ({letter}:)"),
        path: PathBuf::from(format!(r"{letter}:\")),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    }
}

/// A window on `C:\work`, with drives `C:` and `D:` under This PC.
fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    window_following(cx, true)
}

/// The same window with the tree following the current folder or not. Not following, the tree
/// shows the drives closed (#416).
fn window_following(
    cx: &mut TestAppContext,
    follow: bool,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().extend([drive('C'), drive('D')]);
    // The tree opens to the folder: off by default (#416), most of these tests are about it.
    cx.update(|cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.sidebar_follow = follow, cx));
    });
    let (ws, cx) = setup_workspace_with(cx, fs(), shell, r"C:\work");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\work")(v) && v.places.len() > 2
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    let row = if follow {
        "sidebar work"
    } else {
        "sidebar Local Disk (C:)"
    };
    settle(cx, "the tree shows its rows", |cx| {
        cx.debug_bounds(row).is_some()
    });
    (ws, cx)
}

fn refresh(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn settle(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn key(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    refresh(cx);
}

fn region(_ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> &'static str {
    keyboard_region(cx)
}

/// Where the keyboard is, as a screen reader finds it from the element that has the focus (the
/// stops of `workspace/sidebar_keys.rs`): "list<pane>" (a pane's file list, or the Home or
/// Recycle Bin page as pane 0), "sidebar", "path", "toolbar:<the button it is on>" ("?" for
/// none), "search" (the search box, its panel, or a page's search box) or "none" (a menu, a
/// rename box, a page that isn't a stop).
pub(super) fn keyboard_stop(cx: &mut VisualTestContext) -> String {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let Some(holder) = screen.focus_holder() else {
        return "none".to_owned();
    };
    if holder.made_as("sidebar") {
        return "sidebar".to_owned();
    }
    if holder.made_as("pane-row") || holder.made_as("recycle-commands") {
        let on = screen
            .focused()
            .filter(|n| n.id() != holder.id())
            .map_or("?", |n| n.label());
        return format!("toolbar:{on}");
    }
    if holder.made_as("search-panel") {
        return "search".to_owned();
    }
    if holder.made_as("home-scroll") || holder.made_as("recycle-bin") {
        return "list0".to_owned();
    }
    if holder.made_as("file-list") {
        let pane = screen
            .in_order()
            .into_iter()
            .filter(|n| n.made_as("file-list"))
            .position(|n| n.id() == holder.id());
        return pane.map_or_else(|| "none".to_owned(), |pane| format!("list{pane}"));
    }
    if holder.made_as("tag-list") || holder.ancestors().iter().any(|n| n.made_as("tag-list")) {
        return "tags".to_owned();
    }
    if holder.role() == "TextInput" {
        let above = holder.ancestors();
        if above.iter().any(|n| n.made_as("path-bar")) {
            return "path".to_owned();
        }
        // A box in the list is a rename box; the others are the search boxes.
        if !above.iter().any(|n| n.made_as("file-list")) {
            return "search".to_owned();
        }
    }
    "none".to_owned()
}

/// The part of the window the keyboard is in, as F6 goes round them: "list", "sidebar", "path",
/// "toolbar" or "search" (see [`keyboard_stop`]).
pub(super) fn keyboard_region(cx: &mut VisualTestContext) -> &'static str {
    let stop = keyboard_stop(cx);
    match stop.as_str() {
        "sidebar" => "sidebar",
        "path" => "path",
        "search" => "search",
        "tags" => "tags",
        at if at.starts_with("toolbar:") => "toolbar",
        _ => "list",
    }
}

fn cursor(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    ws.update(cx, |ws, cx| ws.sidebar().read(cx).cursor())
}

/// F6 goes from the list to the sidebar, the path bar, the pane row's buttons, the search box, the
/// list of tags and back; Shift+F6 the other way. In the sidebar the cursor starts on the current
/// folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f6_goes_round_the_window(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    assert_eq!(region(&ws, cx), "list");
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "sidebar");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(r"tree-1-C:\work"));
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "path");
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "toolbar");
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "search");
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "tags");
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "list");
    key(cx, "shift-f6");
    assert_eq!(region(&ws, cx), "tags");
    key(cx, "shift-f6");
    assert_eq!(region(&ws, cx), "search");
    key(cx, "shift-f6");
    assert_eq!(region(&ws, cx), "toolbar");
    key(cx, "shift-f6");
    assert_eq!(region(&ws, cx), "path");
    key(cx, "shift-f6");
    assert_eq!(region(&ws, cx), "sidebar");
    key(cx, "escape");
    assert_eq!(region(&ws, cx), "list", "Escape goes back to the list");
}

/// #416: the tree doesn't follow the folder, so it may not show it. F6 lands on the folder's own
/// row when the tree shows it, as in File Explorer, else on the nearest folder above it that it
/// does, and nothing opens for it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f6_lands_on_the_current_folder_when_the_tree_does_not_follow(cx: &mut TestAppContext) {
    // The tree opened to the folder while it followed, then following was turned off.
    let (ws, cx) = window(cx);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.sidebar_follow = false, cx));
    });
    assert_eq!(cursor(&ws, cx), None);
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "sidebar");
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(r"tree-1-C:\work"),
        "the folder's own row"
    );
}

/// The folder isn't in the tree (its drive is closed): F6 lands on the nearest row above it, and
/// the tree stays as it is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f6_lands_on_the_nearest_folder_above_when_the_current_one_is_hidden(cx: &mut TestAppContext) {
    let (ws, cx) = window_following(cx, false);
    assert!(
        cx.debug_bounds("sidebar work").is_none(),
        "the drive is closed"
    );
    key(cx, "f6");
    assert_eq!(region(&ws, cx), "sidebar");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(r"tree-0-C:\"));
    assert!(
        !ws.update(cx, |ws, cx| ws
            .sidebar()
            .read(cx)
            .tree()
            .is_open(Path::new(r"C:\"), false)),
        "nothing opens for it"
    );
}

/// Every row the cursor reaches walking down from the first one (F6, Home, then Down).
fn walk_down(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    key(cx, "f6");
    key(cx, "home");
    let mut seen = Vec::new();
    for _ in 0..40 {
        let Some(at) = cursor(ws, cx) else { break };
        if seen.last() == Some(&at) {
            break;
        }
        seen.push(at);
        key(cx, "down");
    }
    key(cx, "escape");
    seen
}

/// #463: the favorite tiles belong to Favorites. Hiding Home leaves them in the keyboard walk,
/// hiding Favorites takes them out of it; Tab still goes round the same parts of the window.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_keyboard_walk_skips_the_hidden_favorites_not_the_hidden_home(cx: &mut TestAppContext) {
    use crate::settings::SidebarSection;
    let (ws, cx) = window(cx);
    let hide = |cx: &mut VisualTestContext, sections: Vec<SidebarSection>| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(move |st| st.hidden_sections = sections, cx);
            });
        });
        refresh(cx);
    };
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.favorites = Some(vec![PathBuf::from(r"C:\music")]),
                cx,
            );
        });
    });
    refresh(cx);
    let tile = r"tile-C:\music".to_owned();
    assert!(
        walk_down(&ws, cx).contains(&tile),
        "shown: the tile is a stop"
    );

    hide(cx, vec![SidebarSection::Home]);
    assert!(
        walk_down(&ws, cx).contains(&tile),
        "Home hidden: the tiles stay"
    );

    for hidden in [
        vec![SidebarSection::Favorites],
        vec![SidebarSection::Home, SidebarSection::Favorites],
    ] {
        hide(cx, hidden.clone());
        let walked = walk_down(&ws, cx);
        assert!(
            walked.iter().all(|at| !at.starts_with("tile-")),
            "{hidden:?}: no tile is a stop: {walked:?}"
        );
        assert!(
            walked.iter().any(|at| at.starts_with("tree-")),
            "{hidden:?}: the tree is still walked: {walked:?}"
        );
        assert_eq!(stop(&ws, cx), "list0");
        let forward = round(&ws, cx, "tab");
        assert_eq!(
            parts(&forward),
            ["sidebar", "path", "toolbar", "search"],
            "{hidden:?}: {forward:?}"
        );
    }
}

/// #648: walking down, the Favorites heading comes before its tiles, and collapsed it takes them
/// out of the walk with its list; expanded again, they are back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_keyboard_walk_meets_the_favorites_heading_before_its_tiles(cx: &mut TestAppContext) {
    use crate::settings::SidebarSection;
    let (ws, cx) = window(cx);
    let set = |cx: &mut VisualTestContext, f: Box<dyn FnOnce(&mut crate::settings::Settings)>| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
        });
        refresh(cx);
    };
    set(
        cx,
        Box::new(|st| st.favorites = Some(vec![PathBuf::from(r"C:\music")])),
    );
    let heading = "section-pin-list-label".to_owned();
    let tile = r"tile-C:\music".to_owned();
    let walked = walk_down(&ws, cx);
    let at = |name: &String| walked.iter().position(|w| w == name);
    assert!(
        at(&heading).zip(at(&tile)).is_some_and(|(h, t)| h < t),
        "the heading, then its tile: {walked:?}"
    );

    set(
        cx,
        Box::new(|st| st.toggle_collapsed(SidebarSection::Favorites)),
    );
    let walked = walk_down(&ws, cx);
    assert!(walked.contains(&heading), "the heading stays: {walked:?}");
    assert!(
        walked.iter().all(|w| !w.starts_with("tile-")),
        "collapsed, no tile is a stop: {walked:?}"
    );

    set(
        cx,
        Box::new(|st| st.toggle_collapsed(SidebarSection::Favorites)),
    );
    assert!(walk_down(&ws, cx).contains(&tile), "expanded, it is back");
}

/// The arrow keys walk the tree: Left goes up to the folder above, collapses it, Down reaches
/// the next drive, Right expands it and steps in, Enter opens a folder (the keyboard goes to the
/// list, as after a click).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_arrow_keys_switch_drives(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    key(cx, "f6");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(r"tree-1-C:\work"));
    key(cx, "left");
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(r"tree-0-C:\"),
        "up to the drive"
    );
    key(cx, "left");
    assert!(
        !ws.update(cx, |ws, cx| ws
            .sidebar()
            .read(cx)
            .tree()
            .is_open(Path::new(r"C:\"), false)),
        "the drive collapses"
    );
    key(cx, "down");
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(r"tree-0-D:\"),
        "the next drive"
    );
    key(cx, "right");
    settle(cx, "D: lists its folders", |cx| {
        cx.debug_bounds("sidebar games").is_some()
    });
    key(cx, "right");
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(r"tree-1-D:\games"),
        "into D:"
    );
    key(cx, "up");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(r"tree-0-D:\"));
    key(cx, "enter");
    wait_until(cx, &view, "D: open", loaded(r"D:\"));
    refresh(cx);
    assert_eq!(region(&ws, cx), "list");
    // Back in the sidebar, the cursor is where it was.
    key(cx, "f6");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(r"tree-0-D:\"));
    key(cx, "home");
    let first = cursor(&ws, cx);
    key(cx, "end");
    assert_ne!(cursor(&ws, cx), first, "Home and End reach both ends");
}

/// A click in the sidebar leaves the keyboard in the list, as before: the sidebar takes it only
/// through F6.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_click_in_the_sidebar_leaves_the_keyboard_in_the_list(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let heading = cx
        .debug_bounds("this-pc-header")
        .expect("This PC's heading")
        .center();
    for (count, at) in [(1, heading), (2, heading)] {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count: count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count: count,
        });
        refresh(cx);
        assert_eq!(region(&ws, cx), "list");
    }
}

/// The path bar's folders have the same menu as the sidebar's: a right-click on `C:` shows the
/// drive's (Disk Cleanup, Properties), on `work` the folder's; the empty end of the bar keeps the
/// bar's own menu (#257).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_path_bar_folders_have_the_sidebar_menu(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let labels = |cx: &mut VisualTestContext| side_menus::labels(cx).unwrap_or_default();
    let right_click = |cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>| {
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        refresh(cx);
    };
    let drive = cx
        .debug_bounds("crumb-0")
        .expect("C: in the path bar")
        .center();
    right_click(cx, drive);
    let menu = labels(cx);
    assert!(
        menu.contains(&t!("menu.disk_cleanup").into_owned()),
        "{menu:?}"
    );
    assert!(
        menu.contains(&t!("menu.properties").into_owned()),
        "{menu:?}"
    );
    key(cx, "escape");

    let folder = cx
        .debug_bounds("crumb-1")
        .expect("work in the path bar")
        .center();
    right_click(cx, folder);
    let menu = labels(cx);
    assert!(
        menu.contains(&t!("sidebar.open_in_new_tab").into_owned()),
        "{menu:?}"
    );
    assert!(
        !menu.contains(&t!("menu.disk_cleanup").into_owned()),
        "{menu:?}"
    );
}

// ─── Tab and Shift+Tab walk the stops (#322) ───

/// Where Tab sees the keyboard (`workspace/sidebar_keys.rs`): "list0", "sidebar", "path",
/// "toolbar:<button>", "search" or "none".
fn stop(_ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    keyboard_stop(cx)
}

/// Presses `keys` until the keyboard is back where it started; the stops visited on the way,
/// the last one (the start) left out.
fn round(ws: &Entity<Workspace>, cx: &mut VisualTestContext, keys: &str) -> Vec<String> {
    let start = stop(ws, cx);
    round_to(ws, cx, keys, &start)
}

/// Presses `keys` until the keyboard is on `end`; the stops it was on before that.
fn round_to(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    keys: &str,
    end: &str,
) -> Vec<String> {
    let mut went = Vec::new();
    for _ in 0..80 {
        key(cx, keys);
        let at = stop(ws, cx);
        if at == end {
            return went;
        }
        went.push(at);
    }
    panic!("{keys} never reached {end}: {went:?}");
}

/// The stops with the pane row's buttons (and the box with its panel) counted once.
fn parts(went: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for at in went {
        let part = if at.starts_with("toolbar:") {
            "toolbar"
        } else {
            at.as_str()
        };
        if out.last() != Some(&part) {
            out.push(part);
        }
    }
    out
}

/// The row's buttons in the order they were visited.
fn buttons(went: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for at in went {
        if let Some(button) = at.strip_prefix("toolbar:")
            && out.last() != Some(&button)
        {
            out.push(button);
        }
    }
    out
}

/// Tab goes list, sidebar, path bar, the pane row (one stop), the search box and its panel, and
/// round to the list; Shift+Tab goes the other way (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_walks_every_stop_and_shift_tab_walks_back(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    assert_eq!(stop(&ws, cx), "list0");
    let forward = round(&ws, cx, "tab");
    assert_eq!(
        parts(&forward),
        ["sidebar", "path", "toolbar", "search"],
        "{forward:?}"
    );
    let row = buttons(&forward);
    assert_eq!(row.len(), 1, "the row is one stop: {forward:?}");
    assert!(
        row.iter().all(|b| *b != "?"),
        "the row is on a button: {forward:?}"
    );
    assert_eq!(
        forward
            .iter()
            .filter(|at| at.starts_with("toolbar:"))
            .count(),
        1,
        "Tab goes through the row in one step: {forward:?}"
    );
    assert_eq!(stop(&ws, cx), "list0");

    let back = round(&ws, cx, "shift-tab");
    assert_eq!(
        parts(&back),
        ["search", "toolbar", "path", "sidebar"],
        "{back:?}"
    );
    let mut reversed = buttons(&back);
    reversed.reverse();
    assert_eq!(reversed, row, "the same buttons, the other way round");
}

/// Tab and Shift+Tab from the search box, the path bar and the sidebar tree.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_goes_on_from_the_search_box_the_path_bar_and_the_tree(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    key(cx, "ctrl-f");
    assert_eq!(stop(&ws, cx), "search");
    key(cx, "shift-tab");
    let last = stop(&ws, cx);
    assert!(last.starts_with("toolbar:"), "{last}");
    key(cx, "tab");
    assert_eq!(stop(&ws, cx), "search", "and forward again");
    // Past the search panel straight to the list, as in File Explorer (#795): Alt+Down is
    // the way into the panel.
    key(cx, "tab");
    assert_eq!(stop(&ws, cx), "list0", "the box, then the list");

    key(cx, "ctrl-l");
    assert_eq!(stop(&ws, cx), "path");
    key(cx, "tab");
    assert!(stop(&ws, cx).starts_with("toolbar:"));
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "path");
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "sidebar");

    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "list0");
    key(cx, "f6");
    assert_eq!(stop(&ws, cx), "sidebar");
    key(cx, "tab");
    assert_eq!(stop(&ws, cx), "path");
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "sidebar");
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "list0");
}

/// Tab in the list leaves the list: it never moves between items.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_in_the_list_does_not_move_between_items(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    key(cx, "home");
    let before = view.update(cx, |v, _| v.cursor);
    key(cx, "tab");
    assert_eq!(stop(&ws, cx), "sidebar");
    assert_eq!(view.update(cx, |v, _| v.cursor), before);
}

/// Dual pane: the other pane's list is the next stop after this one's, and Shift+Tab comes back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_reaches_the_other_pane_and_shift_tab_comes_back(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let left = ws.update(cx, |ws, _| ws.active_view().clone());
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    wait_until(cx, &right, "the new side's first folder", |v| {
        v.model.as_ref().is_some_and(|m| m.complete)
    });
    refresh(cx);
    assert_eq!(stop(&ws, cx), "list1", "the new side has the keyboard");
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 1);

    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "list0");
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);
    key(cx, "tab");
    assert_eq!(
        stop(&ws, cx),
        "list1",
        "Tab from the left list reaches the right one"
    );
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 1);
    key(cx, "tab");
    assert_eq!(stop(&ws, cx), "sidebar", "and on from the right one");
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "list1");

    // The whole round: back to the right list through the left one.
    let forward = round(&ws, cx, "tab");
    assert_eq!(
        parts(&forward),
        ["sidebar", "path", "toolbar", "search", "list0"],
        "{forward:?}"
    );
}

/// Presses `keys` until the keyboard is on the sidebar (at most `max` times); the stops it was on
/// before that, and whether it got there.
fn until_sidebar(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    keys: &str,
    max: usize,
) -> (Vec<String>, bool) {
    let mut went = Vec::new();
    for _ in 0..max {
        key(cx, keys);
        let at = stop(ws, cx);
        if at == "sidebar" {
            return (went, true);
        }
        went.push(at);
    }
    (went, false)
}

/// The Home page is a stop of its own (its sections are more, see `tests/tests_home_keys.rs`), and the
/// rest of the round is the same.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_walks_the_stops_from_the_home_page(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    open_home(cx, false);
    refresh(cx);
    for _ in 0..6 {
        if stop(&ws, cx) == "list0" {
            break;
        }
        key(cx, "f6");
    }
    assert_eq!(stop(&ws, cx), "list0", "the page has the keyboard");
    // The pane row and the search box aren't drawn under a page: the page and the sidebar are
    // the only stops, and Tab never lands on a control that isn't there.
    for keys in ["tab", "shift-tab"] {
        let (went, got) = until_sidebar(&ws, cx, keys, 12);
        assert!(got, "{keys}: never reached the sidebar, went {went:?}");
        assert!(went.iter().all(|s| s == "list0"), "{keys}: {went:?}");
        // And on from the sidebar: back on the page.
        key(cx, keys);
        assert_eq!(stop(&ws, cx), "list0", "{keys} from the sidebar");
    }
}

/// The Recycle Bin page is a stop like the Home page: Tab takes the keyboard off it to the
/// sidebar and back (it went nowhere before), Shift+Tab the other way (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_walks_the_stops_from_the_recycle_bin(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    open_recycle(cx);
    refresh(cx);
    for _ in 0..6 {
        if stop(&ws, cx) == "list0" {
            break;
        }
        key(cx, "f6");
    }
    assert_eq!(stop(&ws, cx), "list0", "the page has the keyboard");
    for keys in ["tab", "shift-tab"] {
        key(cx, keys);
        assert_eq!(stop(&ws, cx), "sidebar", "{keys}");
        key(cx, keys);
        assert_eq!(stop(&ws, cx), "list0", "{keys} back");
    }
}

/// With a context menu open, or while renaming, Tab doesn't walk to another region.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_stays_put_in_a_menu_and_in_a_rename_box(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    key(cx, "home");
    key(cx, "shift-f10");
    settle(cx, "the menu opens", |cx| {
        view.update(cx, |v, _| v.context_menu.open.is_some())
    });
    for keys in ["tab", "shift-tab"] {
        key(cx, keys);
        assert_eq!(stop(&ws, cx), "none", "{keys} in the menu");
        assert!(
            view.update(cx, |v, _| v.context_menu.open.is_some()),
            "{keys}"
        );
    }
    key(cx, "escape");
    settle(cx, "the menu closes", |cx| {
        view.update(cx, |v, _| v.context_menu.open.is_none())
    });

    key(cx, "home");
    key(cx, "f2");
    assert!(view.update(cx, |v, _| v.renaming.is_some()));
    // Tab in the rename box commits and goes on to the next item: still renaming, no stop.
    key(cx, "tab");
    assert!(view.update(cx, |v, _| v.renaming.is_some()));
    assert_eq!(stop(&ws, cx), "none");
    key(cx, "escape");
}

/// Tab in the path bar completes only what was typed, and moves on once there is nothing more
/// to complete: it never traps the keyboard.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_in_the_path_bar_completes_typed_text_then_moves_on(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    // Untouched text: Tab moves on at once.
    key(cx, "ctrl-l");
    assert_eq!(stop(&ws, cx), "path");
    key(cx, "tab");
    assert!(stop(&ws, cx).starts_with("toolbar:"), "{}", stop(&ws, cx));

    key(cx, "ctrl-l");
    cx.simulate_input(r"C:\work\re");
    settle(cx, "suggestions", |cx| {
        view.update(cx, |v, _| v.suggestion_names() == ["reports"])
    });
    key(cx, "tab");
    assert_eq!(
        view.update(cx, |v, cx| v.path_text(cx)),
        r"C:\work\reports\"
    );
    assert_eq!(stop(&ws, cx), "path", "Tab completed it");
    key(cx, "tab");
    assert!(stop(&ws, cx).starts_with("toolbar:"), "{}", stop(&ws, cx));
}

/// Whether a screen reader was told `text` (a status line read as it changes).
fn told(cx: &mut VisualTestContext, text: &str) -> bool {
    screen::connect(cx);
    screen::Screen::read(cx)
        .with_role("Status")
        .any(|n| n.label() == text)
}

/// #836: Shift+Alt with the arrows moves the favorite under the cursor, as a drag does: a tile
/// among the tiles, a folder of the list in the list, Home and End to the first or last place.
/// The order is saved, the cursor stays on the favorite, and a screen reader is told where it
/// went. A row that isn't a favorite doesn't move.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_alt_arrows_move_a_favorite_in_the_sidebar(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let p = |s: &str| PathBuf::from(s);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.favorites = Some(vec![p(r"C:\music"), p(r"C:\work"), p(r"D:\games")]);
                    st.pinned = vec![p(r"C:\work\reports"), p(r"D:\")];
                },
                cx,
            );
        });
    });
    refresh(cx);
    let tiles = |cx: &mut VisualTestContext| settings(cx).favorites.unwrap_or_default();
    let walk_to = |cx: &mut VisualTestContext, row: &str| {
        key(cx, "home");
        for _ in 0..40 {
            if cursor(&ws, cx).as_deref() == Some(row) {
                return;
            }
            key(cx, "down");
        }
        panic!("{row} isn't walked to: on {:?}", cursor(&ws, cx));
    };
    key(cx, "f6");
    let music = r"tile-C:\music";
    walk_to(cx, music);

    key(cx, "alt-shift-down");
    assert_eq!(tiles(cx), [p(r"C:\work"), p(r"C:\music"), p(r"D:\games")]);
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(music),
        "the cursor stays on it"
    );
    assert!(told(cx, &t!("a11y.position", position = "2", count = "3")));
    key(cx, "alt-shift-end");
    assert_eq!(tiles(cx), [p(r"C:\work"), p(r"D:\games"), p(r"C:\music")]);
    assert!(told(cx, &t!("a11y.position", position = "3", count = "3")));
    key(cx, "alt-shift-down");
    assert_eq!(
        tiles(cx),
        [p(r"C:\work"), p(r"D:\games"), p(r"C:\music")],
        "already last"
    );
    key(cx, "alt-shift-home");
    assert_eq!(tiles(cx), [p(r"C:\music"), p(r"C:\work"), p(r"D:\games")]);
    assert_eq!(cursor(&ws, cx).as_deref(), Some(music));
    assert!(told(cx, &t!("a11y.position", position = "1", count = "3")));

    // A folder of the list moves in the list.
    let reports = r"ftree-0-C:\work\reports";
    walk_to(cx, reports);
    key(cx, "alt-shift-down");
    assert_eq!(settings(cx).pinned, [p(r"D:\"), p(r"C:\work\reports")]);
    assert_eq!(cursor(&ws, cx).as_deref(), Some(reports));
    assert!(told(cx, &t!("a11y.position", position = "2", count = "2")));
    key(cx, "alt-shift-up");
    assert_eq!(settings(cx).pinned, [p(r"C:\work\reports"), p(r"D:\")]);

    // A folder under This PC isn't a favorite: nothing moves.
    walk_to(cx, r"tree-1-C:\work");
    key(cx, "alt-shift-up");
    assert_eq!(tiles(cx), [p(r"C:\music"), p(r"C:\work"), p(r"D:\games")]);
    assert_eq!(settings(cx).pinned, [p(r"C:\work\reports"), p(r"D:\")]);
    assert_eq!(cursor(&ws, cx).as_deref(), Some(r"tree-1-C:\work"));
}

/// The sidebar's rows follow the density like the file list (#438): compact rows in compact
/// density, the standard height otherwise (comfortable keeps it, as before).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sidebar_rows_follow_the_density(cx: &mut TestAppContext) {
    use crate::settings::Density;
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let mut tiles = Vec::new();
    for (density, side, list) in [
        (Density::Compact, 24., 21.),
        (Density::Standard, 32., 32.),
        (Density::Comfortable, 32., 40.),
    ] {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx)
                .update(cx, |s, cx| s.update(|st| st.density = density, cx));
        });
        refresh(cx);
        let tree = cx.debug_bounds("sidebar work").expect("work in the tree");
        let tab = cx.debug_bounds("tab-0").expect("the tab in the sidebar");
        assert_eq!(tree.size.height, gpui::px(side), "{density:?}: tree row");
        assert_eq!(tab.size.height, gpui::px(side), "{density:?}: tab row");
        assert_eq!(crate::theme::h_row_side(), gpui::px(side), "{density:?}");
        assert_eq!(
            view.update(cx, |v, _| v.row_height()),
            gpui::px(list),
            "{density:?}: list row"
        );
        tiles.push(view.update(cx, |v, _| v.tile().h));
    }
    // Icons: compact rows of tiles sit 4 px closer; the others keep the tile's height.
    assert_eq!(tiles[0], tiles[1] - gpui::px(4.));
    assert_eq!(tiles[1], tiles[2]);
}

/// #795: F2 on a favorite in the sidebar renames it, as its menu's Rename does; the keyboard goes
/// back to the row after.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f2_renames_a_favorite_in_the_sidebar(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let p = |s: &str| PathBuf::from(s);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.favorites = Some(vec![p(r"C:\music"), p(r"C:\work")]),
                cx,
            );
        });
    });
    refresh(cx);
    key(cx, "f6");
    key(cx, "home");
    let music = r"tile-C:\music";
    for _ in 0..40 {
        if cursor(&ws, cx).as_deref() == Some(music) {
            break;
        }
        key(cx, "down");
    }
    assert_eq!(cursor(&ws, cx).as_deref(), Some(music));
    key(cx, "f2");
    cx.simulate_input("Tunes");
    key(cx, "enter");
    assert_eq!(
        settings(cx).favorite_name(&p(r"C:\music")),
        Some("Tunes"),
        "renamed"
    );
    assert_eq!(stop(&ws, cx), "sidebar", "the keyboard is back on the row");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(music));
}
