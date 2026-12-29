// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the "show More options in the menu itself" switch (`explorer/menu/windows_menu.rs`):
//! the Windows menu's items in the main menu in place of the "More options" row, empty rows that
//! hold their place while they are read, and the strip about pins, shown once.

use super::*;
use crate::shell::ShellMenuEntry;

/// Turns the switch on, with `rows` as what the items had last time for a kind of target, and
/// whether the strip about pins has been shown.
fn expand(cx: &mut VisualTestContext, rows: Option<(&str, u32)>, tip_seen: bool) {
    let rows = rows.map(|(kind, n)| (kind.to_owned(), n));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.expand_more_options = true;
                    st.pin_hint_seen = tip_seen;
                    if let Some((kind, n)) = rows {
                        st.more_options_rows.insert(kind, n);
                    }
                },
                cx,
            );
        });
    });
}

fn whole_in(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    wait_until(cx, view, "the Windows menu is in", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().1.is_some())
    });
}

fn more_row() -> String {
    format!("{} ›", t!("menu.more_options"))
}

fn remembered(cx: &mut VisualTestContext, kind: &str) -> Option<u32> {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .more_options_rows
            .get(kind)
            .copied()
    })
}

/// With the switch on, a file's menu has no "More options" row: the items Windows and other
/// programs add are in the main menu, below Arke's own rows, and what Arke has its own of is
/// still left out.
#[gpui::test]
fn the_items_are_in_the_main_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));

    // Off: under "More options", as always.
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(labels.contains(&more_row()), "{labels:?}");
    assert!(!labels.contains(&"Send to ›".to_owned()), "{labels:?}");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    expand(cx, None, true);
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(!labels.contains(&more_row()), "{labels:?}");
    let at = |label: &str| labels.iter().position(|l| l == label);
    let props = at(&t!("menu.properties")).expect("Arke's own rows are there");
    let compress = at("Compress with 7-Zip").expect("a Windows item is in the main menu");
    let send_to = at("Send to ›").expect("a Windows submenu is in the main menu");
    assert!(props < compress && compress < send_to, "{labels:?}");
    // Windows' own Open and Copy are Arke's, as under "More options".
    assert_eq!(
        labels.iter().filter(|l| *l == "Copy").count(),
        0,
        "{labels:?}"
    );
}

/// A Windows command in the main menu runs in the Windows menu it was read in, as one under
/// "More options" does, and its submenu opens beside it.
#[gpui::test]
fn an_item_in_the_main_menu_runs(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);

    super::popup_menus::highlight_row(cx, "Compress with 7-Zip");
    cx.simulate_keystrokes("enter");
    // It runs on the Windows menu's own thread.
    wait_until(cx, &view, "the command runs", |_| {
        !shell.shell_invoked.lock().is_empty()
    });
    let invoked = shell.shell_invoked.lock().clone();
    assert_eq!(invoked.len(), 1, "{invoked:?}");
    assert_eq!(invoked[0].1, 1, "{invoked:?}");
}

/// While the items are read, empty rows as many as last time hold their place, the first saying
/// what is being read; the rows above them don't move when the items come in, and what they came
/// to is remembered for the next menu.
#[gpui::test]
fn empty_rows_hold_the_place_while_the_items_load(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, Some(("file", 4)), true);

    let (open_gate, gate) = flume::unbounded();
    *shell.menu_gate.lock() = Some(gate);
    right_click(&view, cx, Some(0));
    let waiting = menu_labels(&view, cx).unwrap_or_default();
    let reading = t!("menu.reading_others").into_owned();
    let at = waiting
        .iter()
        .position(|l| *l == reading)
        .unwrap_or_else(|| panic!("no row says the items are read: {waiting:?}"));
    // Four rows hold the place: the one saying so, and three empty.
    assert_eq!(&waiting[at + 1..at + 4], ["", "", ""], "{waiting:?}");
    assert_eq!(waiting[at + 4], "—", "{waiting:?}");
    let above = waiting[..at].to_vec();

    let _ = open_gate.send(());
    *shell.menu_gate.lock() = None;
    whole_in(&view, cx);
    let loaded_rows = menu_labels(&view, cx).unwrap_or_default();
    assert!(!loaded_rows.contains(&reading), "{loaded_rows:?}");
    assert_eq!(loaded_rows[..at], above[..], "{loaded_rows:?}");
    assert!(
        loaded_rows.contains(&"Send to ›".to_owned()),
        "{loaded_rows:?}"
    );
    // Compress with 7-Zip and Send to: the next menu holds two rows.
    assert_eq!(remembered(cx, "file"), Some(2));
}

