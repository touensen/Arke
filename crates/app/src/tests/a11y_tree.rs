// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a screen reader is given (#322): the window's accessibility tree, as AccessKit builds it
//! once a screen reader connects (`simulate_a11y_activation`, from Arke's patch of gpui-pre's test
//! platform, see third_party/README.md).

use std::sync::Arc;

use serde_json::Value;

use super::*;

/// Roles a screen reader user moves to and acts on: each needs a name.
const CONTROLS: &[&str] = &[
    "Button",
    "CheckBox",
    "ColumnHeader",
    "ComboBox",
    "Link",
    "ListBox",
    "ListBoxOption",
    "Menu",
    "MenuItem",
    "MenuItemCheckBox",
    "MenuItemRadio",
    "RadioButton",
    "Slider",
    "Switch",
    "Tab",
    "TabList",
    "TextInput",
    "Toolbar",
    "Tree",
    "TreeItem",
];

/// The window's accessibility tree, as the debug JSON GPUI keeps of the last frame.
fn tree(cx: &mut VisualTestContext) -> Value {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let json = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("the tree is built once a screen reader is connected");
    serde_json::from_str(&json).unwrap()
}

fn nodes(tree: &Value) -> impl Iterator<Item = &Value> {
    tree["nodes"].as_object().unwrap().values()
}

fn role(node: &Value) -> &str {
    node["aria"]["role"].as_str().unwrap_or_default()
}

fn label(node: &Value) -> &str {
    node["aria"]["label"].as_str().unwrap_or_default()
}

fn actions(node: &Value) -> Vec<&str> {
    node["aria"]["on_action"]
        .as_array()
        .map_or_default(|a| a.iter().filter_map(Value::as_str).collect())
}

/// Controls with no name: what a screen reader would read as just "button" or nothing. Each
/// with its role and where it was made.
fn unnamed(tree: &Value) -> Vec<String> {
    nodes(tree)
        .filter(|n| {
            let acts = actions(n);
            let control = CONTROLS.contains(&role(n))
                || acts
                    .iter()
                    .any(|a| matches!(*a, "Click" | "Expand" | "Focus"));
            control && label(n).trim().is_empty()
        })
        .map(|n| {
            format!(
                "{} at {}",
                role(n),
                n["source_location"].as_str().unwrap_or("?")
            )
        })
        .collect()
}

/// The node of the control named `name` (the first, in tree order).
fn node_id(tree: &Value, name: &str) -> accesskit::NodeId {
    let node = nodes(tree)
        .find(|n| label(n) == name)
        .unwrap_or_else(|| panic!("no control named {name:?}"));
    accesskit::NodeId(node["accesskit_id"].as_str().unwrap().parse().unwrap())
}

fn named<'a>(tree: &'a Value, name: &str) -> &'a Value {
    nodes(tree)
        .find(|n| label(n) == name)
        .unwrap_or_else(|| panic!("no control named {name:?}"))
}

/// The node a screen reader reads as focused: the active item of a list or tree, else the
/// focused element.
fn focused(tree: &Value) -> (String, String) {
    let key = tree["active_descendant_focus"]
        .as_str()
        .or_else(|| tree["gpui_focus"].as_str())
        .expect("something has the focus");
    let node = &tree["nodes"][key];
    (role(node).to_owned(), label(node).to_owned())
}

/// A window on `C:\w` with three files, drive `C:` in the sidebar, the tree open to the folder
/// (off by default since #416, these tests are about it), and a screen reader connected.
fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    window_following(cx, true)
}

/// The same window with the tree following the current folder or not from the first frame.
fn window_following(
    cx: &mut TestAppContext,
    follow: bool,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    cx.update(|cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.sidebar_follow = follow, cx));
    });
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("w")]);
    fs.insert_many(r"C:\w", 3);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(crate::shell::Place {
        label: "Local Disk (C:)".to_owned(),
        path: PathBuf::from(r"C:\"),
        kind: crate::shell::PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\w");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", |v| {
        loaded(r"C:\w")(v) && v.places.len() > 1
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    cx.simulate_a11y_activation();
    (ws, cx)
}

/// Every control of the main window, Settings (with every section opened the way a screen reader
/// does, through Expand), the command palette and Quick look has a name.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_control_is_named(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let main = tree(cx);
    assert!(nodes(&main).count() > 30, "the window is in the tree");
    assert_eq!(unnamed(&main), Vec::<String>::new(), "main window");

    // Quick look over the first file.
    cx.simulate_keystrokes("down space");
    let look = tree(cx);
    assert_eq!(unnamed(&look), Vec::<String>::new(), "quick look");
    cx.simulate_keystrokes("escape");

    cx.simulate_keystrokes("ctrl-shift-p");
    let palette = tree(cx);
    assert!(nodes(&palette).any(|n| role(n) == "ListBox" && label(n) == "Results"));
    assert_eq!(unnamed(&palette), Vec::<String>::new(), "command palette");
    cx.simulate_keystrokes("escape");

    cx.dispatch_action(crate::workspace::OpenSettings);
    let first = tree(cx);
    let pages: Vec<String> = nodes(&first)
        .filter(|n| role(n) == "Tab" && n["aria"]["selected"].is_boolean())
        .map(|n| label(n).to_owned())
        .filter(|l| l != "w" && l != "Settings")
        .collect();
    assert!(pages.len() > 5, "settings pages {pages:?}");
    let mut opened = Vec::new();
    for page in &pages {
        let t = tree(cx);
        cx.simulate_a11y_action(node_id(&t, page), gpui::AccessibleAction::Click);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..30 {
            let settings = tree(cx);
            assert_eq!(
                unnamed(&settings),
                Vec::<String>::new(),
                "settings › {page}"
            );
            // Open the next closed section (not dropdowns: one would close the other).
            let next = nodes(&settings).find(|n| {
                role(n) == "Button"
                    && n["aria"]["expanded"] == Value::Bool(false)
                    && !seen.contains(label(n))
            });
            let Some(next) = next else { break };
            let name = label(next).to_owned();
            let id = accesskit::NodeId(next["accesskit_id"].as_str().unwrap().parse().unwrap());
            seen.insert(name.clone());
            cx.simulate_a11y_action(id, gpui::AccessibleAction::Expand);
            let after = tree(cx);
            // What it opened may have its name (the Shelf's card).
            let button = nodes(&after).find(|n| role(n) == "Button" && label(n) == name);
            assert_eq!(
                button.expect("the button stays")["aria"]["expanded"],
                Value::Bool(true),
                "{page} › {name} opens with Expand"
            );
            opened.push(format!("{page} › {name}"));
        }
    }
    assert!(opened.len() > 5, "opened {opened:?}");
}

/// F6 takes the focus round the areas, and a screen reader is told where it is each time.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f6_names_each_area(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    // The tree shows "w" once its parents are read on a background thread; F6 before that has
    // only the drive to start on.
    tree_with_here(cx);
    let mut stops = Vec::new();
    for _ in 0..6 {
        stops.push(focused(&tree(cx)));
        cx.simulate_keystrokes("f6");
    }
    stops.push(focused(&tree(cx)));
    let roles: Vec<&str> = stops.iter().map(|(r, _)| r.as_str()).collect();
    assert_eq!(
        roles,
        [
            "ListBox",
            "TreeItem",
            "TextInput",
            "Button",
            "TextInput",
            "TextInput",
            "ListBox"
        ],
        "{stops:?}"
    );
    assert!(stops.iter().all(|(_, l)| !l.is_empty()), "{stops:?}");
    assert_eq!(stops[1].1, "w", "the sidebar starts on the folder shown");
    assert!(
        stops[3].1.starts_with("Up"),
        "the pane row starts on its first button: {stops:?}"
    );
    assert_ne!(
        stops[2].1, stops[4].1,
        "path bar and search box are told apart"
    );
}

/// #416: the tree doesn't follow the folder by default, so it may not show the current one: F6
/// still reaches the sidebar, on the nearest row above the folder (File Explorer lands on its own
/// row), and the arrows move on to rows a screen reader can name.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_sidebar_is_usable_from_the_keyboard_when_the_tree_does_not_follow(cx: &mut TestAppContext) {
    let (_ws, cx) = window_following(cx, false);
    cx.simulate_keystrokes("f6");
    let start = focused(&tree(cx));
    assert_eq!(start.0, "TreeItem", "starts on a row: {start:?}");
    assert!(
        start.1.contains("C:"),
        "the drive above the folder: {start:?}"
    );
    cx.simulate_keystrokes("home");
    let first = focused(&tree(cx));
    assert!(!first.1.is_empty(), "the row is named: {first:?}");
    cx.simulate_keystrokes("end");
    let last = focused(&tree(cx));
    assert!(!last.1.is_empty(), "the row is named: {last:?}");
    cx.simulate_keystrokes("home");
    assert_eq!(focused(&tree(cx)), first, "Home goes back to the first row");
}

/// The pane row's buttons from the keyboard: F6 makes the row one stop, the arrows, Home and End
/// move between its buttons (each read as focused), Space and Enter press the one it is on, and
/// Escape goes back to the list (#322).
#[gpui::test]
fn the_pane_row_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    // The list, the sidebar, the path bar, then the row.
    for _ in 0..3 {
        cx.simulate_keystrokes("f6");
        tree(cx);
    }
    let t = tree(cx);
    assert!(
        t["gpui_focus"]
            .as_str()
            .is_some_and(|key| role(&t["nodes"][key]) == "Toolbar"),
        "the row has the focus: {:?}",
        t["gpui_focus"]
    );
    let first = focused(&t);
    assert_eq!(first.0, "Button", "{first:?}");
    assert!(first.1.starts_with("Up"), "{first:?}");

    cx.simulate_keystrokes("right");
    let next = focused(&tree(cx));
    assert_ne!(next, first, "Right moves to the next button");
    cx.simulate_keystrokes("left left");
    assert_eq!(
        focused(&tree(cx)),
        first,
        "Left moves back and stops at the first"
    );

    let mut path = Vec::new();
    while !focused(&tree(cx)).1.starts_with("Preview pane") {
        assert!(path.len() < 30, "no preview pane button: {path:?}");
        cx.simulate_keystrokes("right");
        path.push(focused(&tree(cx)));
    }
    let before = settings_now(cx).preview_pane;
    press(cx, "space");
    assert_eq!(settings_now(cx).preview_pane, !before, "Space presses it");
    let after = focused(&tree(cx));
    assert!(
        after.1.starts_with("Preview pane"),
        "the focus stays: {after:?}"
    );
    press(cx, "enter");
    assert_eq!(settings_now(cx).preview_pane, before, "and so does Enter");

    cx.simulate_keystrokes("end");
    let last = focused(&tree(cx));
    assert_ne!(last, first, "{last:?}");
    cx.simulate_keystrokes("right");
    assert_eq!(
        focused(&tree(cx)),
        last,
        "End goes to the last, Right stops there"
    );
    cx.simulate_keystrokes("home");
    assert_eq!(focused(&tree(cx)), first, "Home goes to the first");

    cx.simulate_keystrokes("escape");
    let region = super::sidebar_keys::keyboard_region(cx);
    assert_eq!(region, "list", "Escape goes back to the list");
}

/// The search panel (scope, filters, contents) is no Tab stop: Tab goes from the search box to
/// the list, as in File Explorer (#795), Alt+Down enters the panel, the arrows reach every
/// control inside and Tab leaves it. The pane row (sort, view, preview, split...) is one Tab stop:
/// Tab goes over its buttons in one step (#322).
/// With subfolders as the default scope, the box still shows the folder until something is typed,
/// as File Explorer's does: Tab goes on from the empty box to the folder's own files, not to an
/// empty list of results, and the first character starts the subfolder search (#795).
#[gpui::test]
fn an_empty_search_box_leaves_the_folder_in_the_list(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    let (_ws, cx) = window(cx);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.search_default = Scope::Subfolders, cx);
        });
    });
    let stop = |cx: &mut VisualTestContext| {
        tree(cx);
        super::sidebar_keys::keyboard_stop(cx)
    };
    // The list's name and how many rows it has.
    let list = |cx: &mut VisualTestContext| {
        super::screen::connect(cx);
        let screen = super::screen::Screen::read(cx);
        let node = screen
            .nodes()
            .find(|n| n.made_as("file-list"))
            .expect("a file list");
        let rows = node
            .descendants()
            .iter()
            .filter(|n| n.role() == "ListBoxOption")
            .count();
        (node.label().to_owned(), rows)
    };
    let folder = list(cx);
    assert!(folder.1 > 0, "{folder:?}");

    let mut tabs = 0;
    while stop(cx) != "search" {
        cx.simulate_keystrokes("tab");
        tabs += 1;
        assert!(tabs < 10, "Tab never reaches the search box");
    }
    let focused = super::screen::Screen::read(cx)
        .focused()
        .map_or_else(String::new, |n| n.label().to_owned());
    assert!(
        focused.contains("subfolders"),
        "the box says where it will search: {focused}"
    );
    assert_eq!(
        list(cx),
        folder,
        "the list stays the folder's while the box is empty"
    );

    cx.simulate_keystrokes("tab");
    assert_eq!(stop(cx), "list0");
    assert_eq!(list(cx), folder, "Tab reaches the folder's files");

    cx.simulate_keystrokes("shift-tab");
    assert_eq!(stop(cx), "search");
    cx.simulate_input("a");
    let searching = list(cx).0;
    assert!(
        searching.contains("subfolders"),
        "the first character searches the subfolders: {searching}"
    );
}

