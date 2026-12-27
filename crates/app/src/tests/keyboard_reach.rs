// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Keyboard reach (#795): every dialog, menu, list and page is listed in [`SURFACES`], and each
//! kind is held to the same rules, the ones a screen reader user depends on:
//!
//! - a dialog or menu takes the keyboard when it opens: the focus is inside it;
//! - Tab and Shift+Tab reach every control of a dialog and stay in it (an item of a list, a
//!   toolbar or a group of choices is reached with the arrows once Tab is on its container);
//! - Enter and Space press a focused button as a click does, and the press is heard: the focus
//!   moves, the button's own state changes, something opens or closes, or a message is read out
//!   ([`Heard`]). A change elsewhere in the dialog is silent;
//! - a list opens its item's menu with the menu key and with Shift+F10, and Enter does something
//!   with the item;
//! - a menu's arrows reach every item, and Esc gives the keyboard back;
//! - F6 goes round a page's areas and comes back, and Tab never gets stuck.
//!
//! A test checking only that a control is in the accessibility tree misses what a keyboard can't
//! reach or press: a screen reader acts through the keyboard focus. [`every_surface_is_listed`]
//! fails when a new dialog, menu or list appears in the code without being listed here.

use std::collections::BTreeSet;

use super::screen::{self, Node, Screen};
use super::*;

/// Roles a person presses: Enter and Space must do what a click does.
const PRESSED: &[&str] = &[
    "Button",
    "CheckBox",
    "Link",
    "MenuItem",
    "MenuItemCheckBox",
    "MenuItemRadio",
    "RadioButton",
    "Switch",
    "Tab",
];

/// Roles a person moves to with the keyboard and uses.
const CONTROLS: &[&str] = &[
    "Button",
    "CheckBox",
    "ComboBox",
    "Link",
    "RadioButton",
    "Slider",
    "Switch",
    "Tab",
    "TextInput",
];

/// Roles whose items are one Tab stop, moved between with the arrows.
const COMPOSITE: &[&str] = &[
    "Grid",
    "ListBox",
    "List",
    "Menu",
    "RadioGroup",
    "TabList",
    "Toolbar",
    "Tree",
];

/// Presses and releases `key`: GPUI presses a focused control on the release of Space or Enter.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    super::dialog_keys::release(cx, key);
}

fn disabled(node: &Node<'_>) -> bool {
    node.json()["aria"]["disabled"].as_bool() == Some(true)
}

/// "Role label" of a node, for messages.
fn desc(node: &Node<'_>) -> String {
    format!("{} {:?} ({})", node.role(), node.label(), node.source())
}

/// The window as a screen reader is given it, without what says where the focus is: two
/// readings differ only when something other than the focus changed.
fn signature(cx: &mut VisualTestContext) -> String {
    let mut json = Screen::read(cx).json().clone();
    if let Some(map) = json.as_object_mut() {
        map.remove("gpui_focus");
        map.remove("active_descendant_focus");
    }
    json.to_string()
}

/// What a screen reader speaks of by itself. A press that leaves all of it as it was is silent,
/// whatever else it changed on screen.
#[derive(Debug, PartialEq)]
struct Heard {
    /// The focused element and what is read of it: its name, its value and its states.
    focus: Option<(accesskit::NodeId, String)>,
    /// The dialogs and menus open.
    open: BTreeSet<accesskit::NodeId>,
    /// The messages read out as they appear or change.
    said: BTreeSet<(accesskit::NodeId, String)>,
    windows: usize,
}

impl Heard {
    fn now(cx: &mut VisualTestContext) -> Self {
        let screen = Screen::read(cx);
        let focus = screen.focused().map(|n| {
            let read = [
                "label",
                "value",
                "numeric_value",
                "toggled",
                "selected",
                "expanded",
                "disabled",
            ]
            .map(|fact| n.json()["aria"][fact].to_string());
            (n.id(), read.join(" "))
        });
        let open = screen
            .nodes()
            .filter(|n| {
                matches!(
                    n.role(),
                    "Dialog" | "AlertDialog" | "Application" | "Menu" | "ListBox"
                )
            })
            .map(|n| n.id())
            .collect();
        let said = screen
            .nodes()
            .filter(|n| matches!(n.role(), "Status" | "Alert"))
            // The status bar, read only when asked for.
            .filter(|n| {
                !["status-row", "status-row-a11y", "window-status"]
                    .iter()
                    .any(|id| n.made_as(id))
            })
            .map(|n| (n.id(), n.label().to_owned()))
            .collect();
        drop(screen);
        Self {
            focus,
            open,
            said,
            windows: cx.cx.update(|cx| cx.windows().len()),
        }
    }

    /// Whether going from `self` to `now` is heard: a message that only goes away isn't.
    fn changed(&self, now: &Self) -> bool {
        self.focus != now.focus
            || self.open != now.open
            || self.windows != now.windows
            || now.said.difference(&self.said).next().is_some()
    }
}

/// What pressing a button did.
#[derive(Debug, PartialEq, Eq)]
enum Pressed {
    Nothing,
    /// Something changed that a screen reader doesn't speak of.
    Silent,
    Heard,
}

/// The open dialog: the one holding the focus, else the last one in the tree.
fn dialog_root(screen: &Screen) -> Option<Node<'_>> {
    let dialogs: Vec<Node<'_>> = screen
        .nodes()
        // Quick Look's card is an application, which keeps NVDA out of browse mode.
        .filter(|n| matches!(n.role(), "Dialog" | "AlertDialog" | "Application"))
        .collect();
    let focus = screen.focused().map(|f| f.id());
    dialogs
        .iter()
        .copied()
        .find(|d| focus.is_some_and(|f| d.descendants().iter().any(|n| n.id() == f)))
        .or_else(|| dialogs.last().copied())
}

fn menu_root(screen: &Screen) -> Option<Node<'_>> {
    screen.with_role("Menu").find(|m| {
        m.descendants()
            .iter()
            .any(|n| n.role().starts_with("MenuItem"))
    })
}

/// The ids of `root` and everything under it.
fn ids(root: &Node<'_>) -> BTreeSet<accesskit::NodeId> {
    std::iter::once(root.id())
        .chain(root.descendants().iter().map(Node::id))
        .collect()
}