/// With nothing remembered yet, one row holds the place.
#[gpui::test]
fn one_row_holds_the_place_the_first_time(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    let (open_gate, gate) = flume::unbounded();
    *shell.menu_gate.lock() = Some(gate);
    right_click(&view, cx, Some(0));
    let waiting = menu_labels(&view, cx).unwrap_or_default();
    let reading = t!("menu.reading_others").into_owned();
    let at = waiting.iter().position(|l| *l == reading);
    assert!(at.is_some_and(|at| waiting[at + 1] == "—"), "{waiting:?}");
    let _ = open_gate.send(());
    *shell.menu_gate.lock() = None;
}

/// A command pinned to the top is there once, at the top: its row is not in the main menu's items
/// as well.
#[gpui::test]
fn a_pinned_command_is_not_in_the_items_too(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.menu_pinned = vec!["Compress with 7-Zip".to_owned()],
                cx,
            );
        });
    });
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    let count = labels
        .iter()
        .filter(|l| *l == "Compress with 7-Zip")
        .count();
    assert_eq!(count, 1, "{labels:?}");
}

/// The first menu with the items in it has a strip at the top saying they can be pinned; it is
/// put away with "Got it", and the next menu doesn't have it.
#[gpui::test]
fn the_strip_about_pins_shows_once(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, false);
    let seen = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .pin_hint_seen
        })
    };
    // The menu is drawn in a window of its own: where its "Got it" is, if it has one.
    let got_it = |cx: &mut VisualTestContext| {
        let windows: Vec<gpui::AnyWindowHandle> = cx.update(|_, cx| {
            crate::popup::open_popups(cx)
                .into_iter()
                .map(Into::into)
                .collect()
        });
        windows.into_iter().find_map(|window| {
            let mut menu_cx = VisualTestContext::from_window(window, &cx.cx);
            menu_cx.run_until_parked();
            menu_cx
                .debug_bounds("menu-pin-tip-ok")
                .map(|at| (window, at.center()))
        })
    };

    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    cx.run_until_parked();
    let (window, at) = got_it(cx).expect("the strip is at the top");
    assert!(seen(cx), "shown once");
    let mut menu_cx = VisualTestContext::from_window(window, &cx.cx);
    menu_cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(got_it(cx).is_none(), "Got it closes the strip");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    cx.run_until_parked();
    assert!(got_it(cx).is_none(), "never again");
}

/// Shift+right-click puts the Windows menu's items in the main menu at once, with the switch off
/// (#885), as File Explorer shows its whole menu; the next plain right click is as it was.
#[gpui::test]
fn shift_right_click_shows_the_whole_windows_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));

    cx.simulate_modifiers_change(gpui::Modifiers::shift());
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(!labels.contains(&more_row()), "{labels:?}");
    assert!(labels.contains(&"Send to ›".to_owned()), "{labels:?}");
    cx.simulate_keystrokes("escape");
    cx.simulate_modifiers_change(gpui::Modifiers::default());
    cx.run_until_parked();

    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(labels.contains(&more_row()), "{labels:?}");
}

/// Shift+right-click also brings back the rows turned off in Settings › Context menu (#885): a
/// plain right click leaves them out as before.
#[gpui::test]
fn shift_right_click_shows_the_rows_turned_off(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.menu_hidden = vec!["properties".into(), "more_options".into()],
                cx,
            );
        });
    });
    let properties = t!("menu.properties").into_owned();

    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(!labels.contains(&properties), "{labels:?}");
    assert!(!labels.contains(&more_row()), "{labels:?}");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    cx.simulate_modifiers_change(gpui::Modifiers::shift());
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(labels.contains(&properties), "{labels:?}");
}

/// A command other programs add to the Windows menu.
fn item(id: u32, label: &str) -> ShellMenuEntry {
    ShellMenuEntry::Item {
        access: None,
        id,
        verb: None,
        label: label.into(),
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    }
}