#[gpui::test]
fn tab_passes_the_search_panel_and_crosses_the_pane_row(cx: &mut TestAppContext) {
    use crate::explorer::scope::{PanelItem, Scope};
    use arke_core::index_query::Facet;
    let (_ws, cx) = window(cx);
    let stop = |cx: &mut VisualTestContext| {
        tree(cx);
        super::sidebar_keys::keyboard_stop(cx)
    };
    let panel = super::search::panel_read;
    let on = super::search::panel_name;

    cx.simulate_keystrokes("ctrl-f");
    assert_eq!(stop(cx), "search");
    assert!(!panel(cx).0, "the box has the keyboard");
    cx.simulate_keystrokes("tab");
    assert_eq!(stop(cx), "list0", "Tab passes the panel by");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(stop(cx), "search");
    cx.simulate_keystrokes("alt-down");
    assert_eq!(stop(cx), "search");
    assert_eq!(
        panel(cx),
        (true, Some(on(PanelItem::Scope(Scope::Here))), None)
    );
    // Every control of the panel is reached with the arrows, not with more Tabs.
    cx.simulate_keystrokes("down");
    assert_eq!(panel(cx).1, Some(on(PanelItem::Filter(Facet::Type))));
    cx.simulate_keystrokes("down");
    assert_eq!(panel(cx).1, Some(on(PanelItem::Contents)));
    cx.simulate_keystrokes("tab");
    assert_eq!(stop(cx), "list0", "Tab leaves the panel");

    // Backwards: the box, then the row.
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(stop(cx), "search");
    cx.simulate_keystrokes("shift-tab");
    let row = stop(cx);
    assert!(row.starts_with("toolbar:"), "{row}");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(stop(cx), "path", "one Shift+Tab crosses the whole row");
    cx.simulate_keystrokes("tab");
    assert!(stop(cx).starts_with("toolbar:"));
    // The arrows move inside the row, and Tab leaves it from any button.
    cx.simulate_keystrokes("right right");
    let inside = stop(cx);
    assert!(inside.starts_with("toolbar:") && inside != row, "{inside}");
    cx.simulate_keystrokes("tab");
    assert_eq!(
        stop(cx),
        "search",
        "Tab from the middle of the row leaves it"
    );
}

/// What a screen reader presses works: a toggle button by Click, a menu button by Expand (it
/// reports itself open), and the context menu it opens is named.
#[gpui::test]
fn a_screen_reader_can_press_and_open(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let t = tree(cx);
    cx.simulate_a11y_action(
        node_id(&t, "Split into two panes"),
        gpui::AccessibleAction::Click,
    );
    assert_eq!(
        ws.update(cx, |ws, cx| all_pane_paths(ws, cx))[0].len(),
        2,
        "split by Click"
    );

    let t = tree(cx);
    cx.simulate_a11y_action(node_id(&t, "View options"), gpui::AccessibleAction::Expand);
    let t = tree(cx);
    assert_eq!(
        named(&t, "View options")["aria"]["expanded"],
        Value::Bool(true)
    );
    assert_eq!(unnamed(&t), Vec::<String>::new(), "view options open");
}

/// The operation center's list keeps its names and roles (#403): the list, the queue's two
/// header buttons (there even while nothing has finished) and a running job's Cancel.
#[gpui::test]
fn the_ops_list_is_named(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let _running = cx.update(|_, cx| {
        crate::op_center::OpCenter::begin(cx, "op.copy", Some(("a.txt".to_owned(), 4))).1
    });
    // Its button pressed where it is drawn.
    tree(cx);
    let button = cx
        .debug_bounds("op-center")
        .expect("the operation center's button");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    let t = tree(cx);
    assert_eq!(unnamed(&t), Vec::<String>::new(), "operation center open");
    assert_eq!(role(named(&t, &t!("ops.center_title"))), "List");
    for button in [
        t!("ops.queue_pause"),
        t!("ops.center_clear"),
        t!("toast.cancel"),
    ] {
        assert_eq!(role(named(&t, &button)), "Button", "{button}");
    }
}

/// A screen reader's Click reaches a button scrolled out of view: it runs the button's click,
/// rather than a mouse click where the button would be, which hit nothing or another control.
#[gpui::test]
fn a_screen_reader_can_press_a_button_out_of_view(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    // Short enough that the Network section is below the end of the sidebar.
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(240.)));
    let t = tree(cx);
    cx.simulate_a11y_action(
        node_id(&t, "Add network location…"),
        gpui::AccessibleAction::Click,
    );
    assert!(
        ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some(),
        "the dialog opens"
    );
}

/// A drive in the pinned list is named as on a tile and in This PC, not by its path (#371).
#[gpui::test]
fn a_pinned_drive_is_named_like_the_drive(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.pinned = vec![PathBuf::from(r"C:\")], cx);
        });
    });
    let t = tree(cx);
    let rows: Vec<&str> = nodes(&t)
        .filter(|n| role(n) == "TreeItem")
        .map(label)
        .collect();
    assert!(!rows.contains(&r"C:\"), "{rows:?}");
    assert_eq!(
        rows.iter().filter(|l| **l == "Local Disk (C:)").count(),
        2,
        "This PC and the pinned list: {rows:?}"
    );
}

/// A sidebar tree row tells its depth (from 0, as AccessKit counts it; UI Automation adds one),
/// and only the current folder's row says it is selected, so a screen reader doesn't call every
/// row "not selected" (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sidebar_tree_rows_tell_their_level(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let t = tree_with_here(cx);
    let level = |n: &Value| n["aria"]["level"].as_u64();
    let rows = || nodes(&t).filter(|n| role(n) == "TreeItem");
    let drive = rows()
        .filter(|n| label(n) == "Local Disk (C:)")
        .filter_map(level)
        .min();
    assert_eq!(drive, Some(0), "a top-level row is at depth 0");
    let w = rows()
        .find(|n| label(n) == "w")
        .expect("the current folder's row");
    assert!(level(w) > Some(0), "a nested row is deeper: {w}");
    assert_eq!(w["aria"]["selected"], Value::Bool(true));
    let drive_row = rows()
        .find(|n| label(n) == "Local Disk (C:)" && level(n) == Some(0))
        .expect("the drive's row");
    assert!(
        drive_row["aria"]["selected"].is_null(),
        "other rows are not marked not selected: {drive_row}"
    );
}

/// The tree once the sidebar shows the current folder's row ("w", under the drive).
fn tree_with_here(cx: &mut VisualTestContext) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let t = tree(cx);
        let here = nodes(&t).any(|n| role(n) == "TreeItem" && label(n) == "w");
        if here || Instant::now() > deadline {
            return t;
        }
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The key of the node that lists `key` among its children.
fn parent_key<'a>(tree: &'a Value, key: &str) -> Option<&'a str> {
    tree["nodes"]
        .as_object()?
        .iter()
        .find(|(_, n)| {
            n["children"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c.as_str() == Some(key)))
        })
        .map(|(k, _)| k.as_str())
}

/// The sidebar's rows are drawn one after another, but a folder's row sits under its parent's
/// row in the tree: NVDA counts a row's level from the rows it is under, and read every row as
/// "level 1" (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sidebar_tree_rows_sit_under_their_parent(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let t = tree_with_here(cx);
    let mut at: &str = t["nodes"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, n)| role(n) == "TreeItem" && label(n) == "w")
        .map(|(k, _)| k.as_str())
        .expect("the current folder's row");
    let mut above: Vec<(&str, &str)> = Vec::new();
    while let Some(up) = parent_key(&t, at) {
        let node = &t["nodes"][up];
        above.push((role(node), label(node)));
        assert!(above.len() < 100, "a loop in the tree: {above:?}");
        at = up;
    }
    let rows: Vec<&str> = above
        .iter()
        .filter(|(r, _)| *r == "TreeItem")
        .map(|(_, l)| *l)
        .collect();
    assert_eq!(rows, ["Local Disk (C:)"], "the rows above w: {above:?}");
    assert!(
        above.iter().any(|(r, _)| *r == "Tree"),
        "in the sidebar's tree: {above:?}"
    );
}

/// A folder named by its `desktop.ini`, as Windows names the user folder's Documents in other
/// languages, is shown (and read out) by that name; a folder without the read-only or system
/// attribute keeps its own, as in File Explorer (#370).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini names")]
fn a_folder_shows_the_name_its_desktop_ini_gives(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\u",
        vec![
            Entry::new("Documents", EntryKind::Dir, 0, None, 0x1),
            Entry::new("Plain", EntryKind::Dir, 0, None, 0),
        ],
    );
    let ini = |name: &str| {
        let text = format!("[.ShellClassInfo]\r\nLocalizedResourceName={name}\r\n");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    };
    fs.set_content(r"C:\u\Documents\desktop.ini", ini("Dokumente"));
    fs.set_content(r"C:\u\Plain\desktop.ini", ini("Not read"));
    let (ws, cx) = setup_workspace(cx, fs, r"C:\u");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\u"));
    cx.simulate_a11y_activation();
    let deadline = Instant::now() + Duration::from_secs(10);
    let rows = loop {
        let t = tree(cx);
        let rows: Vec<String> = nodes(&t)
            .filter(|n| role(n) == "ListBoxOption")
            .map(|n| label(n).to_owned())
            .collect();
        if rows.iter().any(|r| r.starts_with("Dokumente,")) || Instant::now() > deadline {
            break rows;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(rows.iter().any(|r| r.starts_with("Dokumente,")), "{rows:?}");
    assert!(rows.iter().any(|r| r.starts_with("Plain,")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.starts_with("Not read")), "{rows:?}");
}

/// The context menu's rows are told from the window that has the keys, the highlighted one as
/// focused: its levels are popup windows that are never active, which a screen reader doesn't
/// follow (#322).
#[gpui::test]
fn the_context_menu_tells_its_highlighted_row(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down shift-f10");
    let opened = focused(&tree(cx));
    assert!(
        matches!(opened.0.as_str(), "Menu" | "MenuItem"),
        "the menu has the focus: {opened:?}"
    );
    cx.simulate_keystrokes("down");
    let first = focused(&tree(cx));
    assert_eq!(first.0, "MenuItem", "{first:?}");
    assert!(!first.1.is_empty(), "{first:?}");
    cx.simulate_keystrokes("down");
    let second = focused(&tree(cx));
    assert_eq!(second.0, "MenuItem", "{second:?}");
    assert_ne!(first.1, second.1, "the next row is told");
    cx.simulate_keystrokes("escape");
    assert_eq!(focused(&tree(cx)).0, "ListBoxOption", "back on the file");
}

/// "Similar results" in search results (#396) is read like the item under the cursor once the
/// keyboard is on it, tells whether it is open, and opens by Enter and by a screen reader's
/// Expand.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_similar_results_row_reads_as_the_focused_item(cx: &mut TestAppContext) {
    use crate::explorer::similar::SimilarRow;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\k", vec![dir("sub"), file("notes.txt", 1)]);
    fs.insert_dir(r"C:\k\sub", vec![file("n_o_t_e_s.md", 1)]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), r"C:\k");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    cx.simulate_a11y_activation();
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("notes");
    wait_until(cx, &view, "the exact hit", |v| {
        final_hits(v) == ["notes.txt"] && v.similar_row() == Some((1, SimilarRow::Closed))
    });
    let similar = t!("list.similar").into_owned();
    // Into the list (the hit), then the row.
    press(cx, "down");
    let hit = focused(&tree(cx));
    assert_eq!(hit.0, "ListBoxOption", "{hit:?}");
    assert!(hit.1.starts_with("notes.txt"), "{hit:?}");
    press(cx, "down");
    let t = tree(cx);
    assert_eq!(focused(&t), ("ListBoxOption".to_owned(), similar.clone()));
    assert_eq!(named(&t, &similar)["aria"]["selected"], Value::Bool(true));
    assert_eq!(named(&t, &similar)["aria"]["expanded"], Value::Bool(false));

    press(cx, "enter");
    wait_until(cx, &view, "open", |v| {
        v.similar_row() == Some((1, SimilarRow::Open)) && final_hits(v).len() == 2
    });
    let t = tree(cx);
    assert_eq!(focused(&t).1, similar, "still on the row");
    assert_eq!(named(&t, &similar)["aria"]["expanded"], Value::Bool(true));

    // A screen reader's Collapse and Expand work too.
    cx.simulate_a11y_action(node_id(&t, &similar), gpui::AccessibleAction::Collapse);
    wait_until(cx, &view, "closed", |v| {
        v.similar_row() == Some((1, SimilarRow::Closed))
    });
    let t = tree(cx);
    cx.simulate_a11y_action(node_id(&t, &similar), gpui::AccessibleAction::Expand);
    wait_until(cx, &view, "open again", |v| {
        v.similar_row() == Some((1, SimilarRow::Open))
    });
}

