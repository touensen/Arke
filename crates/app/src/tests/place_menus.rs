// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! One table over every place that opens the menu of a folder, a drive or a file: the file list
//! and its empty space, the sidebar's rows and tiles, and Home's cards and recent files. What
//! Settings › Context menu, Shift and the pins do is the same in all of them.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{Modifiers, MouseButton};

use super::*;
use crate::explorer::ContextMenuForTest;
use crate::home::RecentFile;
use crate::settings::SettingsStore;
use crate::shell::{Place, PlaceKind, ShellMenuEntry};

/// A command of another program in the Windows menu every [`FakeShell`] item has.
const ZIP: &str = "Compress with 7-Zip";
/// Windows Terminal's packaged command, which is Arke's own "Open in Terminal".
const TERMINAL: &str = "{9F156763-7844-4DC4-B2B1-901F640F5155}";

/// What is right-clicked.
#[derive(Clone, Copy)]
enum Spot {
    /// A row of the file list, or (`None`) its empty space.
    List(Option<usize>),
    /// What is drawn as this `debug_selector`.
    Drawn(&'static str),
}

/// The places whose items Windows has a menu for, with a folder shown.
const BESIDE: [(&str, Spot); 6] = [
    ("a folder in the list", Spot::List(Some(0))),
    ("a file in the list", Spot::List(Some(1))),
    ("the list's empty space", Spot::List(None)),
    (
        "a drive in the sidebar",
        Spot::Drawn("sidebar Local Disk (C:)"),
    ),
    ("a folder of the tree", Spot::Drawn("sidebar other")),
    ("a favorite", Spot::Drawn("tile-slot-0")),
];

/// The same on Home, which covers the list.
const ON_HOME: [(&str, Spot); 3] = [
    ("a drive on Home", Spot::Drawn("home-card Local Disk (C:)")),
    ("a favorite on Home", Spot::Drawn("home-favorite work")),
    ("a recent file", Spot::Drawn("home-recent a.txt")),
];

/// A place Arke has no Windows menu for.
const SHARE: (&str, Spot) = ("a network share", Spot::Drawn("sidebar docs (nas)"));

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut crate::settings::Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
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
    loop {
        refresh(cx);
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `C:\work` in the list (`docs` and `a.txt`), the drive open in the tree (`other`, `work` and
/// `papers`, which is the user's Documents), `C:\work` a favorite, the share `\\nas\docs` in the
/// sidebar and `a.txt` a recent file.
fn window(
    cx: &mut TestAppContext,
    shell: Arc<FakeShell>,
) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("other"), dir("papers"), dir("work")]);
    fs.insert_dir(r"C:\other", Vec::new());
    fs.insert_dir(r"C:\papers", Vec::new());
    fs.insert_dir(r"C:\work", vec![dir("docs"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\work\docs", Vec::new());
    fs.insert_dir(r"\\nas\docs", Vec::new());
    shell.extra_places.lock().extend([
        Place {
            label: "Local Disk (C:)".into(),
            path: PathBuf::from(r"C:\"),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        },
        Place {
            label: "Documents".into(),
            path: PathBuf::from(r"C:\papers"),
            kind: PlaceKind::Folder(crate::shell::KnownFolder::Documents),
        },
    ]);
    *shell.recent.lock() = vec![RecentFile {
        path: PathBuf::from(r"C:\work\a.txt"),
        used: SystemTime::now(),
    }];
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\work");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\work")(v) && v.places.len() > 2
    });
    change_shares(cx, |shares| *shares = vec![PathBuf::from(r"\\nas\docs")]);
    change(cx, |st| {
        st.favorites = Some(vec![PathBuf::from(r"C:\work")]);
        st.pin_hint_seen = true;
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    refresh(cx);
    click_drawn(cx, r"chev-0-C:\");
    settle(cx, "the drive lists its folders", |cx| {
        cx.debug_bounds("sidebar other").is_some()
    });
    (view, cx)
}

/// Opens the menu of `spot` with a right click, with Shift held or not.
fn open(view: &Entity<Explorer>, cx: &mut VisualTestContext, spot: Spot, shift: bool) {
    let held = if shift {
        Modifiers::shift()
    } else {
        Modifiers::none()
    };
    cx.simulate_modifiers_change(held);
    match spot {
        Spot::List(row) => right_click(view, cx, row),
        Spot::Drawn(selector) => {
            refresh(cx);
            let at = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} should be drawn"))
                .center();
            cx.simulate_mouse_down(at, MouseButton::Right, held);
            cx.simulate_mouse_up(at, MouseButton::Right, held);
        }
    }
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
}

fn labels(cx: &mut VisualTestContext, what: &str) -> Vec<String> {
    side_menus::labels(cx).unwrap_or_else(|| panic!("{what}: no menu opened"))
}

fn close(cx: &mut VisualTestContext, what: &str) {
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert_eq!(side_menus::labels(cx), None, "{what}: Esc closes its menu");
}

/// The rows of the open menu of `what` once the Windows menu's command [`ZIP`] is among them.
fn with_windows_command(cx: &mut VisualTestContext, what: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.executor().advance_clock(Duration::from_millis(500));
        refresh(cx);
        let rows = labels(cx, what);
        if rows.iter().any(|r| r == ZIP) {
            return rows;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: no Windows command on the menu's first level: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `check` for every place, with its menu open: `beside` first, then Home's.
fn everywhere(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    beside: &[(&str, Spot)],
    shift: bool,
    mut check: impl FnMut(&mut VisualTestContext, &str),
) {
    for &(what, spot) in beside {
        open(view, cx, spot, shift);
        check(cx, what);
        close(cx, what);
    }
    open_home(cx, false);
    settle(cx, "Home lists the recent file", |cx| {
        cx.debug_bounds("home-recent a.txt").is_some()
    });
    for (what, spot) in ON_HOME {
        open(view, cx, spot, shift);
        check(cx, what);
        close(cx, what);
    }
}

/// The keys of Settings › Context menu these tests turn off.
const OFF: [&str; 6] = [
    "new_tab",
    "new_window",
    "pin",
    "terminal",
    "copy_path",
    "properties",
];

/// Their rows, as one menu or another words them. Not "Remove from favorites", which a favorite
/// keeps (#2785).
fn turned_off() -> [String; 7] {
    [
        "sidebar.open_in_new_tab",
        "menu.open_in_new_tab",
        "menu.open_new_window",
        "sidebar.add_favorite",
        "menu.open_terminal",
        "menu.copy_path",
        "menu.properties",
    ]
    .map(|key| t!(key).into_owned())
}

/// A row turned off in Settings › Context menu is off in every menu that has it, not only in the
/// file list's.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn rows_turned_off_stay_off_everywhere(cx: &mut TestAppContext) {
    let (view, cx) = window(cx, Arc::new(FakeShell::default()));
    change(cx, |st| st.menu_hidden = Vec::from(OFF.map(str::to_owned)));
    let off = turned_off();
    let mut beside = BESIDE.to_vec();
    beside.push(SHARE);
    everywhere(&view, cx, &beside, false, |cx, what| {
        let rows = labels(cx, what);
        let shown: Vec<&String> = rows.iter().filter(|r| off.contains(r)).collect();
        assert!(shown.is_empty(), "{what} still has {shown:?}");
    });
}

/// The menu of `spot` as it is drawn, lines too, with `layout` stored.
fn drawn_with(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    (what, spot): (&str, Spot),
    layout: Vec<String>,
) -> Vec<String> {
    change(cx, move |st| st.menu_layout = layout);
    open(view, cx, spot, false);
    let drawn = side_menus::drawn(cx).unwrap_or_else(|| panic!("{what}: no menu opened"));
    close(cx, what);
    drawn
}

/// The layout a first change to a kind of menu starts from draws the menus of that kind just as
/// they are built, whichever of its rows they have: no line more and none less (#1431). A recent
/// file's menu is of no kind Settings shows.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_layout_of_a_menu_as_built_changes_nothing(cx: &mut TestAppContext) {
    use crate::explorer::{MenuKind, menu_built_layout};
    let (view, cx) = window(cx, Arc::new(FakeShell::default()));
    let same = |cx: &mut VisualTestContext, kind: MenuKind, place: (&str, Spot)| {
        let built = drawn_with(&view, cx, place, Vec::new());
        let layout = menu_built_layout(kind, &[], &[]);
        let layout = layout.iter().map(crate::menu_layout::Token::text).collect();
        assert_eq!(drawn_with(&view, cx, place, layout), built, "{}", place.0);
    };
    for place in BESIDE {
        let kind = match place.1 {
            Spot::List(Some(0)) => MenuKind::Folder,
            Spot::List(Some(_)) => MenuKind::File,
            Spot::List(None) => MenuKind::Background,
            Spot::Drawn(_) => MenuKind::Side,
        };
        same(cx, kind, place);
    }
    same(cx, MenuKind::Side, SHARE);
    open_home(cx, false);
    settle(cx, "Home is drawn", |cx| {
        cx.debug_bounds("home-favorite work").is_some()
    });
    for place in &ON_HOME[..2] {
        same(cx, MenuKind::Side, *place);
    }
}

/// A row has the same icon in every menu that has it, the list's too, and every row has one but
/// "More options" and the list's own "View". The key on its right is the same outside the list,
/// where the list's keys (Enter, Alt+Enter) are for what is selected there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_row_looks_the_same_everywhere(cx: &mut TestAppContext) {
    let (view, cx) = window(cx, Arc::new(FakeShell::default()));
    let mut beside = BESIDE.to_vec();
    beside.push(SHARE);
    let bare = [t!("menu.more_options"), t!("menu.view")].map(std::borrow::Cow::into_owned);
    let mut icons = HashMap::new();
    let mut keys = HashMap::new();
    everywhere(&view, cx, &beside, false, |cx, what| {
        let in_list = what.contains("list");
        let rows = view.update(cx, |v, _| {
            v.context_menu.open.as_ref().map(ContextMenuForTest::looks)
        });
        for (label, icon, key) in rows.unwrap_or_else(|| panic!("{what}: no menu")) {
            assert!(
                icon.is_some() || bare.contains(&label),
                "{what}: {label:?} has no icon"
            );
            let first = *icons.entry(label.clone()).or_insert(icon);
            assert_eq!(icon, first, "{what}: the icon of {label:?}");
            if !in_list {
                let first = *keys.entry(label.clone()).or_insert(key);
                assert_eq!(key, first, "{what}: the key of {label:?}");
            }
        }
    });
}

/// Shift+right click shows the whole menu everywhere: the rows turned off, and Windows' items,
/// asked for with their Shift-only commands.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_shows_the_whole_menu_everywhere(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = window(cx, Arc::clone(&shell));
    change(cx, |st| {
        st.menu_hidden = Vec::from(OFF.map(str::to_owned));
        st.menu_hidden.push("more_options".into());
    });
    let more = t!("menu.more_options").into_owned();
    let path = t!("menu.copy_path").into_owned();
    everywhere(&view, cx, &BESIDE, true, |cx, what| {
        let rows = with_windows_command(cx, what);
        assert!(rows.contains(&path), "{what}: {rows:?}");
        assert!(!rows.contains(&more), "{what}: {rows:?}");
        assert_eq!(shell.menu_extended.lock().last(), Some(&true), "{what}");
    });
}

/// "Show More options in the menu itself" does so in every menu, and what Arke's menu has is
/// there once: not again as Windows' row, nor as a packaged app's command read on its own.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn windows_items_join_every_menu_once(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.packaged_types.lock() = vec![(
        TERMINAL.into(),
        vec![".txt".into(), r"Directory\Background".into()],
    )];
    let windows_row = |id, key: &str, verb: &str| ShellMenuEntry::Item {
        access: None,
        id,
        verb: Some(verb.into()),
        label: t!(key).into_owned(),
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    };
    shell.extensions.lock().push((
        crate::shell::MenuHandler::command(TERMINAL),
        vec![windows_row(1, "menu.open_terminal", TERMINAL)],
    ));
    shell.extra_menu.lock().extend([
        windows_row(20, "menu.copy_path", "copyaspath"),
        windows_row(21, "menu.properties", "properties"),
        windows_row(22, "menu.delete", "delete"),
        windows_row(23, "menu.rename", "rename"),
    ]);
    let (view, cx) = window(cx, Arc::clone(&shell));
    change(cx, |st| st.expand_more_options = true);
    let more = t!("menu.more_options").into_owned();
    everywhere(&view, cx, &BESIDE, false, |cx, what| {
        with_windows_command(cx, what);
        wait_until(cx, &view, "the packaged command read", |v| {
            v.context_menu
                .open
                .as_ref()
                .is_some_and(|m| m.parts_read() == 1)
        });
        refresh(cx);
        let rows = labels(cx, what);
        assert!(!rows.contains(&more), "{what}: {rows:?}");
        for (ix, row) in rows.iter().enumerate() {
            let again = rows[..ix].contains(row);
            assert!(!again, "{what} has {row:?} twice: {rows:?}");
        }
    });
}