/// Holds back the reading of the Windows menu; [`let_go`] ends it.
fn hold(shell: &FakeShell) -> flume::Sender<()> {
    let (go, gate) = flume::unbounded();
    *shell.menu_gate.lock() = Some(gate);
    go
}

/// The Windows menu held back is read, and waited for.
fn let_go(
    shell: &FakeShell,
    go: &flume::Sender<()>,
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
) {
    *shell.menu_gate.lock() = None;
    let _ = go.send(());
    whole_in(view, cx);
    cx.run_until_parked();
}

/// The rows of the open menu: what each says, and whether it can be picked.
pub(super) fn rows(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<(String, bool)> {
    use crate::explorer::MenuEntryForTest as E;
    view.update(cx, |v, _| {
        let entries = v.context_menu.open.as_ref().map(|m| m.entries.iter());
        let row = |entry: &E| match entry {
            E::Item(i) => (i.label.to_string(), i.enabled),
            E::Submenu { label, enabled, .. } => (format!("{label} ›"), *enabled),
            E::Actions(_) => ("[]".to_owned(), false),
            E::Separator => ("—".to_owned(), false),
        };
        entries.map_or_else(Vec::new, |entries| entries.map(row).collect())
    })
}

pub(super) fn texts(rows: &[(String, bool)]) -> Vec<&str> {
    rows.iter().map(|(text, _)| text.as_str()).collect()
}

pub(super) fn at(rows: &[(String, bool)], text: &str) -> usize {
    let found = rows.iter().position(|(row, _)| row == text);
    found.unwrap_or_else(|| panic!("no {text:?} in {rows:?}"))
}

/// Opens the menu of row `ix` once with what the shell has now, and closes it: what it had is
/// known then.
fn learn(view: &Entity<Explorer>, cx: &mut VisualTestContext, ix: usize) {
    right_click(view, cx, Some(ix));
    whole_in(view, cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
}

/// The next menu of an item opens with what it had the last time, names and all, and the real
/// items take their places as they are read: nothing is seen to move.
#[gpui::test]
fn the_next_menu_opens_with_the_items_it_had(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let before = rows(&view, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    assert_eq!(rows(&view, cx), before, "there before they are read");
    let_go(&shell, &go, &view, cx);
    assert_eq!(rows(&view, cx), before, "and once they are");
}

/// The host read a menu of `kind` to warm up, of the file `item`, with a "Copy", 7-Zip's row, one
/// blocked for File Explorer, and `items`.
fn warmed(kind: &str, item_name: &str, items: Vec<ShellMenuEntry>) {
    const BLOCKED: &str = "{11111111-2222-3333-4444-555555555555}";
    let with_verb = |id, label: &str, verb: &str| ShellMenuEntry::Item {
        access: None,
        id,
        verb: Some(verb.into()),
        label: label.into(),
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    };
    let mut entries = vec![
        with_verb(90, "Copy", "copy"),
        with_verb(91, "Blocked one", BLOCKED),
        item(92, "Compress with 7-Zip"),
        ShellMenuEntry::Separator,
    ];
    entries.extend(items);
    let menu = crate::shell::ShellMenu {
        session: 1,
        entries,
        partial: false,
        filling: Vec::new(),
    };
    let blocked = [BLOCKED.trim_matches(['{', '}']).to_owned()];
    let path = Path::new(r"C:\warm").join(item_name);
    crate::explorer::learn_warmed_menu(kind, &path, menu, &blocked);
}

/// #2394: the first menu of a type of file nobody right-clicked yet has the items every file's
/// menu has, as the menus read ahead had them, and no empty rows. Once it is read, the rows of the
/// ones this type doesn't have go; one picked before that runs, wherever its row is by then.
#[gpui::test]
fn the_first_menu_of_a_type_opens_with_the_items_of_every_file(cx: &mut TestAppContext) {
    let sent = |items| ShellMenuEntry::Submenu {
        access: None,
        label: "Send to".into(),
        enabled: true,
        icon: None,
        children: items,
        lazy: None,
    };
    let common = || {
        let desktop = vec![item(93, "Desktop")];
        vec![item(94, "Sign item"), item(95, "Weigh it"), sent(desktop)]
    };
    warmed("*", "item", common());
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1), file("b.pack", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    *shell.extra_menu.lock() = vec![item(41, "Weigh it")];

    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let shown = rows(&view, cx);
    let first = at(&shown, "Compress with 7-Zip");
    // The name of the file it was read of isn't in it.
    assert_eq!(
        texts(&shown)[first..first + 5],
        [
            "Compress with 7-Zip",
            "—",
            "Sign …",
            "Weigh it",
            "Send to ›"
        ],
        "{shown:?}"
    );
    assert!(!texts(&shown).contains(&"Blocked one"), "{shown:?}");
    let_go(&shell, &go, &view, cx);
    let now = rows(&view, cx);
    assert!(!texts(&now).contains(&"Sign …"), "gone: {now:?}");
    for (label, _) in shown.iter().filter(|(label, _)| label != "Sign …") {
        assert!(texts(&now).contains(&label.as_str()), "{label}: {now:?}");
    }
    assert!(now[at(&now, "Weigh it")].1, "{now:?}");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // Its own items are known now.
    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    assert!(!texts(&rows(&view, cx)).contains(&"Sign …"));
    let_go(&shell, &go, &view, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let go = hold(&shell);
    right_click(&view, cx, Some(1));
    super::popup_menus::highlight_row(cx, "Weigh it");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.shell_invoked.lock().is_empty(), "not read yet");
    *shell.menu_gate.lock() = None;
    let _ = go.send(());
    wait_shell_in(cx, "it runs", || !shell.shell_invoked.lock().is_empty());
    assert_eq!(shell.shell_invoked.lock()[0].1, 41);
}

/// What a menu had is known for that kind of item, not for every file.
#[gpui::test]
fn each_kind_of_item_has_items_of_its_own(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1), file("b.pack", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    learn(&view, cx, 0);
    *shell.extra_menu.lock() = vec![item(40, "Unpack here")];
    learn(&view, cx, 1);

    let go = hold(&shell);
    right_click(&view, cx, Some(1));
    let pack = rows(&view, cx);
    assert!(texts(&pack).contains(&"Unpack here"), "{pack:?}");
    let_go(&shell, &go, &view, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    shell.extra_menu.lock().clear();
    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let text = rows(&view, cx);
    assert!(texts(&text).contains(&"Compress with 7-Zip"), "{text:?}");
    assert!(!texts(&text).contains(&"Unpack here"), "{text:?}");
    let_go(&shell, &go, &view, cx);
}

/// An item picked before it was read runs once it is, in the menu it was read in.
#[gpui::test]
fn an_item_picked_before_it_is_read_runs_then(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    learn(&view, cx, 0);

    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let waiting = rows(&view, cx);
    assert!(
        texts(&waiting).contains(&"Compress with 7-Zip"),
        "{waiting:?}"
    );
    super::popup_menus::highlight_row(cx, "Compress with 7-Zip");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.shell_invoked.lock().is_empty(), "not read yet");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_some()));
    *shell.menu_gate.lock() = None;
    let _ = go.send(());
    wait_shell_in(cx, "it runs", || !shell.shell_invoked.lock().is_empty());
    let invoked = shell.shell_invoked.lock().clone();
    assert_eq!(invoked.len(), 1, "{invoked:?}");
    assert_eq!(invoked[0].1, 1, "{invoked:?}");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
}

/// An item that isn't there this time stays where it was, greyed, and Enter on it runs nothing; one
/// that wasn't there the last time comes after the others. No row moves or becomes another one.
/// The menu after that has the new one in its place, and not the other.
#[gpui::test]
fn items_that_differ_this_time_move_no_row(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    *shell.extra_menu.lock() = vec![item(40, "Sign it"), item(41, "Weigh it")];
    learn(&view, cx, 0);

    *shell.extra_menu.lock() = vec![item(42, "Print it"), item(41, "Weigh it")];
    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let shown = rows(&view, cx);
    let (gone, last) = (at(&shown, "Sign it"), at(&shown, "Weigh it"));
    assert!(shown[gone].1 && shown[last].1, "{shown:?}");
    super::popup_menus::highlight_row(cx, "Sign it");
    let_go(&shell, &go, &view, cx);
    let now = rows(&view, cx);
    assert_eq!(texts(&now)[..=last], texts(&shown)[..=last], "none moved");
    assert!(!now[gone].1, "greyed: {now:?}");
    assert!(now[last].1, "{now:?}");
    assert_eq!(texts(&now)[last + 1..last + 3], ["—", "Print it"]);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.shell_invoked.lock().is_empty(), "nothing runs");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let next = rows(&view, cx);
    assert!(!texts(&next).contains(&"Sign it"), "{next:?}");
    assert_eq!(at(&next, "Print it") + 1, at(&next, "Weigh it"), "{next:?}");
    let_go(&shell, &go, &view, cx);
    assert_eq!(rows(&view, cx), next);
}