/// The node the focus is on as "Role label", for comparing across frames.
fn focus_desc(tree: &Value) -> Option<String> {
    let key = tree["active_descendant_focus"]
        .as_str()
        .or_else(|| tree["gpui_focus"].as_str())?;
    let node = &tree["nodes"][key];
    Some(format!("{} {}", role(node), label(node)))
}

/// Whether the keyboard focus is on the Settings categories (not just a page under them, whose
/// selected category is then read as focused).
fn on_categories(tree: &Value) -> bool {
    tree["gpui_focus"]
        .as_str()
        .is_some_and(|key| role(&tree["nodes"][key]) == "TabList")
}

/// Roles Tab stops at.
const KEYED: &[&str] = &[
    "Button",
    "CheckBox",
    "ComboBox",
    "Link",
    // The keyboard shortcuts list's current row is a stop (#881).
    "ListItem",
    "RadioButton",
    "Slider",
    "Switch",
    "TextInput",
];

/// The controls on the Settings page as "Role label": what Tab must reach. The categories are one
/// stop of their own; the window's caption buttons and tabs aren't the page's.
fn settings_controls(tree: &Value) -> std::collections::BTreeSet<String> {
    let page = nodes(tree)
        .find(|n| role(n) == "Group" && label(n) == "Settings")
        .expect("the settings page");
    let mut out = std::collections::BTreeSet::new();
    let mut stack: Vec<&Value> = vec![page];
    while let Some(node) = stack.pop() {
        if matches!(role(node), "TabList") {
            continue;
        }
        if KEYED.contains(&role(node))
            && !matches!(
                label(node),
                "Minimize" | "Maximize" | "Restore" | "Close window"
            )
            // A control that can't be used isn't a stop ("Reset all" with nothing to reset).
            && node["aria"]["disabled"] != Value::Bool(true)
            && !(role(node) == "RadioButton"
                && node["aria"]["toggled"] != Value::String("True".into()))
        {
            out.insert(format!("{} {}", role(node), label(node)));
        }
        if let Some(children) = node["children"].as_array() {
            // A list is one stop (#881): Tab reaches its first item and that item's buttons, the
            // arrow keys the others.
            let take = if role(node) == "List" {
                1
            } else {
                children.len()
            };
            stack.extend(
                children
                    .iter()
                    .take(take)
                    .filter_map(|c| c.as_str())
                    .map(|k| &tree["nodes"][k]),
            );
        }
    }
    out
}

/// Tab reaches every control of Settings, on every page with every section open, and goes round
/// to the categories after the last one (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_reaches_every_settings_control(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    let first = tree(cx);
    let pages: Vec<String> = nodes(&first)
        .filter(|n| role(n) == "Tab" && n["aria"]["selected"].is_boolean())
        .map(|n| label(n).to_owned())
        .filter(|l| l != "w" && l != "Settings")
        .collect();
    let mut missed = Vec::new();
    for page in &pages {
        let t = tree(cx);
        cx.simulate_a11y_action(node_id(&t, page), gpui::AccessibleAction::Click);
        let mut seen = std::collections::HashSet::new();
        loop {
            let t = tree(cx);
            let next = nodes(&t).find(|n| {
                role(n) == "Button"
                    && n["aria"]["expanded"] == Value::Bool(false)
                    && !seen.contains(label(n))
                    // The sidebar's "+" opens a card that takes the keyboard.
                    && label(n) != t!("workspaces.save_these")
            });
            let Some(next) = next else { break };
            seen.insert(label(next).to_owned());
            let id = accesskit::NodeId(next["accesskit_id"].as_str().unwrap().parse().unwrap());
            cx.simulate_a11y_action(id, gpui::AccessibleAction::Expand);
        }
        let t = tree(cx);
        let want = settings_controls(&t);
        // From the categories round to them again.
        if !on_categories(&tree(cx)) {
            cx.simulate_keystrokes("f6");
        }
        assert!(
            on_categories(&tree(cx)),
            "{page}: F6 goes to the categories"
        );
        let mut got = std::collections::BTreeSet::new();
        let mut path = Vec::new();
        let mut round = false;
        for _ in 0..want.len() + 20 {
            cx.simulate_keystrokes("tab");
            let t = tree(cx);
            let at = focus_desc(&t).unwrap_or_else(|| format!("none ({:?})", t["gpui_focus"]));
            path.push(at.clone());
            if on_categories(&t) {
                round = true;
                break;
            }
            got.insert(at);
        }
        assert!(
            round,
            "{page}: Tab goes round to the categories; went {path:#?}"
        );
        missed.extend(want.difference(&got).map(|d| format!("{page} › {d}")));
    }
    assert_eq!(missed, Vec::<String>::new(), "not reached with Tab");
}

/// The settings as they are now.
fn settings_now(cx: &mut VisualTestContext) -> crate::settings::Settings {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .clone()
    })
}

/// Presses and releases `key`, as a person does: GPUI presses the focused control on the release
/// of Space or Enter, which `simulate_keystrokes` doesn't send.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    cx.run_until_parked();
}

/// Opens Settings on the category `down` steps below the first, with the focus on the categories.
fn settings_at(cx: &mut VisualTestContext, down: usize) {
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.simulate_keystrokes("f6");
    assert!(on_categories(&tree(cx)), "F6 goes to the categories");
    for _ in 0..down {
        cx.simulate_keystrokes("down");
    }
}

/// Up and Down on the categories show each page; Space presses a switch; Enter opens a dropdown,
/// whose arrows and Enter pick (#322).
#[gpui::test]
fn settings_work_from_the_keyboard(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    settings_at(cx, 2);
    let t = tree(cx);
    assert_eq!(focus_desc(&t).as_deref(), Some("Tab Browsing"));

    cx.simulate_keystrokes("tab");
    assert_eq!(
        focus_desc(&tree(cx)).as_deref(),
        Some("Switch Show hidden items")
    );
    let before = settings_now(cx).show_hidden;
    press(cx, "space");
    assert_eq!(
        settings_now(cx).show_hidden,
        !before,
        "Space toggles the switch"
    );
    press(cx, "enter");
    assert_eq!(settings_now(cx).show_hidden, before, "and so does Enter");

    cx.simulate_keystrokes("shift-tab");
    assert!(
        on_categories(&tree(cx)),
        "Shift+Tab goes back to the categories"
    );
    // File operations, whose first control is a dropdown.
    cx.simulate_keystrokes("down down down tab");
    assert_eq!(focus_desc(&tree(cx)).as_deref(), Some(DRAG_COMBO));
    let before = settings_now(cx).drag_default;
    press(cx, "enter");
    assert_eq!(
        named(&tree(cx), DRAG)["aria"]["expanded"],
        Value::Bool(true),
        "Enter opens the list"
    );
    cx.simulate_keystrokes("down");
    press(cx, "enter");
    assert_ne!(
        settings_now(cx).drag_default,
        before,
        "Down and Enter pick the next choice"
    );
    assert_eq!(
        focus_desc(&tree(cx)).as_deref(),
        Some(DRAG_COMBO),
        "the focus stays"
    );
}

/// Settings › File operations' first control: what a drag with no key held does.
const DRAG: &str = "Dragging files with no key held";
const DRAG_COMBO: &str = "ComboBox Dragging files with no key held";

/// A closed dropdown changes its value with the arrows, Home and End, as a Windows combo box
/// does, and Alt+Down opens the list (#322).
#[gpui::test]
fn arrows_change_a_closed_dropdown(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    settings_at(cx, 5);
    cx.simulate_keystrokes("tab");
    assert_eq!(focus_desc(&tree(cx)).as_deref(), Some(DRAG_COMBO));
    let combo = |t: &Value| named_as(t, "ComboBox", DRAG)["aria"]["value"].clone();
    let first = settings_now(cx).drag_default;
    cx.simulate_keystrokes("end");
    let last = settings_now(cx).drag_default;
    assert_ne!(last, first, "End picks the last choice");
    let t = tree(cx);
    assert_eq!(
        named_as(&t, "ComboBox", DRAG)["aria"]["expanded"],
        Value::Bool(false),
        "the list stays closed"
    );
    assert_eq!(
        focus_desc(&t).as_deref(),
        Some(DRAG_COMBO),
        "the focus stays"
    );
    let at_end = combo(&t);
    cx.simulate_keystrokes("down");
    assert_eq!(
        settings_now(cx).drag_default,
        last,
        "Down stops at the last"
    );
    cx.simulate_keystrokes("up");
    assert_ne!(
        settings_now(cx).drag_default,
        last,
        "Up picks the one before"
    );
    assert_ne!(combo(&tree(cx)), at_end, "and the value is read as it");
    cx.simulate_keystrokes("home");
    assert_eq!(settings_now(cx).drag_default, first, "Home picks the first");
    cx.simulate_keystrokes("alt-down");
    assert_eq!(
        named_as(&tree(cx), "ComboBox", DRAG)["aria"]["expanded"],
        Value::Bool(true),
        "Alt+Down opens the list"
    );
    let chosen = combo(&tree(cx));
    cx.simulate_keystrokes("down");
    assert_ne!(
        combo(&tree(cx)),
        chosen,
        "the option the keys are on is read, as the list is in another window"
    );
    assert_eq!(settings_now(cx).drag_default, first, "and not picked yet");
    cx.simulate_keystrokes("escape");
    assert_eq!(combo(&tree(cx)), chosen, "Esc: the choice as it was");
}

/// The theme tiles are one stop: the arrows pick the next or previous tile, and the picked one is
/// read as focused (#322).
#[gpui::test]
fn arrows_pick_a_theme(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    settings_at(cx, 1);
    // The theme's tiles are the page's first stop.
    cx.simulate_keystrokes("tab");
    let first = focus_desc(&tree(cx)).expect("a tile has the focus");
    assert!(first.starts_with("RadioButton "), "{first}");
    let before = settings_now(cx).theme;
    cx.simulate_keystrokes("right");
    let next = focus_desc(&tree(cx)).expect("a tile has the focus");
    assert!(
        next.starts_with("RadioButton ") && next != first,
        "{first} then {next}"
    );
    assert_ne!(settings_now(cx).theme, before, "Right picks the next theme");
    cx.simulate_keystrokes("left");
    assert_eq!(focus_desc(&tree(cx)), Some(first), "Left picks it back");
    cx.simulate_keystrokes("tab");
    assert!(
        !focus_desc(&tree(cx))
            .unwrap_or_default()
            .starts_with("RadioButton "),
        "Tab leaves the tiles"
    );
}

/// The theme is three tiles (Light, Dark, System) and the dark theme a line of its own under
/// them: settings saved with dark gray show Dark picked and "Dark gray" as the dark style, picking
/// a tile keeps the dark style, and each is marked and reset on its own.
#[gpui::test]
fn the_theme_is_a_mode_and_a_dark_style(cx: &mut TestAppContext) {
    use crate::settings::{DarkShade, SettingsStore, ThemeMode};
    let (_ws, cx) = window(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.theme = ThemeMode::Dark;
                    st.dark_shade = DarkShade::Gray;
                },
                cx,
            );
        });
    });
    settings_at(cx, 1);
    let dark = t!("settings.theme_dark").into_owned();
    let gray = t!("settings.theme_gray").into_owned();
    let style = t!("settings.dark_style").into_owned();
    let names = [
        t!("settings.theme_light").into_owned(),
        dark.clone(),
        gray.clone(),
        t!("settings.theme_system").into_owned(),
    ];
    let t = tree(cx);
    let tiles: Vec<String> = nodes(&t)
        .filter(|n| role(n) == "RadioButton" && names.iter().any(|name| name == label(n)))
        .map(|n| label(n).to_owned())
        .collect();
    assert_eq!(tiles.len(), 3, "Light, Dark and System: {tiles:?}");
    assert!(!tiles.contains(&gray), "{tiles:?}");
    assert_eq!(
        named_as(&t, "RadioButton", &dark)["aria"]["toggled"],
        Value::String("True".into()),
        "Dark is picked"
    );
    assert_eq!(
        named_as(&t, "ComboBox", &style)["aria"]["value"],
        Value::String(gray),
        "the dark style is dark gray"
    );

    press_as(cx, "RadioButton", &t!("settings.theme_system"));
    assert_eq!(settings_now(cx).theme, ThemeMode::System);
    press_as(cx, "RadioButton", &dark);
    let s = settings_now(cx);
    assert_eq!(
        (s.theme, s.dark_shade),
        (ThemeMode::Dark, DarkShade::Gray),
        "picking Dark keeps the dark style"
    );

    cx.run_until_parked();
    assert!(cx.debug_bounds("modified theme").is_some());
    assert!(cx.debug_bounds("modified dark-style").is_some());
    press_as(
        cx,
        "Button",
        &t!("settings.reset_row", name = t!("settings.dark_style")),
    );
    let s = settings_now(cx);
    assert_eq!(
        (s.theme, s.dark_shade),
        (ThemeMode::Dark, DarkShade::Black),
        "its reset leaves the theme"
    );
    cx.run_until_parked();
    assert!(cx.debug_bounds("modified theme").is_some());
    assert!(cx.debug_bounds("modified dark-style").is_none());
}