/// Picks the row or button worded `key` in the menu of `spot`.
fn pick(view: &Entity<Explorer>, cx: &mut VisualTestContext, spot: Spot, key: &str) {
    open(view, cx, spot, false);
    let rows = labels(cx, "the menu");
    let label = t!(key).into_owned();
    assert!(rows.contains(&label), "no {label:?} in {rows:?}");
    side_menus::pick(cx, &label);
    refresh(cx);
}

/// A folder of the sidebar's tree.
const OTHER: Spot = Spot::Drawn("sidebar other");

/// Paste is in the menu of every place of the sidebar and Home that files can go into, a folder or
/// not: drives, the user's own folders, favorites, shares and saved servers' folders. It isn't in
/// that of a server, which only lists its shares, a disc, a phone's top, which holds only its
/// storages, a file, or a folder of the path bar. With nothing to paste no menu has it, as in the list.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn paste_is_offered_wherever_files_can_go(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().extend([
        Place {
            label: "DVD Drive (E:)".into(),
            path: PathBuf::from(r"E:\"),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        },
        Place {
            label: "Pixel".into(),
            path: PathBuf::from("mtp://pixel-1"),
            kind: PlaceKind::Phone,
        },
    ]);
    shell.blank_discs.lock().push(PathBuf::from(r"E:\"));
    let (view, cx) = window(cx, Arc::clone(&shell));
    change_shares(cx, |shares| shares.push(r"\\box".into()));
    change(cx, |st| {
        st.remote_places.push(crate::settings::RemotePlace {
            url: "sftp://me@files/srv".into(),
            key_file: None,
            other: serde_json::Map::new(),
        });
        st.pin_file(Path::new(r"C:\work\a.txt"));
    });
    // Room for every row, so none is scrolled out from under the pointer.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1400.)));
    refresh(cx);
    let paste = t!("menu.paste").into_owned();
    let beside = [
        ("a folder of the tree", OTHER, true),
        (
            "a drive in the sidebar",
            Spot::Drawn("sidebar Local Disk (C:)"),
            true,
        ),
        ("the user's Documents", Spot::Drawn("sidebar papers"), true),
        ("a favorite", Spot::Drawn("tile-slot-0"), true),
        (SHARE.0, SHARE.1, true),
        (
            "a saved server's folder",
            Spot::Drawn("sidebar srv (files)"),
            true,
        ),
        ("a server", Spot::Drawn(r"sidebar \\box"), false),
        ("a disc", Spot::Drawn("sidebar DVD Drive (E:)"), false),
        ("a phone", Spot::Drawn("sidebar Pixel"), false),
        ("a favorite file", Spot::Drawn("pin-row-0"), false),
        ("a folder of the path bar", Spot::Drawn("crumb-1"), false),
    ];
    let on_home = [
        (ON_HOME[0].0, ON_HOME[0].1, true),
        (ON_HOME[1].0, ON_HOME[1].1, true),
        (ON_HOME[2].0, ON_HOME[2].1, false),
    ];

    for (what, spot, _) in beside {
        open(&view, cx, spot, false);
        let rows = labels(cx, what);
        assert!(!rows.contains(&paste), "{what}, nothing to paste: {rows:?}");
        close(cx, what);
    }
    right_click(&view, cx, Some(1));
    run_command(&view, cx, MenuCommand::Copy);
    wait_shell_in(cx, "a file on the clipboard", || {
        shell.clipboard().is_some()
    });
    let check = |cx: &mut VisualTestContext, what: &str, spot: Spot, offered: bool| {
        open(&view, cx, spot, false);
        let rows = labels(cx, what);
        assert_eq!(rows.contains(&paste), offered, "{what}: {rows:?}");
        close(cx, what);
    };
    for (what, spot, offered) in beside {
        check(cx, what, spot, offered);
    }
    open_home(cx, false);
    settle(cx, "Home lists the recent file", |cx| {
        cx.debug_bounds("home-recent a.txt").is_some()
    });
    for (what, spot, offered) in on_home {
        check(cx, what, spot, offered);
    }
}

/// Paste in a favorite's menu copies into the folder the favorite points at, by the list's own
/// paste, and the favorites stay as they are.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_paste_on_a_favorite_goes_into_its_folder(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = window(cx, Arc::clone(&shell));
    pick(&view, cx, OTHER, "menu.copy");
    wait_shell_in(cx, "the folder on the clipboard", || {
        shell.clipboard().is_some()
    });
    let before = settings(cx);
    pick(&view, cx, Spot::Drawn("tile-slot-0"), "menu.paste");
    wait_shell_in(cx, "the folder copied", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\other")],
            dest: PathBuf::from(r"C:\work"),
        }]
    );
    let after = settings(cx);
    assert_eq!(after.favorites, before.favorites);
    assert_eq!(after.pinned, before.pinned);
}