/// The controls of `root` a keyboard must reach: each with the composite it is in, if any.
fn controls_of<'a>(root: &Node<'a>) -> Vec<(Node<'a>, Option<accesskit::NodeId>)> {
    fn walk<'a>(
        node: Node<'a>,
        within: Option<accesskit::NodeId>,
        out: &mut Vec<(Node<'a>, Option<accesskit::NodeId>)>,
    ) {
        for child in node.children() {
            if disabled(&child) {
                continue;
            }
            if CONTROLS.contains(&child.role()) {
                out.push((child, within));
            }
            let inner = if COMPOSITE.contains(&child.role()) {
                within.or_else(|| Some(child.id()))
            } else {
                within
            };
            walk(child, inner, out);
        }
    }
    let mut out = Vec::new();
    walk(*root, None, &mut out);
    out
}

/// The focused node's id and its description.
fn focus_now(cx: &mut VisualTestContext) -> Option<(accesskit::NodeId, String)> {
    let screen = Screen::read(cx);
    screen.focused().map(|n| (n.id(), desc(&n)))
}

/// The keyboard focus as GPUI has it (not the active item under it).
fn gpui_focus(screen: &Screen) -> Option<accesskit::NodeId> {
    let key = screen.json()["gpui_focus"].as_str()?;
    let id = screen.json()["nodes"][key]["accesskit_id"].as_str()?;
    id.parse().ok().map(accesskit::NodeId)
}

/// How a surface is opened, from the shared window.
type Open = fn(&Entity<Workspace>, &mut VisualTestContext);

/// What kind of surface it is: the rules it is held to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Takes the keyboard; Tab stays in it and reaches its controls; Enter and Space press them.
    Dialog,
    /// Takes the keyboard; the arrows reach its items; Esc gives the keyboard back.
    Menu,
    /// Its item opens a menu with the menu key and Shift+F10; Enter does something with it.
    List,
    /// F6 goes round its areas and back; Tab never gets stuck.
    Page,
    /// Over the window with its keys left below it on purpose (Quick Look, which follows the
    /// list's cursor): a screen reader is in it while it is open; Esc closes it. Its buttons are
    /// keys of their own, the ones its bottom bar shows.
    Overlay,
    /// Results under a search box that keeps the keys: Down moves through them and a screen
    /// reader reads the one it is on; Enter goes there.
    Results,
}

/// A surface of Arke's window.
struct Surface {
    name: &'static str,
    kind: Kind,
    open: Open,
    /// What in the code makes it ([`every_surface_is_listed`]).
    sources: &'static [&'static str],
}