/// The accent is a row of round swatches, one stop whose arrows pick; "Custom" beside them opens
/// the hue strip and the code, which are closed until then.
#[gpui::test]
fn accent_swatches_and_custom(cx: &mut TestAppContext) {
    use crate::settings::Accent;
    let (_ws, cx) = window(cx);
    settings_at(cx, 1);
    let arke = t!("accent.arke").into_owned();
    let custom = t!("settings.custom").into_owned();
    let t = tree(cx);
    assert_eq!(
        named_as(&t, "RadioButton", &arke)["aria"]["toggled"],
        Value::String("True".into())
    );
    assert_eq!(
        named_as(&t, "Button", &custom)["aria"]["expanded"],
        Value::Bool(false)
    );
    assert!(
        cx.debug_bounds("accent-code").is_none(),
        "the code waits for Custom"
    );
    // The theme's tiles, the dark style, then the swatches.
    cx.simulate_keystrokes("tab tab tab");
    assert_eq!(focus_desc(&tree(cx)), Some(format!("RadioButton {arke}")));
    cx.simulate_keystrokes("right");
    assert_eq!(
        settings_now(cx).accent,
        Accent::Color(crate::theme::ACCENT_PRESETS[0].1),
        "Right picks the next swatch"
    );
    assert_eq!(
        focus_desc(&tree(cx)),
        Some(format!("RadioButton {}", t!("accent.blue")))
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(focus_desc(&tree(cx)), Some(format!("Button {custom}")));
    press(cx, "enter");
    assert_eq!(
        named_as(&tree(cx), "Button", &custom)["aria"]["expanded"],
        Value::Bool(true)
    );
    assert!(cx.debug_bounds("accent-code").is_some(), "Custom opens it");
    cx.simulate_keystrokes("tab");
    assert!(
        focus_desc(&tree(cx)).is_some_and(|d| d.starts_with("TextInput ")),
        "the code comes next"
    );
}

/// A control Tab moves to below the end of the view comes into view (#322).
#[gpui::test]
fn tab_brings_the_control_into_view(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(420.)));
    // Browsing, whose last control is far down.
    settings_at(cx, 2);
    let view = cx.update(|window, _| window.viewport_size());
    let out = cx
        .debug_bounds("details-tree")
        .expect("the switch is drawn");
    assert!(
        out.bottom() > view.height,
        "it starts below the view: {out:?}"
    );
    let last = "Switch Expand folders in the list";
    let mut path = Vec::new();
    while path.len() < 60 {
        cx.simulate_keystrokes("tab");
        let at = focus_desc(&tree(cx)).unwrap_or_default();
        path.push(at.clone());
        if at == last {
            break;
        }
    }
    assert_eq!(path.last().map(String::as_str), Some(last), "{path:?}");
    let now = cx
        .debug_bounds("details-tree")
        .expect("the switch is drawn");
    assert!(
        now.top() >= gpui::px(0.) && now.bottom() <= view.height,
        "in view: {now:?} in {view:?}"
    );
}

/// Tab and Shift+Tab stay in the "Remove Arke" dialog over Settings (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Remove Arke is Windows only")]
fn tab_stays_in_the_remove_dialog(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    let t = tree(cx);
    cx.simulate_a11y_action(
        node_id(&t, "About and updates"),
        gpui::AccessibleAction::Click,
    );
    let t = tree(cx);
    cx.simulate_a11y_action(node_id(&t, "Remove…"), gpui::AccessibleAction::Click);
    let t = tree(cx);
    let dialog = nodes(&t)
        .find(|n| role(n) == "AlertDialog")
        .expect("the dialog opens");
    let mut inside = std::collections::BTreeSet::new();
    let mut stack = vec![dialog];
    while let Some(node) = stack.pop() {
        inside.insert(format!("{} {}", role(node), label(node)));
        if let Some(children) = node["children"].as_array() {
            stack.extend(
                children
                    .iter()
                    .filter_map(|c| c.as_str())
                    .map(|k| &t["nodes"][k]),
            );
        }
    }
    let mut went = Vec::new();
    for key in [
        "tab",
        "tab",
        "tab",
        "tab",
        "tab",
        "shift-tab",
        "shift-tab",
        "shift-tab",
    ] {
        cx.simulate_keystrokes(key);
        went.push(focus_desc(&tree(cx)).unwrap_or_default());
    }
    assert!(
        went.iter().all(|d| inside.contains(d)),
        "{went:?} in {inside:?}"
    );
    assert!(
        went.iter().collect::<std::collections::BTreeSet<_>>().len() > 1,
        "Tab moves between the dialog's controls: {went:?}"
    );
}

/// A text field Tab moves to below the end of the view comes into view too (#322).
#[gpui::test]
fn tab_brings_a_text_field_into_view(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    // A color of the user's own: the accent's code shows from the start.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.accent = crate::settings::Accent::Color(0x12_3456),
                cx,
            );
        });
    });
    cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(420.)));
    settings_at(cx, 1);
    let view = cx.update(|window, _| window.viewport_size());
    let out = cx.debug_bounds("accent-code").expect("the field is drawn");
    assert!(
        out.bottom() > view.height,
        "it starts below the view: {out:?}"
    );
    let mut path = Vec::new();
    while path.len() < 20 {
        cx.simulate_keystrokes("tab");
        let at = focus_desc(&tree(cx)).unwrap_or_default();
        path.push(at.clone());
        if at.starts_with("TextInput ") {
            break;
        }
    }
    assert!(
        path.last().is_some_and(|d| d.starts_with("TextInput ")),
        "{path:?}"
    );
    let now = cx.debug_bounds("accent-code").expect("the field is drawn");
    assert!(
        now.top() >= gpui::px(0.) && now.bottom() <= view.height,
        "in view: {now:?} in {view:?}"
    );
}

/// What's new works from the keyboard: Tab goes through the versions and the links at the
/// bottom, each named, and Enter on the GitHub line opens it (#322).
#[gpui::test]
fn whats_new_links_work_from_the_keyboard(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    let page = tree(cx);
    assert_eq!(unnamed(&page), Vec::<String>::new(), "what's new");
    let changelog = format!("Link {}", t!("whats_new.changelog"));
    let star = format!("Link {}", t!("whats_new.star"));
    let mut path = Vec::new();
    for _ in 0..100 {
        cx.simulate_keystrokes("tab");
        let at = focus_desc(&tree(cx)).unwrap_or_default();
        if at == star {
            break;
        }
        path.push(at);
    }
    assert_eq!(
        focus_desc(&tree(cx)).as_deref(),
        Some(star.as_str()),
        "Tab reaches the GitHub line; went {path:#?}"
    );
    assert!(
        path.contains(&changelog),
        "and the changelog before it; went {path:#?}"
    );
    press(cx, "enter");
    assert_eq!(
        cx.update(|_, cx| crate::workspace::update_page::opened_urls_for_test(cx)),
        [crate::build_info::SOURCE_URL]
    );
}

/// #424: the current folder is a favorite: its row is the one read as selected, not the same
/// folder's row under This PC.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_favorite_that_is_the_current_folder_is_the_selected_row(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.pinned = vec![PathBuf::from(r"C:\w")], cx);
        });
    });
    cx.run_until_parked();
    let t = tree_with_here(cx);
    let selected = nodes(&t)
        .filter(|n| role(n) == "TreeItem" && label(n) == "w")
        .filter(|n| n["aria"]["selected"] == Value::Bool(true))
        .count();
    assert_eq!(selected, 1, "one row of w is the selected one");
}

/// Settings search (#400): the box is named, its hits are a named list whose items say the
/// setting and its page, and nothing on the way is unnamed.
#[gpui::test]
fn the_settings_search_is_named(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    let page = tree(cx);
    let find = t!("settings.find_setting");
    assert!(
        nodes(&page).any(|n| role(n) == "TextInput" && label(n) == find),
        "the box is named after its placeholder"
    );
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("hidden");
    let found = tree(cx);
    assert_eq!(unnamed(&found), Vec::<String>::new(), "settings search");
    assert!(
        nodes(&found).any(|n| role(n) == "ListBox" && label(n) == t!("a11y.results")),
        "the hits are a named list"
    );
    let item =
        crate::a11y::item_label(&t!("settings.show_hidden"), &[t!("settings.page_browsing")]);
    assert!(
        nodes(&found).any(|n| role(n) == "ListBoxOption" && label(n) == item),
        "{item:?} is listed"
    );
    assert!(
        nodes(&found).any(|n| role(n) == "Button" && label(n) == t!("a11y.clear_filter")),
        "the clear button is named"
    );
}

/// Another language chosen in Settings: the boxes already there say what they are for in it, like
/// the rest of the page.
#[gpui::test]
fn the_settings_search_follows_the_language(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    let language = crate::settings::Language::of("ja").expect("Arke speaks it");
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.language = language, cx));
    });
    cx.run_until_parked();
    let page = tree(cx);
    let find = t!("settings.find_setting", locale = "ja");
    assert!(
        nodes(&page).any(|n| role(n) == "TextInput" && label(n) == find),
        "the box is named in the new language"
    );
}

/// Home's cards are links named like the places they open (#322), and the card under the
/// keyboard's ring is what a screen reader reads as focused as the arrow keys move it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_cards_are_named_and_read_as_the_keyboard_moves(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.favorites = Some(vec![PathBuf::from(r"C:\w")]), cx);
        });
    });
    open_home(cx, false);
    let home = tree(cx);
    assert_eq!(unnamed(&home), Vec::<String>::new(), "Home");
    let link = |t: &Value, name: &str| nodes(t).any(|n| role(n) == "Button" && label(n) == name);
    assert!(link(&home, "w"), "the favorite's card");
    assert!(link(&home, "Local Disk (C:)"), "the drive's card");

    // The first key brings the ring up on the first card.
    cx.simulate_keystrokes("home");
    let t = tree(cx);
    assert_eq!(focused(&t), ("Button".to_owned(), "w".to_owned()));
    cx.simulate_keystrokes("down");
    let t = tree(cx);
    assert_eq!(
        focused(&t),
        ("Button".to_owned(), "Local Disk (C:)".to_owned())
    );
}

/// What the UI Automation scan does on Home: nothing is touched, the page has the keyboard and
/// the first card is what a screen reader reports as focused (no key pressed, no ring). Tab then
/// walks the page's sections, reaches the sidebar and comes back round; it never alternates
/// between two elements (#322).
#[gpui::test]
fn tab_from_the_first_home_card_walks_on(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.favorites = Some(vec![PathBuf::from(r"C:\w")]), cx);
        });
    });
    open_home(cx, false);
    let start = focused(&tree(cx));
    assert_eq!(start.0, "Button", "{start:?}");
    let mut went = vec![start.clone()];
    let mut sidebar = false;
    for _ in 0..8 {
        cx.simulate_keystrokes("tab");
        went.push(focused(&tree(cx)));
        sidebar |= super::sidebar_keys::keyboard_stop(cx) == "sidebar";
    }
    let mut distinct = went.clone();
    distinct.sort();
    distinct.dedup();
    assert!(distinct.len() > 2, "{went:?}");
    // The ring wasn't showing: the first Tab shows it on the first card (favorites) instead of
    // walking past it to the drives.
    assert_eq!(
        went[1], start,
        "the first Tab stays on the first card: {went:?}"
    );
    assert!(went[2..].iter().any(|w| *w != start), "then it walks on");
    assert!(sidebar, "Tab reaches the sidebar: {went:?}");
    assert!(went[1..].contains(&start), "and comes back: {went:?}");
}