/// Cut, Rename and Delete are in the menu of a folder of the tree, and of nothing else outside
/// the file list: not of a drive, a share, one of the user's own folders (Documents), a favorite,
/// which is only a link to its folder, or a folder of the path bar. Windows' own rows for them
/// aren't there either, nor its Paste, with the whole menu shown.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn only_a_folder_of_the_tree_is_cut_renamed_and_deleted(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let windows_row = |id, key: &str, verb: &str| ShellMenuEntry::Item {
        access: None,
        id,
        verb: Some(verb.into()),
        label: format!("Windows' {}", t!(key)),
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    };
    shell.extra_menu.lock().extend([
        windows_row(20, "menu.cut", "cut"),
        windows_row(21, "menu.paste", "paste"),
        windows_row(22, "menu.rename", "rename"),
        windows_row(23, "menu.delete", "delete"),
    ]);
    let (view, cx) = window(cx, Arc::clone(&shell));
    // Something to paste.
    right_click(&view, cx, Some(1));
    run_command(&view, cx, MenuCommand::Copy);
    wait_shell_in(cx, "a file on the clipboard", || {
        shell.clipboard().is_some()
    });
    let words =
        |keys: &[&str]| -> Vec<String> { keys.iter().map(|key| t!(*key).into_owned()).collect() };
    let all = words(&["menu.cut", "menu.paste", "menu.rename", "menu.delete"]);
    // A favorite and a network place have a "Rename" of their own, for the name Arke shows.
    let rest = words(&["menu.cut", "menu.delete"]);
    let windows_own = |rows: &[String]| rows.iter().any(|r| r.starts_with("Windows' "));

    open(&view, cx, OTHER, true);
    let rows = with_windows_command(cx, "a folder of the tree");
    for row in &all {
        assert!(rows.contains(row), "no {row:?} in {rows:?}");
    }
    assert!(!windows_own(&rows), "{rows:?}");
    close(cx, "a folder of the tree");

    let beside = [
        (
            "a drive in the sidebar",
            Spot::Drawn("sidebar Local Disk (C:)"),
        ),
        ("the user's Documents", Spot::Drawn("sidebar papers")),
        ("a favorite", Spot::Drawn("tile-slot-0")),
        ("the drive in the path bar", Spot::Drawn("crumb-0")),
        ("a folder of the path bar", Spot::Drawn("crumb-1")),
    ];
    let on_home = &ON_HOME[..2];
    for (home, spots) in [(false, &beside[..]), (true, on_home)] {
        if home {
            open_home(cx, false);
            refresh(cx);
        }
        for &(what, spot) in spots {
            open(&view, cx, spot, true);
            let rows = with_windows_command(cx, what);
            for row in &rest {
                assert!(!rows.contains(row), "{what} has {row:?}: {rows:?}");
            }
            assert!(!windows_own(&rows), "{what}: {rows:?}");
            close(cx, what);
        }
    }
    let (what, spot) = SHARE;
    open(&view, cx, spot, true);
    let rows = labels(cx, what);
    for row in &rest {
        assert!(!rows.contains(row), "{what} has {row:?}: {rows:?}");
    }
}

