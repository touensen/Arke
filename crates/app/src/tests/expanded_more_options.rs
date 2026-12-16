//! GPUI tests for the "show More options in the menu itself" switch (`explorer/menu/windows_menu.rs`):
//! the Windows menu's items in the main menu in place of the "More options" row, empty rows that
//! hold their place while they are read, and the strip about pins, shown once.

use super::*;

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