/// The window every surface opens from: `C:\w` with a folder and two files (a third `a.txt` in
/// the folder, for a name conflict), a drive in the sidebar, a bin with one item, 1200 by 900,
/// a screen reader connected.
fn fixture(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("w")]);
    fs.insert_dir(
        r"C:\w",
        vec![dir("sub"), file("a.txt", 5), file("b.txt", 1)],
    );
    fs.insert_dir(r"C:\w\sub", vec![file("a.txt", 4)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(crate::shell::Place {
        label: "Local Disk (C:)".to_owned(),
        path: PathBuf::from(r"C:\"),
        kind: crate::shell::PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    *shell.recycled.lock() = vec![crate::shell::RecycledItem {
        now: r"C:\$Recycle.Bin\S-1\$Rold.txt".to_owned(),
        name: "old.txt".to_owned(),
        from: PathBuf::from(r"C:\w"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1000)),
        size: 1,
        is_dir: false,
    }];
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
    (ws, cx)
}

fn view_of(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Explorer> {
    ws.update(cx, |ws, _| ws.active_view().clone())
}

/// Puts the keyboard in the file list, on `a.txt`.
fn on_a_file(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let view = view_of(ws, cx);
    view.update_in(cx, |v, window, cx| {
        let list = gpui::Focusable::focus_handle(v, cx);
        window.focus(&list, cx);
    });
    cx.simulate_keystrokes("home down");
    cx.run_until_parked();
}

/// The keyboard on the pane row's button named `name` (F6 from the list, then the arrows).
fn row_to(ws: &Entity<Workspace>, cx: &mut VisualTestContext, name: &str) {
    on_a_file(ws, cx);
    to_bar_button(cx, name);
}

/// From the list, a folder's or the Recycle Bin's: the keyboard on the button named `name` of the
/// row of buttons above it.
pub(super) fn to_bar_button(cx: &mut VisualTestContext, name: &str) {
    // F6 until the row, however many areas come before it (no sidebar tree when it is
    // collapsed).
    for _ in 0..6 {
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
        if super::sidebar_keys::keyboard_stop(cx).starts_with("toolbar:") {
            break;
        }
    }
    for _ in 0..30 {
        if Screen::read(cx)
            .focused()
            .is_some_and(|n| n.label() == name)
        {
            return;
        }
        cx.simulate_keystrokes("right");
    }
    panic!("the row has no {name} button");
}

fn open_recycle_page(_: &Entity<Workspace>, cx: &mut VisualTestContext) {
    super::recycle_bin::read_bin(cx);
    open_recycle(cx);
    wait_screen(cx, "the bin's item", |cx| {
        !super::recycle_bin::bin_rows(cx).is_empty()
    });
}

/// Every surface, by what makes it.
const SURFACES: &[Surface] = &[
    // Dialogs.
    Surface {
        name: "permanent delete",
        kind: Kind::Dialog,
        open: |ws, cx| {
            on_a_file(ws, cx);
            cx.simulate_keystrokes("shift-delete");
        },
        sources: &["dialog:confirm"],
    },
    Surface {
        name: "name conflict",
        kind: Kind::Dialog,
        open: |ws, cx| {
            let view = view_of(ws, cx);
            view.update(cx, |v, cx| {
                v.run_transfer(
                    vec![PathBuf::from(r"C:\w\sub\a.txt")],
                    PathBuf::from(r"C:\w"),
                    false,
                    cx,
                );
            });
            wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
        },
        sources: &["dialog:conflict-dialog"],
    },
    Surface {
        name: "network drive",
        kind: Kind::Dialog,
        open: |ws, cx| {
            cx.update(|window, cx| {
                ws.update(cx, |ws, cx| {
                    ws.open_net_dialog(
                        crate::net_dialog::NetDialogKind::Map { letters: vec!['Z'] },
                        None,
                        window,
                        cx,
                    );
                });
            });
        },
        sources: &["dialog:net-dialog"],
    },
    Surface {
        name: "archive password",
        kind: Kind::Dialog,
        open: |ws, cx| {
            ws.update_in(cx, |ws, window, cx| {
                ws.ask_password_for_test(PathBuf::from(r"C:\w\secret.zip"), window, cx);
            });
        },
        sources: &["dialog:archive-password"],
    },
    Surface {
        name: "empty the Recycle Bin",
        kind: Kind::Dialog,
        open: |ws, cx| {
            open_recycle_page(ws, cx);
            screen::click(cx, &t!("recycle.empty_bin"));
        },
        sources: &["dialog:recycle-ask"],
    },
    Surface {
        name: "a new workspace",
        kind: Kind::Dialog,
        open: |_, cx| super::tabs::open_workspace_card(cx),
        sources: &["dialog-role:workspace/workspace_card.rs"],
    },
    Surface {
        name: "a workspace's icon",
        kind: Kind::Dialog,
        open: |_, cx| {
            super::tabs::save_workspace(cx, "Work");
            super::tabs::pick_for_workspace(cx, "Work", &t!("sidebar.change_icon"));
        },
        sources: &["dialog-role:workspace/workspace_card.rs"],
    },
    Surface {
        name: "remove Arke",
        kind: Kind::Dialog,
        open: |_, cx| {
            cx.dispatch_action(crate::workspace::OpenSettings);
            screen::click(cx, &t!("settings.about"));
            screen::click(cx, "Remove…");
        },
        sources: &["dialog:uninstall-dialog"],
    },
    Surface {
        name: "reset settings",
        kind: Kind::Dialog,
        // Settings › General › Reset all, with a setting changed so that there is something to
        // reset.
        open: |_, cx| {
            cx.update(|_, cx| {
                crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.show_hidden = true, cx);
                });
            });
            cx.dispatch_action(crate::workspace::OpenSettings);
            cx.run_until_parked();
            let at = cx
                .debug_bounds("settings-reset-all")
                .expect("General shows Reset all")
                .center();
            cx.simulate_click(at, gpui::Modifiers::none());
        },
        sources: &["dialog:settings-reset-dialog"],
    },
    Surface {
        name: "command palette",
        kind: Kind::Dialog,
        open: |ws, cx| {
            on_a_file(ws, cx);
            cx.simulate_keystrokes("ctrl-shift-p");
        },
        sources: &["dialog-role:palette.rs", "list:palette.rs"],
    },
    Surface {
        name: "list of tags",
        kind: Kind::Dialog,
        // As F6 opens it, from the list of files.
        open: |ws, cx| {
            on_a_file(ws, cx);
            let view = view_of(ws, cx);
            cx.update(|window, cx| view.update(cx, |v, cx| v.hold_tag_list(window, cx)));
        },
        sources: &[
            "dialog-role:explorer/tagging/list.rs",
            "list:explorer/tagging/list.rs",
        ],
    },
    Surface {
        name: "highlights",
        kind: Kind::Page,
        open: super::whats_new_steps::open_steps,
        sources: &[],
    },
    Surface {
        name: "Quick look",
        kind: Kind::Overlay,
        open: |ws, cx| {
            on_a_file(ws, cx);
            cx.simulate_keystrokes("space");
        },
        sources: &[],
    },
    Surface {
        name: "sort flyout",
        kind: Kind::Dialog,
        open: |ws, cx| {
            row_to(ws, cx, &t!("view.sort"));
            press(cx, "enter");
        },
        sources: &["dialog-role:explorer/sort_flyout.rs"],
    },
    Surface {
        name: "Recycle Bin sort flyout",
        kind: Kind::Dialog,
        open: |ws, cx| {
            open_recycle_page(ws, cx);
            to_bar_button(cx, &t!("view.sort"));
            press(cx, "enter");
        },
        sources: &["dialog-role:explorer/sort_flyout.rs"],
    },
    Surface {
        name: "view options flyout",
        kind: Kind::Dialog,
        open: |ws, cx| {
            row_to(ws, cx, &t!("view.options"));
            press(cx, "enter");
        },
        sources: &["dialog-role:explorer/viewopts.rs"],
    },
    // Menus.
    Surface {
        name: "file menu",
        kind: Kind::Menu,
        open: |ws, cx| {
            on_a_file(ws, cx);
            cx.simulate_keystrokes("shift-f10");
        },
        sources: &["menu:explorer/menu/render.rs"],
    },
    Surface {
        name: "Home menu",
        kind: Kind::Menu,
        open: |_, cx| {
            open_home(cx, false);
            cx.simulate_keystrokes("home shift-f10");
        },
        sources: &[],
    },
    Surface {
        name: "Recycle Bin menu",
        kind: Kind::Menu,
        open: |ws, cx| {
            open_recycle_page(ws, cx);
            cx.simulate_keystrokes("down shift-f10");
        },
        sources: &["menu:recycle_bin.rs"],
    },
    Surface {
        name: "sidebar menu",
        kind: Kind::Menu,
        open: |ws, cx| {
            on_a_file(ws, cx);
            cx.simulate_keystrokes("f6");
            cx.run_until_parked();
            cx.simulate_keystrokes("shift-f10");
        },
        sources: &["menu:workspace/sidebar/menu.rs"],
    },
    Surface {
        name: "path bar menu",
        kind: Kind::Menu,
        // The keyboard's way to the path bar's folder menus: the folders under what is typed.
        open: |ws, cx| {
            on_a_file(ws, cx);
            cx.simulate_keystrokes("ctrl-l");
            cx.simulate_input(r"C:\w\");
            // The folders under what is typed are listed in the background: Down picks the first
            // once they are in, so it is pressed until the keyboard is in the menu. The menu can
            // show up (the listing arriving during the press) before a Down has picked anything,
            // so its mere presence is not the state to wait for.
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                cx.run_until_parked();
                cx.simulate_keystrokes("down");
                cx.run_until_parked();
                let screen = Screen::read(cx);
                let keyboard_in_menu = menu_root(&screen).is_some_and(|menu| {
                    let inside = ids(&menu);
                    screen.focused().is_some_and(|f| inside.contains(&f.id()))
                });
                if keyboard_in_menu || Instant::now() > deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        },
        sources: &["menu:explorer/path_bar.rs"],
    },
    // Lists.
    Surface {
        name: "file list",
        kind: Kind::List,
        open: on_a_file,
        sources: &[],
    },
    Surface {
        name: "Recycle Bin list",
        kind: Kind::List,
        open: |ws, cx| {
            open_recycle_page(ws, cx);
            cx.simulate_keystrokes("down");
        },
        sources: &[],
    },
    Surface {
        name: "search results",
        kind: Kind::List,
        open: |ws, cx| {
            let view = view_of(ws, cx);
            cx.dispatch_action(FocusSearch);
            cx.simulate_input("a.txt");
            wait_until(cx, &view, "the hit", |v| !final_hits(v).is_empty());
            cx.simulate_keystrokes("down");
        },
        sources: &[],
    },
    Surface {
        name: "Home cards",
        kind: Kind::List,
        open: |_, cx| {
            open_home(cx, false);
            cx.simulate_keystrokes("home");
        },
        sources: &[],
    },
    Surface {
        name: "settings search results",
        kind: Kind::Results,
        open: |_, cx| {
            cx.dispatch_action(crate::workspace::OpenSettings);
            cx.simulate_keystrokes("ctrl-f");
            cx.simulate_input("hidden");
        },
        sources: &["list:workspace/settings_panel/search.rs"],
    },
    // Pages.
    Surface {
        name: "folder page",
        kind: Kind::Page,
        open: on_a_file,
        sources: &[],
    },
    Surface {
        name: "Home page",
        kind: Kind::Page,
        open: |_, cx| open_home(cx, false),
        sources: &[],
    },
    Surface {
        name: "Settings page",
        kind: Kind::Page,
        open: |_, cx| cx.dispatch_action(crate::workspace::OpenSettings),
        sources: &[],
    },
    Surface {
        name: "Recycle Bin page",
        kind: Kind::Page,
        open: open_recycle_page,
        sources: &[],
    },
    Surface {
        name: "welcome page",
        kind: Kind::Page,
        open: |_, cx| cx.dispatch_action(crate::workspace::OpenSetupGuide),
        sources: &[],
    },
];

/// What makes a surface without being one the window opens by itself.
const NOT_SURFACES: &[(&str, &str)] = &[
    (
        "dialog-role:workspace/update_page.rs",
        "the update notice in the window's corner: it never takes the keyboard, and Settings › \
         Updates does what it offers",
    ),
    (
        "dialog-role:workspace/whats_new_page.rs",
        "the notice in the window's corner after an update without highlights: it never takes \
         the keyboard, and Settings › About › What's new opens the same notes",
    ),
    (
        "dialog-role:explorer/view/photos.rs",
        "the photo wall's jump list of months (#289), opened from its timeline bar: a shortcut for \
         the pointer, which never takes the keyboard; on the wall itself Page Up, Page Down, Home \
         and End reach every picture",
    ),
    (
        "dialog:props-rename-ask",
        "in the Properties window too: properties_window::a_new_extension_is_asked_about answers \
         it with the keyboard",
    ),
    (
        "dialog-role:properties/view.rs",
        "the Properties window, a window of its own:          properties_window::a_screen_reader_is_in_the_properties_from_the_start",
    ),
    (
        "list:explorer/columns.rs",
        "the column view's folders above the current one: the pointer and screen readers go to \
         them, and Left goes up into each, where it is the current list",
    ),
];

fn surface(name: &str) -> &'static Surface {
    SURFACES
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no surface {name:?}"))
}

/// The settings a window is checked with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Setup {
    /// As installed.
    Defaults,
    /// The sidebar collapsed to its column of icons, horizontal tabs, the search box searching the
    /// subfolders, compact rows and a single click opening items.
    Changed,
}