/// Cut and Paste in the tree's menus are the file list's: the folder goes on the clipboard as cut,
/// and is moved into the folder it is pasted into, not the one shown.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_of_the_tree_is_cut_and_pasted(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = window(cx, Arc::clone(&shell));
    pick(&view, cx, Spot::Drawn("sidebar work"), "menu.cut");
    let cut = PathBuf::from(r"C:\work");
    wait_shell_in(cx, "the folder cut", || {
        shell
            .clipboard()
            .is_some_and(|c| c.cut && c.paths == std::slice::from_ref(&cut))
    });
    pick(&view, cx, OTHER, "menu.paste");
    wait_shell_in(cx, "the folder moved", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![cut],
            dest: PathBuf::from(r"C:\other"),
        }]
    );
}

/// Rename in the tree's menu puts the folder's row in a box, and what is typed there renames the
/// folder itself, as in the list; a name that can't be one leaves the box open.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_of_the_tree_is_renamed_in_its_row(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = window(cx, Arc::clone(&shell));
    pick(&view, cx, OTHER, "menu.rename");
    cx.simulate_input("new:er");
    cx.simulate_keystrokes("enter");
    refresh(cx);
    assert!(shell.ops().is_empty(), "no such name: {:?}", shell.ops());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("newer");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "the folder renamed", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\other"),
            new_name: "newer".into(),
        }]
    );
    // No pane shows the drive, whose watcher would tell the tree.
    settle(cx, "the row has the new name", |cx| {
        cx.debug_bounds("sidebar newer").is_some() && cx.debug_bounds("sidebar other").is_none()
    });
    let given = settings(cx);
    assert!(
        given.place_names.is_empty(),
        "no name of Arke's own for it: {:?}",
        given.place_names
    );
}