/// A command pinned to the top that isn't there this time stays at the top, greyed, and only
/// there: its place among the items, kept empty for it, doesn't fill with a second greyed row.
#[gpui::test]
fn a_pinned_item_that_is_gone_is_greyed_at_the_top_only(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    *shell.extra_menu.lock() = vec![item(40, "Sign it"), item(41, "Weigh it")];
    learn(&view, cx, 0);
    super::menu_parts::pin_known(cx, &[("Sign it", "verb:sign")]);

    *shell.extra_menu.lock() = vec![item(41, "Weigh it")];
    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let shown = rows(&view, cx);
    let pinned = at(&shown, "Sign it");
    let_go(&shell, &go, &view, cx);
    let now = rows(&view, cx);
    assert_eq!(texts(&now), texts(&shown), "no row came, went or moved");
    assert!(!now[pinned].1, "greyed: {now:?}");
    let times = texts(&now).iter().filter(|t| **t == "Sign it").count();
    assert_eq!(times, 1, "{now:?}");
}

/// An item Settings left out isn't in the main menu: not while it opens with the items it had, not
/// once they are read, and no row moves for it. Pinned, it isn't drawn where it was put, and its
/// source isn't asked for it. With Shift held it is there, as Arke's rows turned off are.
#[gpui::test]
fn an_item_left_out_in_settings_is_not_in_the_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    *shell.extra_menu.lock() = vec![item(40, "Sign it"), item(41, "Weigh it")];
    let source = crate::shell::MenuHandler {
        key: "*".into(),
        clsid: String::new(),
        name: "sign".into(),
        kind: crate::shell::HandlerKind::Verb { extended: false },
        parent: None,
    };
    let offered = vec![item(1, "Sign it")];
    shell.extensions.lock().push((source, offered));
    learn(&view, cx, 0);
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let mut left = rows(&view, cx);
    left.remove(at(&left, "Sign it"));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let hide = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(|st| st.menu_hidden = vec!["item:Sign it".to_owned()], cx);
            });
        });
    };

    hide(cx);
    for pinned in [false, true] {
        if pinned {
            super::menu_parts::pin_known(cx, &[("Sign it", "verb:sign")]);
            shell.extensions_read.lock().clear();
        }
        let go = hold(&shell);
        right_click(&view, cx, Some(0));
        assert_eq!(rows(&view, cx), left, "as it opens, pinned: {pinned}");
        let_go(&shell, &go, &view, cx);
        assert_eq!(rows(&view, cx), left, "once read, pinned: {pinned}");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(shell.extensions_read.lock().is_empty());
    }

    // Its pin in the whole menu shows it again.
    view.update(cx, |v, cx| v.toggle_shell_pin("Sign it", cx));
    let (hidden, pinned) = cx.update(|_, cx| {
        let s = &crate::settings::SettingsStore::global(cx).read(cx).settings;
        (s.menu_hidden.clone(), s.menu_pinned.clone())
    });
    assert!(hidden.is_empty());
    assert_eq!(pinned, ["Sign it"]);

    hide(cx);
    cx.simulate_modifiers_change(gpui::Modifiers::shift());
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let all = rows(&view, cx);
    assert!(texts(&all).contains(&"Sign it"), "{all:?}");
}