/// #2233: turning off "Keep running" stops "Open folders in Arke" and Win+E, which its row says
/// before it happens: they show off and keep the user's choice, which is back with it. #2542: they
/// can be turned on while it is off, which turns it on too, and say so.
#[gpui::test]
#[cfg_attr(
    not(windows),
    ignore = "Win+E is Windows' own; other systems don't show its switch"
)]
fn integration_switches_wait_for_keep_running_and_keep_their_values(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let (_ws, cx) = window(cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1400.)));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.keep_running = true;
                    st.open_folders_in_arke = true;
                    st.win_e_opens_arke = true;
                },
                cx,
            );
        });
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    let warning = t!("settings.keep_running_takeover");
    let also = t!("settings.also_keeps_running");
    let press = |cx: &mut VisualTestContext, page: &str, id: &'static str| {
        settings_category(cx, page);
        cx.run_until_parked();
        let said = tree(cx).to_string().contains(&*warning);
        let at = cx.debug_bounds(id).expect(id).center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
        said
    };
    // The integration page's two switches, and whether the page says what they turn on too.
    let integration = |cx: &mut VisualTestContext| {
        settings_category(cx, &t!("settings.page_integration"));
        cx.run_until_parked();
        let tree = tree(cx);
        let state = |title: &str| {
            let node = named_as(&tree, "Switch", title);
            assert_ne!(
                node["aria"]["disabled"],
                Value::Bool(true),
                "{title}: always there to be turned on"
            );
            node["aria"]["toggled"] == Value::String("True".into())
        };
        (
            state(&t!("settings.takeover")),
            state(&t!("settings.win_e")),
            tree.to_string().contains(&*also),
        )
    };
    assert_eq!(integration(cx), (true, true, false));

    let general = t!("settings.page_general").into_owned();
    assert!(press(cx, &general, "keep-running"), "said before it's off");
    let s = settings(cx);
    assert!(!s.keep_running);
    assert!(
        s.open_folders_in_arke && s.win_e_opens_arke,
        "their values are not touched"
    );
    assert_eq!(
        integration(cx),
        (false, false, true),
        "they do nothing now, and the note is there"
    );
    assert!(
        !press(cx, &general, "keep-running"),
        "nothing left to warn of"
    );
    assert!(settings(cx).keep_running);
    assert_eq!(integration(cx), (true, true, false), "as they were");

    // Off once more, and each turned on from its own switch.
    let integrated = t!("settings.page_integration").into_owned();
    press(cx, &general, "keep-running");
    press(cx, &integrated, "takeover");
    assert!(settings(cx).keep_running);
    assert_eq!(integration(cx), (true, true, false));
    press(cx, &integrated, "win-e");
    assert_eq!(integration(cx), (true, false, false), "off on its own");
    press(cx, &general, "keep-running");
    press(cx, &integrated, "win-e");
    let s = settings(cx);
    assert!(s.keep_running && s.open_folders_in_arke && s.win_e_opens_arke);
    // Turned off, it leaves Arke in the background.
    press(cx, &integrated, "takeover");
    let s = settings(cx);
    assert!(s.keep_running && !s.open_folders_in_arke);
}

/// The node with role `role` named `name`.
fn named_as<'a>(tree: &'a Value, role_is: &str, name: &str) -> &'a Value {
    nodes(tree)
        .find(|n| role(n) == role_is && label(n) == name)
        .unwrap_or_else(|| panic!("no {role_is} named {name:?}"))
}

/// The node the keyboard focus is on (not an active item under it).
fn gpui_focused(tree: &Value) -> &Value {
    let key = tree["gpui_focus"]
        .as_str()
        .expect("something has the focus");
    &tree["nodes"][key]
}

/// What's new: a version is a button read with what it is ("0.10.2 · What's new"), collapsed or
/// expanded; Enter opens it, and its notes follow as a group Tab stops at, read with the notes and
/// holding a text node per line (#322).
#[gpui::test]
fn whats_new_versions_open_from_the_keyboard(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    let t = tree(cx);
    let title = format!(" · {}", t!("whats_new.title"));
    // One from before 0.15, whose notes are a single list: later ones are by area.
    let folded = nodes(&t)
        .find(|n| {
            role(n) == "Button"
                && label(n).starts_with("0.14.2")
                && label(n).contains(&title)
                && n["aria"]["expanded"] == Value::Bool(false)
        })
        .expect("a folded version");
    let name = label(folded).to_owned();
    let version = name.split(" · ").next().unwrap_or_default().to_owned();
    assert!(
        actions(folded).contains(&"Expand"),
        "a screen reader can open it: {:?}",
        actions(folded)
    );
    let button = format!("Button {name}");
    let mut path = Vec::new();
    for _ in 0..300 {
        cx.simulate_keystrokes("tab");
        let at = focus_desc(&tree(cx)).unwrap_or_default();
        if at == button {
            break;
        }
        path.push(at);
    }
    assert_eq!(
        focus_desc(&tree(cx)).as_deref(),
        Some(button.as_str()),
        "Tab reaches it; went {path:#?}"
    );
    press(cx, "enter");
    let t = tree(cx);
    assert_eq!(
        named_as(&t, "Button", &name)["aria"]["expanded"],
        Value::Bool(true),
        "Enter opens it"
    );
    cx.simulate_keystrokes("tab");
    let t = tree(cx);
    let notes = gpui_focused(&t);
    assert_eq!(
        (role(notes), label(notes)),
        ("Group", version.as_str()),
        "Tab goes on to its notes"
    );
    assert!(
        notes["aria"]["description"]
            .as_str()
            .is_some_and(|d| !d.trim().is_empty()),
        "the notes are read with it: {notes}"
    );
    let lines = notes["children"].as_array().map_or_default(|c| {
        c.iter()
            .filter_map(|k| k.as_str())
            .map(|k| &t["nodes"][k])
            .filter(|n| role(n) == "Label" && n["aria"]["value"].is_string())
            .count()
    });
    assert!(lines > 0, "each line is a text node: {notes}");

    // The screen reader's Collapse folds it again.
    cx.simulate_a11y_action(node_id(&t, &name), gpui::AccessibleAction::Collapse);
    assert_eq!(
        named_as(&tree(cx), "Button", &name)["aria"]["expanded"],
        Value::Bool(false),
        "Collapse folds it"
    );
}

/// The welcome page opened from Settings › About is a tab of its own with the keyboard on Get
/// started, so a screen reader reads it out; Tab goes down the page; Esc closes it and the
/// Settings tab comes back with the keyboard in it (#322).
#[gpui::test]
fn the_welcome_page_takes_the_focus_and_gives_it_back(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    let t = tree(cx);
    cx.simulate_a11y_action(
        node_id(&t, "About and updates"),
        gpui::AccessibleAction::Click,
    );
    if !on_categories(&tree(cx)) {
        cx.simulate_keystrokes("f6");
    }
    assert!(on_categories(&tree(cx)), "F6 goes to the categories");
    let opener = {
        let t = tree(cx);
        let title = t!("onboarding.settings_title");
        let node = nodes(&t)
            .find(|n| role(n) == "Button" && label(n).starts_with(&*title))
            .expect("the Setup guide button");
        format!("Button {}", label(node))
    };
    let mut path = Vec::new();
    for _ in 0..100 {
        cx.simulate_keystrokes("tab");
        let at = focus_desc(&tree(cx)).unwrap_or_default();
        if at == opener {
            break;
        }
        path.push(at);
    }
    assert_eq!(
        focus_desc(&tree(cx)).as_deref(),
        Some(opener.as_str()),
        "Tab reaches the button; went {path:#?}"
    );
    press(cx, "enter");
    let next = format!("Button {}", t!("welcome.next"));
    assert_eq!(
        focus_desc(&tree(cx)).as_deref(),
        Some(next.as_str()),
        "the page opens with the keyboard on Next"
    );
    let t = tree(cx);
    assert!(
        nodes(&t).any(|n| role(n) == "Heading" && label(n) == t!("onboarding.welcome")),
        "its title is a heading"
    );
    // The line under the title is text a reader reaches, after the heading (#2188).
    let screen = screen::Screen::read(cx);
    let order = screen.in_order();
    let at = |role_is: &str, text: &str| {
        order
            .iter()
            .position(|n| n.role() == role_is && n.label() == text)
    };
    let heading = at("Heading", &t!("onboarding.welcome")).expect("the heading");
    let lead = at("Label", &t!("welcome.lead")).expect("the line under the title is a Label");
    assert!(heading < lead, "read after the heading");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        focus_desc(&tree(cx)),
        Some(format!("Button {}", t!("welcome.skip"))),
        "Shift+Tab goes to what is before Next"
    );
    cx.simulate_keystrokes("tab");
    assert_eq!(focus_desc(&tree(cx)).as_deref(), Some(next.as_str()));
    cx.simulate_keystrokes("escape");
    let t = tree(cx);
    assert!(
        !nodes(&t).any(|n| role(n) == "Heading" && label(n) == t!("onboarding.welcome")),
        "Esc closes it"
    );
    assert!(
        nodes(&t).any(|n| format!("{} {}", role(n), label(n)) == opener),
        "the Settings tab is back, with the button that opened it"
    );
    assert!(focus_desc(&t).is_some(), "with the keyboard in it");
}

/// A settings row's title and the line under it are text a screen reader reaches (with the pointer
/// on them or moving by text), and the row's switch is named after the same title and carries the
/// line as its description (#2190).
#[gpui::test]
fn a_settings_rows_text_is_read_with_its_switch(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1400.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    settings_category(cx, &t!("settings.page_general"));
    cx.run_until_parked();
    let t = tree(cx);
    let title = t!("settings.keep_running");
    let switch = named_as(&t, "Switch", &title);
    let desc = switch["aria"]["description"]
        .as_str()
        .expect("the row has a second line");
    assert!(
        texts(&t).contains(&&*format!("{title}\n{desc}")),
        "the row's title and the line the switch is told are text of their own"
    );
    assert!(
        !nodes(&t).any(|n| role(n) == "Label" && label(n) == title),
        "which doesn't take the switch's name a second time"
    );
}

/// The texts a screen reader reaches that aren't a control's name.
fn texts(tree: &Value) -> Vec<&str> {
    nodes(tree)
        .filter(|n| role(n) == "Label")
        .filter_map(|n| n["aria"]["value"].as_str())
        .collect()
}