/// Delete in the tree's menu recycles the folder as the list's Delete does: with the same question
/// first when that is set, which Esc answers no, and to be undone the same way.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_of_the_tree_is_deleted_as_in_the_list(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = window(cx, Arc::clone(&shell));
    change(cx, |st| st.confirm_recycle = true);
    let question = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.confirm_title());
    let asks = Some(t!("confirm.recycle_title").into_owned());

    pick(&view, cx, OTHER, "menu.delete");
    assert_eq!(question(cx), asks);
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert_eq!(question(cx), None);
    assert!(shell.ops().is_empty(), "Esc keeps it: {:?}", shell.ops());

    pick(&view, cx, OTHER, "menu.delete");
    assert_eq!(question(cx), asks);
    press_as(cx, "Button", &t!("confirm.recycle_ok"));
    wait_until(cx, &view, "the folder recycled", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\other")],
            recycle: true,
        }]
    );
    let undo = cx.update(|_, cx| crate::explorer::UndoHistory::last(cx).map(|e| e.verb));
    assert!(undo.is_some(), "it can be undone");
    settle(cx, "the folder leaves the tree", |cx| {
        cx.debug_bounds("sidebar other").is_none()
    });
    // No pane shows the drive, whose watcher would tell the tree.
    cx.dispatch_action(crate::explorer::UndoFileOp);
    settle(cx, "and comes back with Undo", |cx| {
        cx.debug_bounds("sidebar other").is_some()
    });
}