/// #2445: two programs' commands of one name. Pinning takes one of them to the top and leaves
/// the other in the menu, and the pin stays on its command when their order changes.
#[gpui::test]
fn a_pin_takes_one_of_two_commands_of_one_name(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    let export = |id: u32, verb: &str| ShellMenuEntry::Item {
        id,
        verb: Some(verb.into()),
        label: "Export".into(),
        access: None,
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    };
    // The exports in the menu, top first: the first one is the pinned row.
    let exports = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        let commands = view.update(cx, |v, _| {
            let menu = v.context_menu.open.as_ref()?;
            Some(menu.commands())
        });
        (commands.unwrap_or_default().into_iter())
            .filter(|c| matches!(c, MenuCommand::Shell(17 | 42)))
            .collect::<Vec<_>>()
    };
    // Pinned before verbs were noted: on the first of the two.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.menu_pinned = vec!["Export".to_owned()], cx);
        });
    });

    *shell.extra_menu.lock() = vec![export(17, "a.export"), export(42, "b.export")];
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    assert_eq!(
        exports(&view, cx),
        [MenuCommand::Shell(17), MenuCommand::Shell(42)]
    );

    // The pin on the other one moves there.
    view.update(cx, |v, cx| {
        v.toggle_row_pin("Export", Some("b.export"), cx);
    });
    assert_eq!(
        exports(&view, cx),
        [MenuCommand::Shell(42), MenuCommand::Shell(17)]
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    *shell.extra_menu.lock() = vec![export(42, "b.export"), export(17, "a.export")];
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    assert_eq!(
        exports(&view, cx),
        [MenuCommand::Shell(42), MenuCommand::Shell(17)]
    );
}