/// Surfaces that only exist in the full sidebar, so not with it collapsed.
const IN_THE_FULL_SIDEBAR: &[&str] = &["sidebar menu"];

/// Pages that are nothing but their own controls (no search box, no path bar): with the sidebar
/// collapsed they are the window's only area and F6 rightly stays put, so the changed settings
/// keep the sidebar for them.
const ONE_AREA_PAGES: &[&str] = &["highlights", "welcome page"];

/// Opens `surface` in a fresh window set up as `setup` says and checks its kind's rules; the
/// problems found.
fn check(surface: &Surface, cx: &mut TestAppContext, setup: Setup) -> Vec<String> {
    if setup == Setup::Changed && IN_THE_FULL_SIDEBAR.contains(&surface.name) {
        return Vec::new();
    }
    let (ws, cx) = fixture(cx);
    if setup == Setup::Changed {
        let collapse = !ONE_AREA_PAGES.contains(&surface.name);
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| {
                        st.sidebar_collapsed = collapse;
                        st.tab_layout = crate::settings::TabLayout::Horizontal;
                        st.search_default = crate::explorer::scope::Scope::Subfolders;
                        st.density = crate::theme::Density::Compact;
                        st.single_click = true;
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }
    let problems = match surface.kind {
        Kind::Dialog => check_dialog(surface, &ws, cx),
        Kind::Menu => check_menu(surface, &ws, cx),
        Kind::List => check_list(surface, &ws, cx),
        Kind::Page => check_page(surface, &ws, cx),
        Kind::Overlay => check_overlay(surface, &ws, cx),
        Kind::Results => check_results(surface, &ws, cx),
    };
    problems
        .into_iter()
        .map(|p| format!("{}: {p}", surface.name))
        .collect()
}

/// A dialog's ids, and its controls by description with the composite each is in.
type Opened = (
    BTreeSet<accesskit::NodeId>,
    Vec<(String, Option<accesskit::NodeId>)>,
);

/// Opens it and gives the dialog's ids and controls, or says it didn't open.
fn open_dialog(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Result<Opened, String> {
    (surface.open)(ws, cx);
    cx.run_until_parked();
    let screen = Screen::read(cx);
    let root = dialog_root(&screen).ok_or_else(|| "no dialog opens".to_owned())?;
    let inside = ids(&root);
    let controls = controls_of(&root)
        .into_iter()
        .map(|(n, within)| (desc(&n), within))
        .collect();
    Ok((inside, controls))
}

/// Closes what is open over the window: Esc until no dialog or menu is left.
fn close_all(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        let screen = Screen::read(cx);
        if dialog_root(&screen).is_none() && menu_root(&screen).is_none() {
            return;
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

/// Closes every window of the test.
fn close_windows(cx: &mut gpui::TestAppContext) {
    let windows = cx.update(|cx| cx.windows());
    for window in windows {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
    cx.run_until_parked();
}

/// The controls of the open dialog Tab didn't come to (`reached`, by description; `stops`, by id),
/// nor the arrows in a group whose items take the focus themselves. `count` is how many there are.
fn never_reached(
    cx: &mut VisualTestContext,
    mut reached: BTreeSet<String>,
    stops: &BTreeSet<accesskit::NodeId>,
    count: usize,
) -> Vec<String> {
    let screen = Screen::read(cx);
    let root = dialog_root(&screen);
    let now = root.as_ref().map_or_else(Vec::new, controls_of);
    let mut missed: Vec<_> = now
        .iter()
        .filter(|(node, within)| {
            !reached.contains(&desc(node)) && !within.is_some_and(|w| stops.contains(&w))
        })
        .map(|(node, within)| (desc(node), *within))
        .collect();
    drop(screen);
    // Tab lands on one of the group's items, and the arrows go on from there.
    let groups: BTreeSet<_> = missed.iter().filter_map(|(_, within)| *within).collect();
    for group in groups {
        for _ in 0..count + 4 {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            let screen = Screen::read(cx);
            let at = screen.focused().map(|n| n.id());
            let in_group = screen.nodes().any(|n| {
                n.id() == group && n.descendants().iter().any(|item| Some(item.id()) == at)
            });
            if in_group {
                break;
            }
        }
        for _ in 0..count {
            cx.simulate_keystrokes("down");
            cx.run_until_parked();
            reached.extend(Screen::read(cx).focused().map(|n| desc(&n)));
        }
    }
    missed.retain(|(at, _)| !reached.contains(at));
    missed
        .iter()
        .map(|(at, _)| format!("Tab never reaches {at}"))
        .collect()
}

fn check_dialog(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    let mut problems = Vec::new();
    let (inside, controls) = match open_dialog(surface, ws, cx) {
        Ok(found) => found,
        Err(e) => return vec![e],
    };
    // It takes the keyboard. (A read of the tree is costly in a window as big as Settings':
    // one per step.)
    let screen = Screen::read(cx);
    let first = gpui_focus(&screen).or_else(|| screen.focused().map(|n| n.id()));
    // Where each Tab lands from the start, so a press goes back there without a read per Tab.
    let mut order: Vec<String> = screen.focused().map(|n| desc(&n)).into_iter().collect();
    drop(screen);
    match first {
        Some(at) if inside.contains(&at) => {}
        _ => problems.push(format!(
            "the focus isn't in it when it opens: {:?}",
            focus_now(cx).map(|f| f.1)
        )),
    }
    // Tab reaches every control and stays in it; so does Shift+Tab.
    let mut reached = BTreeSet::new();
    let mut stops = BTreeSet::new();
    for key in ["tab", "shift-tab"] {
        for _ in 0..controls.len() + 4 {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            let screen = Screen::read(cx);
            let Some((id, at)) = screen.focused().map(|n| (n.id(), desc(&n))) else {
                problems.push(format!("{key} leaves nothing focused"));
                break;
            };
            if !inside.contains(&id) {
                problems.push(format!("{key} leaves the dialog for {at}"));
                break;
            }
            if key == "tab" {
                order.push(at.clone());
            }
            reached.insert(at);
            stops.insert(id);
            if let Some(focus) = gpui_focus(&screen) {
                stops.insert(focus);
            }
        }
    }
    problems.extend(never_reached(cx, reached, &stops, controls.len()));
    // A flyout a press leaves open on the same choices: Enter and Space press them all in one
    // window each.
    if STAYS_OPEN.contains(&surface.name) {
        close_all(cx);
        close_windows(&mut cx.cx);
        for key in ["enter", "space"] {
            let (ws, cx) = fixture(&mut cx.cx);
            problems.extend(press_along(surface, &ws, cx, key));
            close_all(cx);
            close_windows(&mut cx.cx);
        }
        return problems;
    }
    // Enter and Space press what Tab lands on, each in a window of its own (a press may change
    // what the dialog opens on: Empty the Recycle Bin leaves it empty).
    let pressable: Vec<String> = controls
        .iter()
        .filter(|(d, within)| {
            within.is_none()
                && PRESSED.iter().any(|r| d.starts_with(&format!("{r} ")))
                && !OPENS_WINDOWS_DIALOG.iter().any(|b| d.starts_with(b))
        })
        .map(|(d, _)| d.clone())
        .collect();
    // Jobs are queued across windows: this window's dialog goes before the next one opens. Each
    // window goes too: the open ones all draw on every step, and Settings' are large.
    close_all(cx);
    close_windows(&mut cx.cx);
    // Every control with Enter, then every one with Space: a choice Enter made is another by the
    // time Space comes to it.
    for key in ["enter", "space"] {
        for target in &pressable {
            let (ws, cx) = fixture(&mut cx.cx);
            let tabs = order.iter().position(|at| at == target);
            let pressed = press_in(surface, &ws, cx, target, key, (tabs, controls.len()));
            close_all(cx);
            close_windows(&mut cx.cx);
            match pressed {
                Err(problem) => problems.push(problem),
                Ok(Pressed::Nothing) => problems.push(format!("{key} does nothing on {target}")),
                Ok(Pressed::Silent) => problems.push(format!(
                    "a screen reader hears nothing when {key} presses {target}"
                )),
                Ok(Pressed::Heard) => {}
            }
        }
    }
    problems
}

/// Opens the dialog, presses Tab `tabs` times (as many as it took to reach `target` the first
/// time; Tab by Tab up to `stops` more when an earlier press moved it, as picking a sort moves
/// the radio group's stop) and presses `key` on it: what that did ([`Pressed::Heard`] too when it
/// isn't there: an earlier press changed a setting the dialog shows, as Icons in the view options
/// does to the density's buttons; and when it is the choice made already, which a press leaves as
/// it is and a screen reader reads as chosen).
fn press_in(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    target: &str,
    key: &'static str,
    (tabs, stops): (Option<usize>, usize),
) -> Result<Pressed, String> {
    let (_, controls) = open_dialog(surface, ws, cx)
        .map_err(|problem| format!("{problem} again to press {target}"))?;
    if !controls.iter().any(|(d, _)| d == target) {
        return Ok(Pressed::Heard);
    }
    for _ in 0..tabs.unwrap_or(0) {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
    }
    // Past it when the stops moved, and a flyout's Tab doesn't wrap: back with Shift+Tab.
    let forward = std::iter::repeat_n("tab", stops + 4);
    for step in forward.chain(std::iter::repeat_n("shift-tab", 2 * stops + 8)) {
        if focus_now(cx).is_some_and(|f| f.1 == target) {
            let chosen = Screen::read(cx)
                .focused()
                .is_some_and(|n| n.role() == "RadioButton" && n.toggled() == Some("True"));
            if chosen {
                return Ok(Pressed::Heard);
            }
            let before = (signature(cx), Heard::now(cx));
            press(cx, key);
            return Ok(if before.1.changed(&Heard::now(cx)) {
                Pressed::Heard
            } else if signature(cx) != before.0 {
                Pressed::Silent
            } else {
                Pressed::Nothing
            });
        }
        cx.simulate_keystrokes(step);
        cx.run_until_parked();
    }
    Err(format!("Tab doesn't come to {target} again"))
}

/// Flyouts a press leaves open on the same choices: their choices are pressed one after the other
/// in one window for each key ([`press_along`]), not each in a window of its own.
const STAYS_OPEN: &[&str] = &["sort flyout", "Recycle Bin sort flyout"];

/// Buttons that open Windows' own dialog, which a screen reader reads and the tests' shell
/// doesn't have.
const OPENS_WINDOWS_DIALOG: &[&str] = &["Button \"Choose a file…\""];

/// What the keyboard is on: its description, whether a press leaves it as it is (the choice made
/// already, which a screen reader reads as chosen, or a grey one, read as unavailable) and whether
/// it opens a submenu.
fn focused_choice(cx: &mut VisualTestContext) -> Option<(String, bool, bool)> {
    let screen = Screen::read(cx);
    let node = screen.focused()?;
    let chosen = disabled(&node) || node.role() == "RadioButton" && node.toggled() == Some("True");
    Some((desc(&node), chosen, node.expanded() == Some(false)))
}

/// Presses `key` on what the keyboard is on, `target`: a problem when that does nothing, or
/// nothing a screen reader hears ([`Heard`]).
fn press_heard(cx: &mut VisualTestContext, key: &'static str, target: &str) -> Option<String> {
    let before = (signature(cx), Heard::now(cx));
    press(cx, key);
    if before.1.changed(&Heard::now(cx)) {
        None
    } else if signature(cx) != before.0 {
        Some(format!(
            "a screen reader hears nothing when {key} presses {target}"
        ))
    } else {
        Some(format!("{key} does nothing on {target}"))
    }
}

/// Opens a flyout of [`STAYS_OPEN`] and presses `key` on its choices one after the other, as Tab
/// comes to them; each press is heard, as [`press_in`] checks one. A choice made already is left,
/// and pressed on the way round again, once another was made. A row that opens a submenu is
/// pressed into it, the first time round ([`press_submenu`]).
fn press_along(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    key: &'static str,
) -> Vec<String> {
    let controls = match open_dialog(surface, ws, cx) {
        Ok((_, controls)) => controls,
        Err(problem) => return vec![format!("{problem} again to press its choices")],
    };
    let mut problems = Vec::new();
    let mut pressed = BTreeSet::new();
    let mut left = BTreeSet::new();
    for round in 0..2 {
        let first = round == 0;
        for _ in 0..controls.len() {
            let Some((target, chosen, opens)) = focused_choice(cx) else {
                problems.push(format!("{key}: Tab leaves nothing focused"));
                return problems;
            };
            if chosen {
                // A grey one has nothing to press.
                if Screen::read(cx).focused().is_some_and(|n| disabled(&n)) {
                    pressed.insert(target.clone());
                }
                left.insert(target);
            } else if opens && first {
                problems.extend(press_heard(cx, key, &target));
                problems.extend(press_submenu(cx, key, &target));
                pressed.insert(target);
            } else if first || left.contains(&target) {
                problems.extend(press_heard(cx, key, &target));
                pressed.insert(target);
            }
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
    }
    for (target, within) in &controls {
        let is_choice = PRESSED.iter().any(|r| target.starts_with(&format!("{r} ")));
        if within.is_none() && is_choice && !pressed.contains(target) {
            problems.push(format!("{key} never presses {target}"));
        }
    }
    problems
}

/// In the submenu the keyboard just went into from its row `row`: Tab goes round all its
/// choices, `key` presses each, heard, the one in use (where the keyboard came in) last; then Esc
/// goes back to the row.
fn press_submenu(cx: &mut VisualTestContext, key: &'static str, row: &str) -> Vec<String> {
    let (first, want) = {
        let screen = Screen::read(cx);
        let Some(node) = screen.focused() else {
            return vec![format!("{key} on {row} leaves nothing focused")];
        };
        let want: BTreeSet<String> = node.parent().map_or_default(|submenu| {
            controls_of(&submenu)
                .iter()
                .map(|(control, _)| desc(control))
                .collect()
        });
        (desc(&node), want)
    };
    let mut problems = Vec::new();
    let mut reached = BTreeSet::from([first.clone()]);
    for _ in 0..want.len() + 2 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let Some((target, chosen, _)) = focused_choice(cx) else {
            problems.push(format!(
                "Tab in the submenu of {row} leaves nothing focused"
            ));
            break;
        };
        if !chosen {
            problems.extend(press_heard(cx, key, &target));
        }
        if target == first {
            break;
        }
        reached.insert(target);
    }
    for missed in want.difference(&reached) {
        problems.push(format!(
            "Tab in the submenu of {row} never reaches {missed}"
        ));
    }
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // By what it does, not its name: that may be the choice just made in the submenu.
    if focused_choice(cx).is_none_or(|(_, _, opens)| !opens) {
        problems.push(format!("Esc in the submenu of {row} doesn't go back to it"));
    }
    problems
}

fn check_menu(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    let mut problems = Vec::new();
    (surface.open)(ws, cx);
    cx.run_until_parked();
    let (inside, items) = {
        let screen = Screen::read(cx);
        let Some(root) = menu_root(&screen) else {
            return vec!["no menu opens".to_owned()];
        };
        let all: Vec<Node<'_>> = root
            .descendants()
            .into_iter()
            .filter(|n| n.role().starts_with("MenuItem") && !disabled(n))
            .collect();
        let access = |n: &Node<'_>| {
            let key = n.json()["aria"]["access_key"].as_str();
            key.filter(|k| !k.is_empty()).map(str::to_owned)
        };
        // A menu with access keys (a Windows menu's underlined letters) has one on every item,
        // but for one whose every letter another row has (`NO_KEY` in `explorer/menu/access.rs`).
        let keyless = |n: &Node<'_>| n.label() == t!("tag.list");
        if all.iter().any(|n| access(n).is_some()) {
            for item in all.iter().filter(|n| access(n).is_none() && !keyless(n)) {
                problems.push(format!("{} tells no access key", desc(item)));
            }
        }
        // What the arrows must reach: the items without an access key, which reaches them too
        // (the file menu's row of icons: Cut, Copy, Rename, Delete).
        let items: BTreeSet<String> = all
            .iter()
            .filter(|n| access(n).is_none())
            .map(desc)
            .collect();
        (ids(&root), (items, all.len()))
    };
    let (items, rows) = items;
    match focus_now(cx) {
        Some((id, _)) if inside.contains(&id) => {}
        other => problems.push(format!(
            "the focus isn't in it when it opens: {:?}",
            other.map(|f| f.1)
        )),
    }
    let mut reached = BTreeSet::new();
    for _ in 0..rows + 2 {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        if let Some((_, at)) = focus_now(cx) {
            reached.insert(at);
        }
    }
    for item in items.difference(&reached) {
        problems.push(format!("Down never reaches {item}"));
    }
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    if menu_root(&Screen::read(cx)).is_some() {
        problems.push("Esc doesn't close it".to_owned());
    } else if focus_now(cx).is_none() {
        problems.push("Esc leaves nothing focused".to_owned());
    }
    problems
}

fn check_list(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    let mut problems = Vec::new();
    for key in ["menu", "shift-f10"] {
        close_all(cx);
        (surface.open)(ws, cx);
        cx.run_until_parked();
        let item = focus_now(cx).map(|f| f.1);
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        let screen = Screen::read(cx);
        let opened = menu_root(&screen).map(|m| ids(&m));
        let focus = screen.focused().map(|n| n.id());
        match opened {
            None => problems.push(format!("{key} opens no menu on {item:?}")),
            Some(menu) if !focus.is_some_and(|f| menu.contains(&f)) => {
                problems.push(format!("{key} opens a menu without the keyboard in it"));
            }
            Some(_) => {}
        }
    }
    close_all(cx);
    (surface.open)(ws, cx);
    cx.run_until_parked();
    let item = focus_now(cx).map(|f| f.1);
    let before = signature(cx);
    press(cx, "enter");
    if signature(cx) == before {
        problems.push(format!("Enter does nothing on {item:?}"));
    }
    problems
}

fn check_page(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    let mut problems = Vec::new();
    (surface.open)(ws, cx);
    cx.run_until_parked();
    // F6 goes round its areas and comes back. An area is where F6 puts the keyboard, as a
    // screen reader reads it.
    let _ = ws;
    // From an area F6 goes to: where the page puts the keyboard first may be none of them.
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    let start = focus_now(cx).map(|f| f.1);
    let mut went = vec![start.clone()];
    for _ in 0..8 {
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
        let at = focus_now(cx).map(|f| f.1);
        let back = at == start;
        went.push(at);
        if back {
            break;
        }
    }
    let distinct: BTreeSet<&Option<String>> = went.iter().collect();
    if went.iter().any(Option::is_none) {
        problems.push(format!("F6 leaves nothing focused: {went:?}"));
    } else if went.last() != Some(&start) {
        problems.push(format!("F6 doesn't come back: {went:?}"));
    } else if distinct.len() < 2 {
        problems.push(format!("F6 goes nowhere: {went:?}"));
    } else if distinct.len() + 1 != went.len() {
        problems.push(format!("F6 goes back and forth: {went:?}"));
    }
    // Tab moves on and never gets stuck on one stop.
    let mut last = focus_now(cx).map(|f| f.0);
    let mut same = 0;
    let mut stops = BTreeSet::new();
    for _ in 0..40 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let Some((id, at)) = focus_now(cx) else {
            problems.push("Tab leaves nothing focused".to_owned());
            break;
        };
        stops.insert(id);
        same = if Some(id) == last { same + 1 } else { 0 };
        if same >= 2 {
            problems.push(format!("Tab gets stuck on {at}"));
            break;
        }
        last = Some(id);
    }
    if stops.len() < 2 {
        problems.push(format!("Tab reaches only {} stops", stops.len()));
    }
    problems
}

fn check_overlay(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    let mut problems = Vec::new();
    (surface.open)(ws, cx);
    cx.run_until_parked();
    let inside = {
        let screen = Screen::read(cx);
        let Some(root) = dialog_root(&screen) else {
            return vec!["nothing opens".to_owned()];
        };
        ids(&root)
    };
    match focus_now(cx) {
        Some((id, _)) if inside.contains(&id) => {}
        other => problems.push(format!(
            "a screen reader isn't in it when it opens: {:?}",
            other.map(|f| f.1)
        )),
    }
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    if dialog_root(&Screen::read(cx)).is_some() {
        problems.push("Esc doesn't close it".to_owned());
    }
    if focus_now(cx).is_none() {
        problems.push("Esc leaves nothing focused".to_owned());
    }
    problems
}

fn check_results(
    surface: &Surface,
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    let mut problems = Vec::new();
    (surface.open)(ws, cx);
    cx.run_until_parked();
    let chosen = |cx: &mut VisualTestContext| {
        let screen = Screen::read(cx);
        screen
            .with_role("ListBoxOption")
            .find(|n| n.selected() == Some(true))
            .map(|n| n.label().to_owned())
    };
    let first = chosen(cx);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let next = chosen(cx);
    if next.is_none() || next == first {
        problems.push(format!(
            "Down doesn't move through them: {first:?}, then {next:?}"
        ));
    }
    // Read as focused, or announced (a status under the list, read as it changes).
    let screen = Screen::read(cx);
    let read = screen.focused().map(|n| n.label().to_owned());
    let announced = screen
        .with_role("ListBox")
        .flat_map(|l| l.descendants())
        .any(|n| n.role() == "Status" && Some(n.label().to_owned()) == next);
    drop(screen);
    if read != next && !announced {
        problems.push(format!("a screen reader reads {read:?}, not {next:?}"));
    }
    let before = signature(cx);
    press(cx, "enter");
    if signature(cx) == before {
        problems.push("Enter does nothing".to_owned());
    }
    problems
}

macro_rules! keyboard_reach_tests {
    ($($(#[$attr:meta])* $test:ident => $name:literal,)*) => {
        $(
            #[gpui::test]
            $(#[$attr])*
            fn $test(cx: &mut TestAppContext) {
                let problems = check(surface($name), cx, Setup::Defaults);
                assert!(problems.is_empty(), "\n{}", problems.join("\n"));
            }
        )*

        /// The same rules with settings far from the defaults ([`Setup::Changed`]): what works
        /// only as installed slips through otherwise (#795).
        mod changed_settings {
            use super::*;
            $(
                #[gpui::test]
                $(#[$attr])*
                fn $test(cx: &mut TestAppContext) {
                    let problems = check(surface($name), cx, Setup::Changed);
                    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
                }
            )*
        }

        /// Each surface has its test above.
        #[test]
        fn every_surface_has_a_test() {
            let tested: BTreeSet<&str> = [$($name),*].into_iter().collect();
            let listed: BTreeSet<&str> = SURFACES.iter().map(|s| s.name).collect();
            assert_eq!(listed, tested);
        }
    };
}

keyboard_reach_tests! {
    permanent_delete_by_keyboard => "permanent delete",
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    name_conflict_by_keyboard => "name conflict",
    network_drive_by_keyboard => "network drive",
    archive_password_by_keyboard => "archive password",
    empty_bin_by_keyboard => "empty the Recycle Bin",
    new_workspace_by_keyboard => "a new workspace",
    workspace_icon_by_keyboard => "a workspace's icon",
    #[cfg_attr(not(windows), ignore = "the uninstaller is Windows only")]
    remove_arke_by_keyboard => "remove Arke",
    reset_settings_by_keyboard => "reset settings",
    command_palette_by_keyboard => "command palette",
    highlights_by_keyboard => "highlights",
    tag_list_by_keyboard => "list of tags",
    quick_look_by_keyboard => "Quick look",
    sort_flyout_by_keyboard => "sort flyout",
    recycle_sort_flyout_by_keyboard => "Recycle Bin sort flyout",
    view_options_by_keyboard => "view options flyout",
    file_menu_by_keyboard => "file menu",
    home_menu_by_keyboard => "Home menu",
    recycle_menu_by_keyboard => "Recycle Bin menu",
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    sidebar_menu_by_keyboard => "sidebar menu",
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    path_bar_menu_by_keyboard => "path bar menu",
    file_list_by_keyboard => "file list",
    recycle_list_by_keyboard => "Recycle Bin list",
    search_results_by_keyboard => "search results",
    home_cards_by_keyboard => "Home cards",
    settings_search_by_keyboard => "settings search results",
    folder_page_by_keyboard => "folder page",
    home_page_by_keyboard => "Home page",
    settings_page_by_keyboard => "Settings page",
    recycle_page_by_keyboard => "Recycle Bin page",
    welcome_page_by_keyboard => "welcome page",
}

/// What in the code makes a dialog, a menu or a list: `Dialog::new("id")` gives `dialog:id`, a
/// `Role::Dialog` element `dialog-role:file`, a `Role::Menu` one `menu:file`, a `Role::ListBox`
/// one `list:file`.
fn sites_in_code() -> BTreeSet<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = BTreeSet::new();
    for (name, path) in rust_sources(&dir) {
        if name == "tests.rs" || name.starts_with("tests/") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        for (no, line) in lines.iter().enumerate() {
            let code = line.trim_start();
            if code.starts_with("#[cfg(") && code.contains("test") {
                if lines
                    .get(no + 1)
                    .is_some_and(|l| l.trim_start().starts_with("mod "))
                {
                    break;
                }
                continue;
            }
            if code.starts_with("//") {
                continue;
            }
            let dialog_new = line.match_indices("Dialog::new(").find(|(at, _)| {
                !line[..*at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            });
            if let Some((at, _)) = dialog_new {
                // The id is on this line or the next.
                let rest = format!(
                    "{}{}",
                    &line[at..],
                    lines.get(no + 1).copied().unwrap_or_default()
                );
                if let Some(id) = rest.split('"').nth(1) {
                    found.insert(format!("dialog:{id}"));
                }
            }
            if line.contains("Role::Dialog") || line.contains("Role::AlertDialog") {
                found.insert(format!("dialog-role:{name}"));
            }
            if line.contains("Role::Menu)") {
                found.insert(format!("menu:{name}"));
            }
            if line.contains("Role::ListBox)") || line.contains("Role::ListBox,") {
                found.insert(format!("list:{name}"));
            }
        }
    }
    found
}

/// Every dialog, menu and list the code makes is listed in [`SURFACES`] (or in [`NOT_SURFACES`]
/// with the reason), so the rules above hold for it; a listed one the code no longer makes is
/// taken off. A new kind of dialog that isn't listed fails here.
#[test]
fn every_surface_is_listed() {
    let in_code = sites_in_code();
    let listed: BTreeSet<String> = SURFACES
        .iter()
        .flat_map(|s| s.sources.iter())
        .chain(NOT_SURFACES.iter().map(|(site, _)| site))
        .map(|s| (*s).to_owned())
        .collect();
    let missing: Vec<&String> = in_code.difference(&listed).collect();
    let gone: Vec<&String> = listed.difference(&in_code).collect();
    assert!(
        missing.is_empty() && gone.is_empty(),
        "not listed in keyboard_reach::SURFACES: {missing:#?}\nlisted but not in the code: {gone:#?}"
    );
}

/// What a screen reader reads as focused: its role and name.
fn focused_control(cx: &mut VisualTestContext) -> (String, String) {
    let screen = Screen::read(cx);
    let node = screen.focused().expect("something has the focus");
    (node.role().to_owned(), node.label().to_owned())
}

/// A failed operation's toast takes the keyboard (#795): Delete on a file in use puts it on the
/// toast's Retry, which a screen reader reads with the message; Esc gives it back to the list and
/// F6 reaches the toast again; Tab and the arrows go round its buttons, and Enter on Close closes
/// it and hands the keyboard back to the list.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_failed_operation_toast_takes_the_keyboard(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\qf");
    fs.insert_dir(dir_path, vec![file("b.txt", 1), file("locked.docx", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.fail_delete.lock().push((
        PathBuf::from(r"C:\qf\locked.docx"),
        FailReason::InUse,
        Vec::new(),
    ));
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), shell, r"C:\qf");
    let view = view_of(&ws, cx);
    wait_until(cx, &view, "load", loaded(r"C:\qf"));
    wait_watcher(&fs, dir_path);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
    // On locked.docx, the second file.
    on_a_file(&ws, cx);

    cx.simulate_keystrokes("delete");
    wait_until(cx, &view, "failed", |v| {
        v.running.count() == 0 && v.error.is_some()
    });
    cx.run_until_parked();
    let retry = t!("toast.retry").into_owned();
    let close = t!("toast.close").into_owned();
    let button = |label: &str| ("Button".to_owned(), label.to_owned());
    assert_eq!(
        focused_control(cx),
        button(&retry),
        "the failure takes the keyboard"
    );
    let error = view.read_with(cx, |v, _| v.error.clone()).unwrap();
    {
        let screen = Screen::read(cx);
        let node = screen.focused().unwrap();
        assert_eq!(node.description(), error, "read with the message");
    }

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        focused_control(cx).0,
        "ListBoxOption",
        "Esc: back to the list"
    );
    assert!(
        view.read_with(cx, |v, _| v.error.is_some()),
        "the toast stays"
    );

    cx.simulate_keystrokes("shift-f6");
    cx.run_until_parked();
    assert_eq!(focused_control(cx), button(&retry), "F6 reaches the toast");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(focused_control(cx), button(&close), "Tab: the next button");
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(
        focused_control(cx),
        button(&retry),
        "Shift+Tab: the previous one"
    );
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(focused_control(cx), button(&close), "Right: the next one");

    press(cx, "enter");
    wait_until(cx, &view, "closed", |v| v.error.is_none());
    cx.run_until_parked();
    assert_eq!(
        focused_control(cx).0,
        "ListBoxOption",
        "Close: back to the list"
    );
}