/// On every settings page, the row of each switch, dropdown and slider is text a screen reader
/// reaches, and so is what an open card holds: exporting and importing the settings, whose path
/// box reads its placeholder too (#2190).
#[gpui::test]
fn every_settings_page_is_text_a_reader_reaches(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(6000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    let mut unread = Vec::new();
    for page in [
        "settings.page_general",
        "settings.appearance",
        "settings.page_browsing",
        "settings.page_tabs_windows",
        "settings.page_sidebar_home",
        "settings.page_file_ops",
        "settings.search",
        "settings.context_menu",
        "settings.page_integration",
    ] {
        settings_category(cx, &t!(page));
        let t = tree(cx);
        let texts = texts(&t);
        let page_node = nodes(&t)
            .find(|n| role(n) == "Group" && label(n) == "Settings")
            .expect("the settings page");
        let mut stack = vec![page_node];
        while let Some(node) = stack.pop() {
            if matches!(role(node), "Switch" | "ComboBox" | "Slider")
                && !texts.iter().any(|x| x.lines().next() == Some(label(node)))
            {
                unread.push(format!("{page}: {} {}", role(node), label(node)));
            }
            if let Some(children) = node["children"].as_array() {
                stack.extend(children.iter().map(|id| &t["nodes"][id.as_str().unwrap()]));
            }
        }
    }
    assert!(unread.is_empty(), "\n{}", unread.join("\n"));

    settings_category(cx, &t!("settings.page_general"));
    click_drawn_with(cx, "backup", gpui::Modifiers::none());
    let t = tree(cx);
    let texts = texts(&t);
    for text in [
        "backup.export_title",
        "backup.export_desc",
        "backup.import_title",
        "backup.import_desc",
    ] {
        assert!(texts.contains(&&*t!(text)), "{text} isn't read");
    }
    let path = nodes(&t)
        .filter(|n| role(n) == "TextInput")
        .find(|n| texts.contains(&label(n)))
        .expect("the empty path box says what goes in it");
    assert!(!label(path).is_empty());
}

/// What the cards of About and updates hold is text a reader reaches as well: each setting of the
/// updates as one with the line under it, the lines about the report, and the report (#2190).
#[gpui::test]
fn the_about_cards_are_text_a_reader_reaches(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(6000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    settings_category(cx, &t!("settings.about"));
    let report = "- Arke: 1\n- a line of the log";
    cx.update(|_, cx| Workspace::set_report_text_for_test(report.to_owned(), cx));
    expand_card(cx, &t!("update.title"));
    expand_card(cx, &t!("report.title"));
    let t = tree(cx);
    let texts = texts(&t);
    for (title, desc) in [
        ("update.channel", "update.channel_desc"),
        ("report.title", "report.desc"),
    ] {
        let whole = format!("{}\n{}", t!(title), t!(desc));
        assert!(texts.contains(&&*whole), "{whole:?} isn't in {texts:?}");
    }
    let auto = t!("update.auto");
    assert!(texts.iter().any(|x| x.lines().next() == Some(&*auto)));
    assert!(texts.contains(&&*t!("report.what")), "{texts:?}");
    assert!(texts.contains(&report), "{texts:?}");
}

/// The switches of the View options flyout and the key beside one are text a reader reaches, like
/// a settings row's (#2507).
#[gpui::test]
fn the_view_options_are_text_a_reader_reaches(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    click_drawn(cx, "view-options");
    let t = tree(cx);
    let texts = texts(&t);
    let switches: Vec<&str> = nodes(&t)
        .filter(|n| role(n) == "Switch")
        .map(label)
        .collect();
    assert!(!switches.is_empty(), "the flyout is open");
    for switch in switches {
        assert!(
            texts.iter().any(|x| x.lines().next() == Some(switch)),
            "{switch} isn't in {texts:?}"
        );
    }
    let key = cx
        .update(|_, cx| crate::commands::key_now("toggle_hidden", cx))
        .expect("it has a key");
    assert!(texts.contains(&key.as_str()), "{key} isn't in {texts:?}");
}

/// The keys under the search panel's scopes, and what the chosen one does, are text a reader
/// reaches (#2507).
#[gpui::test]
fn the_search_panel_is_text_a_reader_reaches(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.dispatch_action(FocusFilter);
    cx.simulate_keystrokes("alt-down");
    let t = tree(cx);
    let texts = texts(&t);
    for id in ["focus_filter", "focus_search", "focus_computer_search"] {
        let key = cx
            .update(|_, cx| crate::commands::key_now(id, cx))
            .expect("it has a key");
        assert!(texts.contains(&key.as_str()), "{key} isn't in {texts:?}");
    }
    assert!(texts.contains(&&*t!("scope.here_hint")), "{texts:?}");
}

/// From the pane row, the keyboard goes to `name` (Right from the first button).
fn row_to(cx: &mut VisualTestContext, name: &str) {
    for _ in 0..3 {
        cx.simulate_keystrokes("f6");
        tree(cx);
    }
    let mut path = Vec::new();
    while focused(&tree(cx)).1 != name {
        assert!(path.len() < 30, "no {name} button: {path:?}");
        cx.simulate_keystrokes("right");
        path.push(focused(&tree(cx)));
    }
}

/// The focused choice of an open flyout: its role, name and whether it is checked.
fn choice(cx: &mut VisualTestContext) -> (String, String, String) {
    let t = tree(cx);
    let (role_is, name) = focused(&t);
    let node = nodes(&t)
        .find(|n| role(n) == role_is && label(n) == name)
        .expect("the focused choice");
    let toggled = node["aria"]["toggled"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    (role_is, name, toggled)
}

/// The Sort flyout from the keyboard: Enter on Sort opens it with the focus on the column sorted
/// by, read as a checked radio button; the arrows go to the columns below and beside it, Enter
/// sorts by the one they are on, and Esc closes the flyout and goes back to the Sort button (#322).
#[gpui::test]
fn the_sort_flyout_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let sort = t!("view.sort").into_owned();
    row_to(cx, &sort);
    press(cx, "enter");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(
        view.update(cx, |v, _| v.sort_options.is_open()),
        "Enter opens it"
    );
    assert_eq!(
        named_as(&tree(cx), "Button", &sort)["aria"]["expanded"],
        Value::Bool(true)
    );
    let name = t!("col.name").into_owned();
    let modified = t!("col.modified").into_owned();
    assert_eq!(
        choice(cx),
        ("RadioButton".to_owned(), name, "True".to_owned()),
        "the focus is on the column sorted by"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(choice(cx).1, t!("col.type"), "Down: the one below");
    cx.simulate_keystrokes("right");
    assert_eq!(choice(cx).1, t!("col.size"), "Right: the one beside it");
    cx.simulate_keystrokes("up");
    assert_eq!(
        choice(cx),
        (
            "RadioButton".to_owned(),
            modified.clone(),
            "False".to_owned()
        ),
        "Up: straight above"
    );
    press(cx, "enter");
    assert_eq!(
        view.update(cx, |v, _| v.sort.column),
        arke_core::SortColumn::Modified,
        "Enter sorts by it"
    );
    assert_eq!(
        choice(cx),
        ("RadioButton".to_owned(), modified, "True".to_owned()),
        "the flyout stays, the focus too"
    );
    cx.simulate_keystrokes("end");
    assert_eq!(choice(cx).1, t!("sort.subfolders"), "End: the last");
    cx.simulate_keystrokes("escape");
    assert!(
        !view.update(cx, |v, _| v.sort_options.is_open()),
        "Esc closes it"
    );
    assert_eq!(
        focused(&tree(cx)),
        ("Button".to_owned(), sort),
        "the focus is back on Sort"
    );
    assert_eq!(role(gpui_focused(&tree(cx))), "Toolbar", "in the pane row");
}

/// What a screen reader reads as focused, whole: its role, name, value, state and whether it is
/// open.
fn focused_node(cx: &mut VisualTestContext) -> Value {
    let t = tree(cx);
    let key = t["active_descendant_focus"]
        .as_str()
        .or_else(|| t["gpui_focus"].as_str())
        .expect("something has the focus")
        .to_owned();
    t["nodes"][key].clone()
}

/// The focused node's role, name and value or check state, for comparing.
fn read_focused(cx: &mut VisualTestContext) -> (String, String, String) {
    let node = focused_node(cx);
    let aria = &node["aria"];
    let said = aria["value"]
        .as_str()
        .or_else(|| aria["toggled"].as_str())
        .unwrap_or_default();
    (
        role(&node).to_owned(),
        label(&node).to_owned(),
        said.to_owned(),
    )
}

/// The Sort flyout's rows from the keyboard (#322): Ascending and Descending are one row above the
/// columns, Up comes to the one in use and Left and Right go between them; so are the groupings
/// and where folders go. "Other" is read as opening something; Right (or Enter) opens its submenu,
/// a pick there leaves it open, and Esc or Left go back to it, read as the column picked by then. Space
/// checks the box for subfolders. Esc again closes the flyout and goes back to the Sort button.
#[gpui::test]
fn the_sort_flyouts_rows_and_submenu_work_from_the_keyboard(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let sort = t!("view.sort").into_owned();
    row_to(cx, &sort);
    press(cx, "enter");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let columns = view.update(cx, |v, _| v.sort_columns().len());
    let radio = |name: &str, on: bool| {
        let on = if on { "True" } else { "False" };
        ("RadioButton".to_owned(), name.to_owned(), on.to_owned())
    };
    let ascending = t!("settings.ascending").into_owned();
    let descending = t!("settings.descending").into_owned();
    cx.simulate_keystrokes("up");
    assert_eq!(read_focused(cx), radio(&ascending, true), "the one in use");
    cx.simulate_keystrokes("right");
    assert_eq!(
        read_focused(cx),
        radio(&descending, false),
        "Right: beside it"
    );
    press(cx, "space");
    assert!(!view.update(cx, |v, _| v.sort.ascending), "Space picks it");

    let none = t!("menu.group_none").into_owned();
    for _ in 0..columns.div_ceil(2) {
        cx.simulate_keystrokes("down");
    }
    assert_eq!(read_focused(cx).1, t!("preview.duration"), "the last row");
    cx.simulate_keystrokes("down");
    assert_eq!(read_focused(cx), radio(&none, true), "Down: the next row");
    cx.simulate_keystrokes("right right");
    let other = t!("menu.group_other").into_owned();
    assert_eq!(read_focused(cx), radio(&other, false));
    assert_eq!(focused_node(cx)["aria"]["expanded"], Value::Bool(false));
    cx.simulate_keystrokes("right");
    let name = t!("col.name").into_owned();
    assert_eq!(read_focused(cx), radio(&name, false), "into the submenu");
    assert_eq!(
        named_as(&tree(cx), "RadioButton", &other)["aria"]["expanded"],
        Value::Bool(true),
        "read as open"
    );
    cx.simulate_keystrokes("right");
    let modified = t!("col.modified").into_owned();
    press(cx, "enter");
    let grouping = view.update(cx, |v, _| v.group_choice());
    assert!(grouping.on && grouping.by == Some(arke_core::SortColumn::Modified));
    assert_eq!(
        read_focused(cx),
        radio(&modified, true),
        "the submenu stays"
    );
    cx.simulate_keystrokes("end");
    assert_eq!(read_focused(cx).1, t!("menu.folders_own_group"));
    cx.simulate_keystrokes("escape");
    assert!(
        view.update(cx, |v, _| v.sort_options.is_open()),
        "Esc: one level"
    );
    assert_eq!(read_focused(cx), radio(&modified, true), "back on it");
    assert_eq!(focused_node(cx)["aria"]["expanded"], Value::Bool(false));
    press(cx, "enter");
    assert_eq!(
        read_focused(cx),
        radio(&modified, true),
        "Enter opens it too, on the column in use"
    );
    cx.simulate_keystrokes("left");
    assert_eq!(read_focused(cx).1, name, "Left: the column beside it");
    cx.simulate_keystrokes("left");
    assert_eq!(
        focused_node(cx)["aria"]["expanded"],
        Value::Bool(false),
        "Left again: back"
    );

    cx.simulate_keystrokes("down");
    let follow = t!("sort.folders_follow").into_owned();
    assert_eq!(read_focused(cx), radio(&follow, true), "where folders go");
    cx.simulate_keystrokes("down");
    let subfolders = t!("sort.subfolders").into_owned();
    let check = |on: &str| ("CheckBox".to_owned(), subfolders.clone(), on.to_owned());
    assert_eq!(read_focused(cx), check("False"));
    press(cx, "space");
    assert_eq!(read_focused(cx), check("True"));
    assert_eq!(
        view.update(cx, |v, cx| v.for_subfolders(cx)),
        Some(true),
        "Space checks it"
    );
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.sort_options.is_open()));
    assert_eq!(focused(&tree(cx)), ("Button".to_owned(), sort));
}

/// In a window too low for it, the Sort flyout and its submenus stay inside the window and
/// scroll: what the keyboard goes to is scrolled into view.
#[gpui::test]
fn the_sort_flyout_scrolls_in_a_low_window(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(360.)));
    row_to(cx, &t!("view.sort"));
    press(cx, "enter");
    let mut outside = Vec::new();
    let mut check = |cx: &mut VisualTestContext, id: &'static str| {
        tree(cx);
        let height = cx.update(|window, _| window.viewport_size().height);
        let at = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} should be drawn"));
        if at.top() < gpui::px(-0.5) || at.bottom() > height + gpui::px(0.5) {
            outside.push(format!("{id} {at:?} in {height:?}"));
        }
    };
    check(cx, "sort-flyout");
    cx.simulate_keystrokes("end");
    check(cx, "for-subfolders");
    // Where folders go, the groupings on the one in use, then "Other" and into its submenu.
    cx.simulate_keystrokes("up up right right right");
    check(cx, "sort-submenu");
    cx.simulate_keystrokes("end");
    check(cx, "folders-own-group");
    cx.simulate_keystrokes("home");
    check(cx, "group-by-name");
    assert!(outside.is_empty(), "\n{}", outside.join("\n"));
}

/// Tab at the last choice of the View options flyout goes round to the first, and Shift+Tab at
/// the first to the last, instead of stopping at the ends (#795).
#[gpui::test]
fn tab_goes_round_the_view_options_flyout(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    row_to(cx, &t!("view.options"));
    press(cx, "space");
    let first = choice(cx);
    cx.simulate_keystrokes("end");
    let last = choice(cx);
    assert_ne!(first.1, last.1);
    cx.simulate_keystrokes("tab");
    assert_eq!(choice(cx), first, "Tab at the last goes to the first");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(choice(cx), last, "Shift+Tab at the first goes to the last");
    cx.simulate_keystrokes("escape");
}

/// The View options flyout from the keyboard: Space opens it on the current layout; Down past List
/// and Enter pick Icons; the slider's Right makes the icons bigger; Space flips a switch; Esc goes
/// back to the button. Opened with the mouse, it leaves the focus in the list (#322).
#[gpui::test]
fn the_view_options_flyout_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let options = t!("view.options").into_owned();
    row_to(cx, &options);
    press(cx, "space");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(
        view.update(cx, |v, _| v.view_options.is_open()),
        "Space opens it"
    );
    assert_eq!(
        choice(cx),
        (
            "RadioButton".to_owned(),
            t!("menu.view_details").into_owned(),
            "True".to_owned()
        ),
        "the focus is on the current layout"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        choice(cx),
        (
            "RadioButton".to_owned(),
            t!("view.list").into_owned(),
            "False".to_owned()
        ),
        "List comes next"
    );
    cx.simulate_keystrokes("down");
    press(cx, "enter");
    assert_eq!(
        view.update(cx, |v, _| v.view_mode),
        crate::explorer::ViewMode::Icons,
        "Icons picked"
    );
    assert_eq!(
        choice(cx),
        (
            "RadioButton".to_owned(),
            t!("view.icons").into_owned(),
            "True".to_owned()
        )
    );
    // Past Columns and Photos to the slider.
    cx.simulate_keystrokes("down down down");
    assert_eq!(
        focused(&tree(cx)),
        ("Slider".to_owned(), t!("view.icon_size").into_owned())
    );
    let before = view.update(cx, |v, _| v.icons.size);
    cx.simulate_keystrokes("right");
    assert!(
        view.update(cx, |v, _| v.icons.size) > before,
        "Right makes them bigger"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        focused(&tree(cx)),
        ("Switch".to_owned(), t!("settings.group_rows").into_owned())
    );
    // Grouping is the folder's own (#478): the setting stays the default.
    let setting = settings_now(cx).group_rows;
    let grouped = view.update(cx, |v, _| v.group_choice().on);
    press(cx, "space");
    assert_eq!(
        view.update(cx, |v, _| v.group_choice().on),
        !grouped,
        "Space flips it"
    );
    assert_eq!(settings_now(cx).group_rows, setting);
    cx.simulate_keystrokes("escape");
    assert!(
        !view.update(cx, |v, _| v.view_options.is_open()),
        "Esc closes it"
    );
    assert_eq!(
        focused(&tree(cx)),
        ("Button".to_owned(), options.clone()),
        "the focus is back on View options"
    );

    // With the mouse the list keeps the keyboard.
    view.update_in(cx, |v, window, cx| {
        let list = gpui::Focusable::focus_handle(v, cx);
        window.focus(&list, cx);
    });
    let bounds = cx
        .debug_bounds("view-options")
        .expect("the button is drawn");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    let t = tree(cx);
    assert!(view.update(cx, |v, _| v.view_options.is_open()));
    assert_ne!(
        role(gpui_focused(&t)),
        "Dialog",
        "a click doesn't take the keyboard"
    );
    let region = super::sidebar_keys::keyboard_region(cx);
    assert_eq!(region, "list", "it stays in the list");
}