/// #3054: two items of one program that differ only in the type of file they make, which have no
/// verb. Pinning one lit both pins, and the pin of the other took the first one away.
#[gpui::test]
fn items_that_make_another_type_of_file_are_pinned_apart(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    let add = |id: u32, label: &str| ShellMenuEntry::Item {
        id,
        verb: None,
        label: label.into(),
        access: None,
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    };
    let (zip, seven) = ("Add to \"a.zip\"", "Add to \"a.7z\"");
    *shell.extra_menu.lock() = vec![add(17, zip), add(42, seven)];
    let above = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        let more = format!("{} ›", t!("menu.more_options"));
        let rows = menu_labels(view, cx).unwrap_or_default();
        (rows.into_iter().take_while(|row| *row != more))
            .filter(|row| row.starts_with("Add to \""))
            .collect::<Vec<_>>()
    };
    let read = |v: &Explorer| {
        let menu = v.context_menu.open.as_ref();
        menu.is_some_and(|m| m.shell_state().0)
    };
    // The pin beside the row under "More options".
    let toggle = |view: &Entity<Explorer>, cx: &mut VisualTestContext, label: &str| {
        view.update(cx, |v, cx| {
            let menu = v.context_menu.open.as_ref();
            let key = menu.and_then(|m| m.pin_of(label)).expect("the row");
            v.toggle_row_pin(&key, None, cx);
        });
    };

    right_click(&view, cx, Some(0));
    wait_until(cx, &view, "the whole menu", read);
    toggle(&view, cx, zip);
    assert_eq!(above(&view, cx), [zip]);
    toggle(&view, cx, seven);
    assert_eq!(above(&view, cx), [zip, seven]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    right_click(&view, cx, Some(0));
    wait_until(cx, &view, "the whole menu", read);
    assert_eq!(above(&view, cx), [zip, seven], "in the next menu too");
    toggle(&view, cx, zip);
    assert_eq!(above(&view, cx), [seven], "only its own pin");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    right_click(&view, cx, Some(0));
    wait_until(cx, &view, "the whole menu", read);
    assert_eq!(above(&view, cx), [seven]);
}

/// Clicks row `ix` of the open menu with the mouse.
pub(super) fn click_row(view: &Entity<Explorer>, cx: &mut VisualTestContext, ix: usize) {
    let popup = view.update(cx, |v, _| {
        let menu = v.context_menu.open.as_ref();
        menu.and_then(|m| m.popup_for_test(0))
    });
    let (window, _) = popup.expect("the menu has a window");
    let mut menu = VisualTestContext::from_window(window, &cx.cx);
    menu.run_until_parked();
    let row: &'static str = format!("menu-row-0-{ix}").leak();
    let at = menu.debug_bounds(row).expect("the row is drawn").center();
    menu.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
}