/// On Home the question about a delete shows too, over the page, which has the keyboard again once
/// it is answered.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_delete_asked_about_on_home_is_asked_there(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = window(cx, Arc::clone(&shell));
    change(cx, |st| st.confirm_recycle = true);
    open_home(cx, false);
    refresh(cx);
    let home = Some(t!("home.title").into_owned());
    assert_eq!(shown_page(cx), home);
    pick(&view, cx, OTHER, "menu.delete");
    press_as(cx, "Button", &t!("confirm.recycle_ok"));
    wait_shell_in(cx, "the folder recycled", || !shell.ops().is_empty());
    refresh(cx);
    assert_eq!(shown_page(cx), home, "Home is still there");
    let on_page = screen::Screen::read(cx)
        .focus_holder()
        .is_some_and(|n| n.made_as("home-scroll"));
    assert!(on_page, "the keyboard is back on Home");
}

/// A recent file's menu on Home has Copy and "Add to favorites", as the same file's in the list:
/// the file itself goes on the clipboard, and into the favorites as a file. Once it is there, the
/// row takes it out again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_recent_file_is_copied_and_made_a_favorite_from_its_menu(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = window(cx, Arc::clone(&shell));
    open_home(cx, false);
    settle(cx, "Home lists the recent file", |cx| {
        cx.debug_bounds("home-recent a.txt").is_some()
    });
    let file = PathBuf::from(r"C:\work\a.txt");
    let recent = Spot::Drawn("home-recent a.txt");

    pick(&view, cx, recent, "menu.copy");
    wait_shell_in(cx, "the file on the clipboard", || {
        shell
            .clipboard()
            .is_some_and(|c| !c.cut && c.paths == std::slice::from_ref(&file))
    });

    pick(&view, cx, recent, "sidebar.add_favorite");
    assert!(settings(cx).is_favorite_file(&file));
    pick(&view, cx, recent, "sidebar.remove_favorite");
    assert!(!settings(cx).is_favorite_file(&file));
}