/// The favorites on Home are `C:\w`, Home is shown and the keyboard is on its first card.
fn home_on_the_first_card(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.favorites = Some(vec![PathBuf::from(r"C:\w")]), cx);
        });
    });
    open_home(cx, false);
    cx.simulate_keystrokes("home");
    assert_eq!(focused(&tree(cx)), ("Button".to_owned(), "w".to_owned()));
}

/// The labels of the open tab, sidebar or Home menu.
fn ws_menu(cx: &mut VisualTestContext) -> Option<Vec<String>> {
    super::side_menus::labels(cx)
}

/// A card's menu on Home (Shift+F10) takes the keyboard: a screen reader is in a menu, the
/// arrows walk its rows round the ends and read each as focused, Esc closes it and gives the
/// keys back to the card, and Enter runs a row (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_home_menu_takes_the_keyboard_and_gives_it_back(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    home_on_the_first_card(cx);

    cx.simulate_keystrokes("shift-f10");
    let labels = ws_menu(cx).expect("the card's menu is open");
    assert!(labels.len() > 2, "{labels:?}");
    let t = tree(cx);
    let menu = gpui_focused(&t);
    assert_eq!(role(menu), "Menu", "the menu has the keys");
    assert!(!label(menu).is_empty(), "and a name");
    let items: Vec<&str> = nodes(&t)
        .filter(|n| role(n) == "MenuItem")
        .map(label)
        .collect();
    for row in &labels {
        assert!(items.contains(&row.as_str()), "{row} is told: {items:?}");
    }

    let item = |cx: &mut VisualTestContext| focused(&tree(cx));
    let row = |ix: usize| ("MenuItem".to_owned(), labels[ix].clone());
    let last = labels.len() - 1;
    cx.simulate_keystrokes("down");
    assert_eq!(item(cx), row(0));
    cx.simulate_keystrokes("down");
    assert_eq!(item(cx), row(1));
    cx.simulate_keystrokes("end");
    assert_eq!(item(cx), row(last));
    cx.simulate_keystrokes("down");
    assert_eq!(item(cx), row(0), "round the end");
    cx.simulate_keystrokes("up");
    assert_eq!(item(cx), row(last), "and back");
    cx.simulate_keystrokes("home");
    assert_eq!(item(cx), row(0));
    // No submenus: Left and Right stay in the menu.
    cx.simulate_keystrokes("right left");
    assert_eq!(item(cx), row(0));

    cx.simulate_keystrokes("escape");
    assert_eq!(ws_menu(cx), None, "Esc closes it");
    assert_eq!(
        focused(&tree(cx)),
        ("Button".to_owned(), "w".to_owned()),
        "the keys are back on the card"
    );

    // Enter runs the row: the first is "Open in new tab".
    assert_eq!(labels[0], t!("sidebar.open_in_new_tab"));
    let tabs = ws.update(cx, |ws, _| ws.tab_views().count());
    cx.simulate_keystrokes("shift-f10");
    // Drawn once, which gives it the keys.
    tree(cx);
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(ws_menu(cx), None, "Enter closes it");
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), tabs + 1);
}

/// Ctrl, Shift or Alt pressed on its own leaves Home's menu open, as the file list's menu does:
/// a screen reader user presses Ctrl to quiet the speech (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_modifier_on_its_own_leaves_the_home_menu_open(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    home_on_the_first_card(cx);
    cx.simulate_keystrokes("shift-f10");
    tree(cx);
    cx.simulate_keystrokes("down");
    let row = focused(&tree(cx));
    assert_eq!(row.0, "MenuItem", "{row:?}");
    for (key, mods) in [
        ("control", gpui::Modifiers::control()),
        ("shift", gpui::Modifiers::shift()),
        ("alt", gpui::Modifiers::alt()),
    ] {
        cx.simulate_modifiers_change(mods);
        cx.simulate_modifiers_change(gpui::Modifiers::none());
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert!(ws_menu(cx).is_some(), "{key} closed the menu");
    }
    assert_eq!(focused(&tree(cx)), row, "on the same row");
    cx.simulate_keystrokes("escape");
    assert_eq!(ws_menu(cx), None, "Esc still closes it");
}

/// Rename in a favorite's menu on Home, and F2 on its card, open the rename box with the sidebar
/// collapsed too: the full sidebar opens over the content for it and goes again once the name is
/// in (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_favorite_on_home_is_renamed_with_the_sidebar_collapsed(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    home_on_the_first_card(cx);
    cx.simulate_keystrokes("ctrl-b");
    let rename = t!("menu.rename").into_owned();
    cx.simulate_keystrokes("shift-f10");
    let labels = ws_menu(cx).expect("the card's menu is open");
    let row = labels
        .iter()
        .position(|l| *l == rename)
        .expect("Rename is in the menu");
    cx.simulate_keystrokes("home");
    for _ in 0..row {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        focused(&tree(cx)),
        ("TextInput".to_owned(), rename.clone()),
        "the rename box has the keys"
    );
    cx.simulate_input("work");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let name = cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .favorite_name(Path::new(r"C:\w"))
            .map(str::to_owned)
    });
    assert_eq!(name.as_deref(), Some("work"));
    let t = tree(cx);
    assert!(
        !nodes(&t).any(|n| role(n) == "TextInput" && label(n) == rename),
        "the box went"
    );
    assert_ne!(role(gpui_focused(&t)), "", "the keyboard is somewhere");

    // F2 on the card: the same box.
    cx.simulate_keystrokes("home f2");
    cx.run_until_parked();
    assert_eq!(focused(&tree(cx)), ("TextInput".to_owned(), rename.clone()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // With Favorites folded to its heading too (wmhn, 12-05): the box shows all the same, and
    // the section stays folded after.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.toggle_collapsed(crate::settings::SidebarSection::Favorites),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("home f2");
    cx.run_until_parked();
    assert_eq!(
        focused(&tree(cx)),
        ("TextInput".to_owned(), rename),
        "folded Favorites"
    );
    cx.simulate_input("songs");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let (name, folded) = cx.update(|_, cx| {
        let st = &crate::settings::SettingsStore::global(cx).read(cx).settings;
        (
            st.favorite_name(Path::new(r"C:\w")).map(str::to_owned),
            st.is_collapsed(crate::settings::SidebarSection::Favorites),
        )
    });
    assert_eq!(name.as_deref(), Some("songs"));
    assert!(folded, "still folded");
}

/// Every menu the keyboard opens stays open, on the same row, when Ctrl, Shift or Alt is pressed
/// and let go on its own (a screen reader user quiets the speech with Ctrl), and Esc still
/// closes it: the file list's, a tab's, a sidebar row's and a text box's (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_menu_stays_open_when_a_modifier_is_tapped(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let in_menu = |cx: &mut VisualTestContext| {
        let at = focused(&tree(cx));
        assert!(
            matches!(at.0.as_str(), "Menu" | "MenuItem"),
            "a menu has the keys: {at:?}"
        );
        at
    };
    let taps = |cx: &mut VisualTestContext, which: &str| {
        cx.simulate_keystrokes("down");
        let row = in_menu(cx);
        for (key, mods) in [
            ("control", gpui::Modifiers::control()),
            ("shift", gpui::Modifiers::shift()),
            ("alt", gpui::Modifiers::alt()),
        ] {
            cx.simulate_modifiers_change(mods);
            cx.simulate_modifiers_change(gpui::Modifiers::none());
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            assert_eq!(focused(&tree(cx)), row, "{which}: {key} on its own");
        }
        cx.simulate_keystrokes("escape");
        let after = focused(&tree(cx));
        assert!(
            !matches!(after.0.as_str(), "Menu" | "MenuItem"),
            "{which}: Esc closes it, {after:?}"
        );
    };

    // The file list's.
    cx.simulate_keystrokes("down shift-f10");
    in_menu(cx);
    taps(cx, "file list");

    // A tab's.
    super::side_menus::open_tab_menu(cx, 0);
    in_menu(cx);
    taps(cx, "tab");

    // A sidebar row's.
    let stop = |cx: &mut VisualTestContext| {
        tree(cx);
        super::sidebar_keys::keyboard_stop(cx)
    };
    while stop(cx) != "sidebar" {
        cx.simulate_keystrokes("tab");
    }
    cx.simulate_keystrokes("shift-f10");
    in_menu(cx);
    taps(cx, "sidebar row");

    // A text box's (the path bar).
    cx.simulate_keystrokes("ctrl-l shift-f10");
    in_menu(cx);
    taps(cx, "path bar");
}

/// #1842: a text box's edit menu opened with the mouse (a screen reader's click too) is read as
/// focused on its first usable row, as the keyboard's is, so the arrows and Enter work from there.
/// Esc closes it and the box has the keys again.
#[gpui::test]
fn a_text_box_edit_menu_opened_with_the_mouse_is_read_as_focused(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    cx.simulate_keystrokes("ctrl-l");
    tree(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let input = view.update(cx, |v, _| v.path_input_for_test());
    let at = input
        .read_with(cx, |input, _| input.point_at(1))
        .expect("the path box is drawn");
    cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(input.read_with(cx, |i, _| i.menu_rows().is_some()));
    let first = focused(&tree(cx));
    assert_eq!(
        first.0, "MenuItem",
        "a row of the edit menu is focused: {first:?}"
    );
    // Each row is read with its keys (#1842).
    let keys = |cx: &mut VisualTestContext| focused_node(cx)["aria"]["keyboard_shortcut"].clone();
    let first_keys = keys(cx);
    assert!(first_keys.is_string(), "{first_keys}");
    cx.simulate_keystrokes("down");
    let next = focused(&tree(cx));
    assert_eq!(next.0, "MenuItem", "{next:?}");
    let next_keys = keys(cx);
    assert!(
        next_keys.is_string() && next_keys != first_keys,
        "{next_keys}"
    );
    cx.simulate_keystrokes("escape");
    assert!(input.read_with(cx, |i, _| i.menu_rows().is_none()));
    assert_eq!(
        focused(&tree(cx)).0,
        "TextInput",
        "the box has the keys back"
    );
}

/// Ctrl+B with the keyboard in the sidebar: the keyboard goes to the folder, not nowhere (#795).
#[gpui::test]
fn collapsing_the_sidebar_gives_the_keyboard_to_the_folder(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let stop = |cx: &mut VisualTestContext| {
        tree(cx);
        super::sidebar_keys::keyboard_stop(cx)
    };
    assert_eq!(stop(cx), "list0");
    cx.simulate_keystrokes("tab");
    assert_eq!(stop(cx), "sidebar");
    cx.simulate_keystrokes("ctrl-b");
    assert_eq!(stop(cx), "list0");
}

/// Shift with the menu key opens the card's menu, as Shift+F10 does (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_and_the_menu_key_open_the_home_menu(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    home_on_the_first_card(cx);
    cx.simulate_keystrokes("shift-menu");
    assert!(ws_menu(cx).is_some());
    assert_eq!(role(gpui_focused(&tree(cx))), "Menu");
}

/// A tab's menu opened with the mouse takes the keyboard too, and a click outside it gives the
/// keys back to where they were (#795).
#[gpui::test]
fn a_clicked_tab_menu_gives_the_keys_back(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down");
    let file = focused(&tree(cx));
    assert_eq!(file.0, "ListBoxOption", "{file:?}");
    super::side_menus::open_tab_menu(cx, 0);
    assert!(ws_menu(cx).is_some(), "the tab's menu is open");
    assert_eq!(role(gpui_focused(&tree(cx))), "Menu");
    cx.simulate_keystrokes("escape");
    assert_eq!(ws_menu(cx), None);
    assert_eq!(focused(&tree(cx)), file, "back on the file");
}

/// #880: a file is read by the name the list shows, without its extension while extensions are
/// hidden.
#[gpui::test]
fn a_file_is_read_without_a_hidden_extension(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down");
    let name = |cx: &mut VisualTestContext| {
        let (_, label) = focused(&tree(cx));
        label.split(", ").next().unwrap_or_default().to_owned()
    };
    let whole = name(cx);
    let (stem, _) = whole.rsplit_once('.').expect("a name with an extension");
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.show_extensions = false, cx));
    });
    assert_eq!(name(cx), stem);
}