/// A row that just came under the pointer can't be clicked for a moment: the click was meant for
/// what was there before.
#[gpui::test]
fn a_click_on_a_row_that_just_came_does_nothing(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    learn(&view, cx, 0);

    *shell.extra_menu.lock() = vec![item(40, "Sign it")];
    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let_go(&shell, &go, &view, cx);
    let now = rows(&view, cx);
    let new = at(&now, "Sign it");
    click_row(&view, cx, new);
    let open = view.update(cx, |v, _| v.context_menu.open.is_some());
    assert!(open, "the click does nothing");
    assert!(shell.shell_invoked.lock().is_empty());

    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    click_row(&view, cx, new);
    wait_shell_in(cx, "it runs", || !shell.shell_invoked.lock().is_empty());
    assert_eq!(shell.shell_invoked.lock()[0].1, 40);
}

/// A command only some files have (#325) isn't drawn before it is read once it was found missing:
/// it comes after the others, until it has been there a few times in a row.
#[gpui::test]
fn an_item_only_some_files_have_is_not_shown_early(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    let signs = || vec![item(40, "Sign it")];
    *shell.extra_menu.lock() = signs();
    learn(&view, cx, 0);
    shell.extra_menu.lock().clear();
    learn(&view, cx, 0);
    *shell.extra_menu.lock() = signs();

    // Whether it is in the menu before it is read, and then.
    let mut shown = Vec::new();
    for _ in 0..4 {
        let go = hold(&shell);
        right_click(&view, cx, Some(0));
        let early = rows(&view, cx);
        assert!(texts(&early).contains(&"Compress with 7-Zip"), "{early:?}");
        let_go(&shell, &go, &view, cx);
        let read = rows(&view, cx);
        assert!(texts(&read).contains(&"Sign it"), "{read:?}");
        shown.push(texts(&early).contains(&"Sign it"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    assert_eq!(shown, [false, false, false, true]);
}

/// A label that names the file (#325) is there without the name until it is read: another file's is
/// never shown.
#[gpui::test]
fn a_files_name_in_a_label_is_not_shown_for_another(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("april.txt", 1), file("may.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    let names = |name: &str| {
        vec![
            item(40, &format!("Pack into \"{name}.pack\"")),
            item(41, &format!("Send {name}.txt on")),
        ]
    };
    *shell.extra_menu.lock() = names("april");
    learn(&view, cx, 0);
    *shell.extra_menu.lock() = names("may");
    let go = hold(&shell);
    right_click(&view, cx, Some(1));
    let early = rows(&view, cx);
    assert!(!texts(&early).iter().any(|t| t.contains("april")));
    let (pack, send) = (at(&early, "Pack into \"…\""), at(&early, "Send … on"));
    let_go(&shell, &go, &view, cx);
    let read = rows(&view, cx);
    assert_eq!(at(&read, "Pack into \"may.pack\""), pack);
    assert_eq!(at(&read, "Send may.txt on"), send);
    assert_eq!(read.len(), early.len(), "{read:?}");
}

/// A submenu is there before it is read too: opened by then, it says it is loading, and has its
/// rows once they come, without closing.
#[gpui::test]
fn a_submenu_opened_before_it_is_read_fills(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    learn(&view, cx, 0);
    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    let early = rows(&view, cx);
    assert!(texts(&early).contains(&"Send to ›"), "{early:?}");
    super::popup_menus::highlight_row(cx, "Send to");
    cx.simulate_keystrokes("right");
    let inside = |cx: &mut VisualTestContext| {
        view.update(cx, |v, _| {
            v.context_menu.open.as_ref().map(|m| m.labels_at(1))
        })
    };
    assert_eq!(inside(cx), Some(vec![t!("menu.loading").into_owned()]));
    let_go(&shell, &go, &view, cx);
    let targets = vec!["Desktop".to_owned(), "Mail recipient".to_owned()];
    assert_eq!(inside(cx), Some(targets));
    // The keyboard was in it: its first row is picked.
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "it runs", || !shell.shell_invoked.lock().is_empty());
    assert_eq!(shell.shell_invoked.lock()[0].1, 2);
}

/// With the switch off the same goes for "More options": opened before the items are read, it has
/// them as they were the last time instead of "Loading…".
#[gpui::test]
fn more_options_opens_with_the_items_it_had(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    learn(&view, cx, 0);
    let go = hold(&shell);
    right_click(&view, cx, Some(0));
    super::popup_menus::highlight_row(cx, &t!("menu.more_options"));
    cx.simulate_keystrokes("right");
    let inside = |cx: &mut VisualTestContext| {
        view.update(cx, |v, _| {
            v.context_menu.open.as_ref().map(|m| m.labels_at(1))
        })
    };
    let items = vec![
        "Compress with 7-Zip".to_owned(),
        "—".to_owned(),
        "Send to ›".to_owned(),
    ];
    assert_eq!(inside(cx), Some(items));
    // Its first row has the keyboard, and runs once it is read.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.shell_invoked.lock().is_empty(), "not read yet");
    *shell.menu_gate.lock() = None;
    let _ = go.send(());
    wait_shell_in(cx, "it runs", || !shell.shell_invoked.lock().is_empty());
    assert_eq!(shell.shell_invoked.lock()[0].1, 1);
}

/// A packaged app's command that Windows' own menu leaves out (#809) is read on its own and comes
/// last. The next menu has it from the start too, and it doesn't go when the rest is read first.
#[gpui::test]
fn a_command_read_on_its_own_keeps_its_place(cx: &mut TestAppContext) {
    const SCANNER: &str = "{11111111-2222-3333-4444-999999999999}";
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.packaged_types.lock() = vec![(SCANNER.into(), vec![".txt".into()])];
    shell.extensions.lock().push((
        crate::shell::MenuHandler::command(SCANNER),
        vec![item(1, "Scan it")],
    ));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    let scans = |v: &Explorer| {
        let menu = v.context_menu.open.as_ref();
        menu.is_some_and(|m| m.more_options_command("Scan it").is_some())
    };
    right_click(&view, cx, Some(0));
    wait_until(cx, &view, "the command is in", scans);
    cx.run_until_parked();
    let before = rows(&view, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // This time the rest is in first.
    let (go, gate) = flume::unbounded();
    *shell.part_gate.lock() = Some(gate);
    right_click(&view, cx, Some(0));
    assert_eq!(rows(&view, cx), before, "there from the start");
    whole_in(&view, cx);
    cx.run_until_parked();
    assert_eq!(rows(&view, cx), before, "still there");
    *shell.part_gate.lock() = None;
    let _ = go.send(());
    wait_until(cx, &view, "the command is read", |v| {
        let menu = v.context_menu.open.as_ref();
        menu.is_some_and(|m| m.parts_read() == 1)
    });
    cx.run_until_parked();
    assert_eq!(rows(&view, cx), before, "once, and in its place");
}

/// #2538: with every item of the other programs turned off, nothing stands for them in the main
/// menu, no words and no second line. "More options", opened on purpose, still says it.
#[gpui::test]
fn nothing_is_said_where_there_are_no_other_items(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, true);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            let off = ["Compress with 7-Zip", "Send to"].map(|name| format!("item:{name}"));
            s.update(|st| st.menu_hidden = off.into(), cx);
        });
    });
    // The first menu doesn't know them, the second one does from the start.
    for _ in 0..2 {
        right_click(&view, cx, Some(0));
        whole_in(&view, cx);
        cx.run_until_parked();
        let labels = menu_labels(&view, cx).unwrap_or_default();
        assert!(
            !labels.contains(&t!("menu.no_more_options").into_owned()),
            "{labels:?}"
        );
        let props = labels.iter().position(|l| *l == *t!("menu.properties"));
        let after = &labels[props.expect("Arke's own rows are there") + 1..];
        assert!(
            matches!(after, [line, buttons] if line == "—" && buttons.starts_with('[')),
            "{labels:?}"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

/// The old line at the end of "More options" is not there once the items are in the main menu.
#[gpui::test]
fn no_pin_line_without_a_more_options_row(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    expand(cx, None, false);
    right_click(&view, cx, Some(0));
    whole_in(&view, cx);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(
        !labels.contains(&t!("menu.pin_hint").into_owned()),
        "{labels:?}"
    );
}