/// #1535: a Windows command pinned from "More options" is on the first level of every menu, as in
/// the file list's (#1290), with "More options" still there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_command_is_on_the_first_level_everywhere(cx: &mut TestAppContext) {
    let (view, cx) = window(cx, Arc::new(FakeShell::default()));
    change(cx, |st| st.menu_pinned = vec![ZIP.into()]);
    let more = t!("menu.more_options").into_owned();
    everywhere(&view, cx, &BESIDE, false, |cx, what| {
        let rows = with_windows_command(cx, what);
        assert!(rows.contains(&more), "{what}: {rows:?}");
    });
}

/// #1535: the pin beside a command in the "More options" of a folder in the sidebar puts it on the
/// first level of the menu that is open, and takes it away again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_pin_in_the_sidebars_more_options_works_at_once(cx: &mut TestAppContext) {
    let (view, cx) = window(cx, Arc::new(FakeShell::default()));
    open(&view, cx, Spot::Drawn("sidebar other"), false);
    side_menus::pick(cx, &t!("menu.more_options"));
    wait_until(cx, &view, "the Windows menu is in", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().1.is_some())
    });
    let on_first = |cx: &mut VisualTestContext| {
        let rows = menu_labels(&view, cx).unwrap_or_default();
        rows.iter().any(|r| r == ZIP)
    };
    assert!(!on_first(cx), "not pinned yet");
    view.update(cx, |v, cx| v.toggle_shell_pin(ZIP, cx));
    assert!(on_first(cx), "pinned");
    view.update(cx, |v, cx| v.toggle_shell_pin(ZIP, cx));
    assert!(!on_first(cx), "and unpinned");
}