/// Quick look is read as what is focused while it is open, with its details (type, size) as the
/// description; the arrows still move the list and the card follows, and once it closes the file
/// under the cursor is read again (#795).
#[gpui::test]
fn quick_look_is_read_while_it_is_open(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down");
    let file = focused(&tree(cx));
    assert_eq!(file.0, "ListBoxOption", "{file:?}");

    cx.simulate_keystrokes("space");
    let t = tree(cx);
    let look = focused(&t);
    assert_eq!(
        look.0, "Application",
        "not a dialog or document, so NVDA stays in focus mode: {look:?}"
    );
    assert!(
        !look.1.is_empty() && file.1.starts_with(&look.1),
        "{look:?} for {file:?}"
    );
    let card = named_as(&t, "Application", &look.1);
    assert!(
        card["aria"]["description"]
            .as_str()
            .is_some_and(|d| !d.is_empty()),
        "its details: {card}"
    );

    cx.simulate_keystrokes("down");
    let next = focused(&tree(cx));
    assert_eq!(next.0, "Application", "{next:?}");
    assert_ne!(next.1, look.1, "the next file");

    cx.simulate_keystrokes("escape");
    let back = focused(&tree(cx));
    assert_eq!(back.0, "ListBoxOption", "{back:?}");
    assert!(back.1.starts_with(&next.1), "{back:?} after {next:?}");
}

/// What Quick Look's card tells besides its name and description: the status line under it,
/// read as it changes.
fn look_said(t: &Value) -> Option<String> {
    let (role_is, name) = focused(t);
    assert_eq!(role_is, "Application", "Quick Look has the keys");
    let card = named_as(t, "Application", &name);
    card["children"]
        .as_array()?
        .iter()
        .filter_map(|c| c.as_str())
        .map(|k| &t["nodes"][k])
        .find(|n| role(n) == "Status")
        .map(|n| label(n).to_owned())
}

/// Quick Look moved to another file with the arrows tells that file's details (type, size) as
/// well as its name, as when it opened: a screen reader read only the name (#795). Opening it
/// tells them once, as the card's description.
#[gpui::test]
fn quick_look_tells_the_details_of_the_next_file(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down space");
    let t = tree(cx);
    assert_eq!(look_said(&t), None, "opening: the description says it");

    for _ in 0..2 {
        cx.simulate_keystrokes("down");
        let t = tree(cx);
        let (_, name) = focused(&t);
        let details = named_as(&t, "Application", &name)["aria"]["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(!details.is_empty(), "{name} has its details");
        assert_eq!(look_said(&t), Some(details), "{name}: its details are told");
    }
    cx.simulate_keystrokes("escape");
}

/// Every node under `key` (itself included), by walking the tree's `children`.
fn subtree<'a>(t: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    let node = &t["nodes"][key];
    out.push(node);
    for child in node["children"].as_array().into_iter().flatten() {
        if let Some(k) = child.as_str() {
            subtree(t, k, out);
        }
    }
}

/// Nothing inside Quick Look's card is a document, dialog, scroll area or text field: those are
/// what make NVDA switch to browse mode (or move into a field) and eat Up/Down, so the arrows
/// stop changing files. The card is the one thing read as focused, an application, and the
/// arrows still change the file (#795).
#[gpui::test]
fn quick_look_exposes_nothing_that_makes_nvda_browse(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down space");
    for _ in 0..2 {
        let t = tree(cx);
        let (role_is, name) = focused(&t);
        assert_eq!(role_is, "Application", "{name:?} has the keys");
        let card = nodes(&t)
            .find(|n| role(n) == "Application" && label(n) == name)
            .expect("the card");
        let key = t["nodes"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, n)| std::ptr::eq(*n, card))
            .map(|(k, _)| k.clone())
            .expect("the card's key");
        let mut under = Vec::new();
        subtree(&t, &key, &mut under);
        let browsable: Vec<_> = under
            .iter()
            .map(|n| role(n))
            .filter(|r| {
                matches!(
                    *r,
                    "Document"
                        | "Terminal"
                        | "Dialog"
                        | "AlertDialog"
                        | "ScrollView"
                        | "TextInput"
                        | "MultilineTextInput"
                        | "Article"
                )
            })
            .collect();
        assert!(browsable.is_empty(), "{name:?} holds {browsable:?}");
        cx.simulate_keystrokes("down");
        assert_ne!(focused(&tree(cx)).1, name, "the arrow changed the file");
    }
    cx.simulate_keystrokes("escape");
}

/// The rows of the file list's menu tell their key and their access key, as a Windows menu's
/// rows do (UI Automation's AcceleratorKey and AccessKey, #795).
#[gpui::test]
fn the_context_menu_rows_tell_their_keys(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down shift-f10");
    let t = tree(cx);
    let props = named_as(&t, "MenuItem", &t!("menu.properties"));
    assert_eq!(props["aria"]["keyboard_shortcut"], "Alt+Enter", "{props}");
    assert_eq!(
        props["aria"]["access_key"].as_str(),
        Some(t!("access.props").to_uppercase().as_str()),
        "{props}"
    );
    cx.simulate_keystrokes("escape");
}

/// The access key each row of the open tab, sidebar or Home menu tells, as UI Automation's
/// AccessKey; panics on a row that tells none.
fn told_access_keys(t: &Value, labels: &[String]) -> Vec<String> {
    labels
        .iter()
        .map(|row| {
            let item = named_as(t, "MenuItem", row);
            item["aria"]["access_key"]
                .as_str()
                .unwrap_or_else(|| panic!("{row} tells no access key: {item}"))
                .to_lowercase()
        })
        .collect()
}

/// The rows of the tab strip's menu tell their access keys, one letter to a row (#795).
#[gpui::test]
fn the_tab_menu_rows_tell_their_access_keys(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    super::side_menus::open_tab_menu(cx, 0);
    let labels = ws_menu(cx).expect("the tab's menu is open");
    assert!(labels.len() > 3, "{labels:?}");
    let keys = told_access_keys(&tree(cx), &labels);
    let mut unique = keys.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), keys.len(), "{labels:?} tell {keys:?}");
    let ix = labels
        .iter()
        .position(|l| *l == t!("sidebar.duplicate_tab"))
        .expect("Duplicate tab is in it");
    assert_eq!(keys[ix], t!("access.dup_tab").to_lowercase());
    cx.simulate_keystrokes("escape");
}

/// Home's menus tell their access keys too, and the letter runs its row: the card's "Open in new
/// tab" opens a tab, and a letter nothing has does nothing (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_letter_runs_its_row_of_the_home_menu(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    home_on_the_first_card(cx);
    cx.simulate_keystrokes("shift-f10");
    let labels = ws_menu(cx).expect("the card's menu is open");
    let t = tree(cx);
    let keys = told_access_keys(&t, &labels);
    let mut unique = keys.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), keys.len(), "{labels:?} tell {keys:?}");
    let props = named_as(&t, "MenuItem", &t!("menu.properties"));
    assert_eq!(
        props["aria"]["access_key"].as_str(),
        Some(t!("access.props").to_uppercase().as_str()),
        "{props}"
    );

    // A letter no row has: the menu stays.
    let spare = ('a'..='z')
        .find(|c| !keys.contains(&c.to_string()))
        .expect("a spare letter");
    cx.simulate_keystrokes(&spare.to_string());
    assert!(
        ws_menu(cx).is_some(),
        "nothing has {spare}: {labels:?} {keys:?}"
    );

    let tabs = ws.update(cx, |ws, _| ws.tab_views().count());
    cx.simulate_keystrokes(&t!("access.open_tab").to_lowercase());
    cx.run_until_parked();
    assert_eq!(ws_menu(cx), None, "the key ran its row");
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), tabs + 1);
}

/// Quick Look's Open, Open with and Close buttons tell the keys that do the same, as UI
/// Automation's AcceleratorKey (#795).
#[gpui::test]
fn quick_look_buttons_tell_their_keys(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    cx.simulate_keystrokes("down space");
    let t = tree(cx);
    // By element id: the selection bar has an Open button too.
    let button = |id: &str| {
        let element = format!("Name(\"{id}\")");
        nodes(&t)
            .find(|n| role(n) == "Button" && n["element_id"] == element.as_str())
            .unwrap_or_else(|| panic!("no button {id:?}"))
    };
    for (id, keys) in [
        ("ql-open", "Enter"),
        ("ql-open-with", "Ctrl+Shift+Enter"),
        ("quick-look-close", "Esc"),
    ] {
        let node = button(id);
        assert_eq!(node["aria"]["keyboard_shortcut"], keys, "{id}: {node}");
    }
}

/// The window's status bar, where NVDA's "read status bar" (NVDA+End) looks: one along the
/// window's bottom edge, from its left edge (left of the sidebar), with the active pane's status
/// text; none while a page is shown (#795).
#[gpui::test]
fn the_window_has_a_status_bar_along_its_bottom(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let line = ws
        .update(cx, |ws, cx| ws.active_view().read(cx).status_line(cx))
        .expect("the pane has a status");
    let t = tree(cx);
    let bar = nodes(&t)
        .find(|n| {
            n["element_id"]
                .as_str()
                .is_some_and(|e| e.contains("\"window-status\""))
        })
        .expect("the window's status bar is in the tree");
    assert_eq!(role(bar), "Status");
    assert_eq!(label(bar), line);

    let at = cx
        .debug_bounds("window-status")
        .expect("the status bar is laid out");
    let size = cx.update(|window, _| window.viewport_size());
    assert!(at.left() < gpui::px(0.), "from the left edge: {at:?}");
    assert!(at.right() > size.width, "to the right edge: {at:?}");
    assert!(
        at.top() < size.height && at.bottom() > size.height,
        "across the bottom edge: {at:?} in {size:?}"
    );

    // It follows the selection.
    cx.simulate_keystrokes("down");
    let selected = ws
        .update(cx, |ws, cx| ws.active_view().read(cx).status_line(cx))
        .expect("the pane has a status");
    assert_ne!(selected, line);
    let t = tree(cx);
    assert!(
        nodes(&t).any(|n| role(n) == "Status" && label(n) == selected),
        "{selected}"
    );

    open_home(cx, false);
    tree(cx);
    assert!(cx.debug_bounds("window-status").is_none(), "none on Home");
}

/// Signing in to a share: the dialog has the keyboard from the start, on the user name, and a
/// screen reader is in it (#795).
#[gpui::test]
fn the_sign_in_dialog_has_the_keyboard(cx: &mut TestAppContext) {
    use crate::net_dialog::NetDialogKind;
    let (ws, cx) = window(cx);
    cx.simulate_keystrokes("down");
    assert_eq!(focused(&tree(cx)).0, "ListBoxOption");
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(
                NetDialogKind::Login {
                    share: PathBuf::from(r"\\server\share"),
                },
                None,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let t = tree(cx);
    let on = focused(&t);
    assert_eq!(on.0, "TextInput", "{on:?}");
    assert!(!on.1.is_empty(), "{on:?}");
}

/// A folder that can't be opened, with nothing to stay on: the page that says so takes the place
/// of the list and has the keyboard, on Retry (Sign in when signing in would help), a screen
/// reader in it; Tab and the arrows go round its buttons, and once the folder opens the keyboard
/// is back on the list (#795).
#[gpui::test]
fn the_page_of_a_folder_that_cant_be_opened_has_the_keyboard(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("w")]);
    fs.insert_dir(r"C:\w", Vec::new());
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), shell, r"C:\w\gone");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "the failure", |v| v.failed.is_some());
    cx.simulate_a11y_activation();
    let retry = t!("toast.retry").into_owned();
    let (up, edit) = cx.update(|_, cx| {
        (
            crate::commands::with_key(t!("nav.up"), "go_up", cx),
            crate::commands::with_key(t!("list.failed_edit"), "focus_path_bar", cx),
        )
    });
    assert_eq!(focused(&tree(cx)), ("Button".to_owned(), retry.clone()));
    cx.simulate_keystrokes("tab");
    assert_eq!(focused(&tree(cx)), ("Button".to_owned(), up.clone()));
    cx.simulate_keystrokes("right");
    assert_eq!(focused(&tree(cx)), ("Button".to_owned(), edit));
    cx.simulate_keystrokes("tab");
    assert_eq!(
        focused(&tree(cx)),
        ("Button".to_owned(), retry.clone()),
        "round"
    );
    cx.simulate_keystrokes("shift-tab left");
    assert_eq!(focused(&tree(cx)), ("Button".to_owned(), up));
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(focused(&tree(cx)), ("Button".to_owned(), retry));

    // Retry once the folder is there: it opens and the list has the keyboard.
    fs.insert_dir(r"C:\w", vec![dir("gone")]);
    fs.insert_dir(r"C:\w\gone", vec![file("a.txt", 1)]);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "load", loaded(r"C:\w\gone"));
    cx.run_until_parked();
    let on = focused(&tree(cx));
    assert!(
        view.read_with(cx, |v, _| v.failed.is_none()),
        "the page is gone"
    );
    assert!(
        ["ListBox", "ListBoxOption"].contains(&on.0.as_str()),
        "back on the list: {on:?}"
    );
}
