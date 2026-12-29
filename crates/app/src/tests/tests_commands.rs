// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the command palette (Ctrl+Shift+P) and the Keyboard shortcuts settings
//! (`commands.rs`, `palette.rs`, `workspace/settings_panel/shortcuts.rs`).

use std::collections::BTreeSet;

use super::*;
use crate::commands::{COMMANDS, Overrides};
use crate::palette::LocationPalette;
use crate::settings::SettingsStore;

/// A window on `C:\a\sub`, which has a parent to go up to.
fn start(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("sub")]);
    fs.insert_many(r"C:\a\sub", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a\sub");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a\sub"));
    (ws, cx)
}

fn palette(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<LocationPalette> {
    ws.update(cx, |ws, _| ws.palette.open.as_ref().map(|(p, _)| p.clone()))
        .expect("the palette should be open")
}

fn labels(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    let palette = palette(ws, cx);
    palette.update(cx, |p, _| p.row_labels())
}

fn shortcuts(cx: &mut VisualTestContext) -> Overrides {
    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .shortcuts
            .clone()
    })
}

fn current(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> PathBuf {
    ws.update(cx, |ws, cx| {
        ws.active_view()
            .read(cx)
            .current_path()
            .map_or_default(Path::to_path_buf)
    })
}

/// Settings › Keyboard shortcuts, narrowed to the rows matching `query`.
fn open_shortcuts(cx: &mut VisualTestContext, query: &str) {
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.shortcuts"));
    cx.run_until_parked();
    click(cx, "shortcuts-search");
    cx.simulate_input(query);
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    click_named(cx, selector.to_owned());
}

fn click_named(cx: &mut VisualTestContext, selector: String) {
    // Selectors are static strings; a few leaked ones in a test are harmless.
    let selector: &'static str = Box::leak(selector.into_boxed_str());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// The command whose new keys are awaited, as a screen reader reads its row ("Go up, press the
/// keys"), and whether the keys pressed are taken: the row says by what first, and Swap or "Use
/// here" is offered.
fn recording(cx: &mut VisualTestContext) -> Option<(&'static str, bool)> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let waiting = format!(", {}", t!("shortcuts.press"));
    let name = screen
        .with_role("ListItem")
        .find_map(|n| n.label().strip_suffix(waiting.as_str()))?;
    let (id, says_more) = COMMANDS
        .iter()
        .find_map(|c| {
            let more = name.strip_prefix(&c.plain_label())?;
            (more.is_empty() || more.starts_with(", ")).then_some((c.id, !more.is_empty()))
        })
        .unwrap_or_else(|| panic!("{name:?} is a command"));
    let choices = [t!("shortcuts.swap"), t!("shortcuts.take")];
    let taken = screen
        .with_role("Button")
        .any(|n| choices.iter().any(|c| n.label() == *c));
    assert_eq!(says_more, taken, "{name:?}");
    Some((id, taken))
}

/// Every default key runs its command in each place it is bound in: none is written in a way that
/// can't be read, and no key bound elsewhere (`bind_fixed`) is the same one in the same place.
#[gpui::test]
fn every_default_key_runs_its_command(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        let map = map.borrow();
        let mut seen = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for command in COMMANDS {
            assert!(ids.insert(command.id), "{} is listed twice", command.id);
            let bindings = command.default_bindings();
            // Registered with the system, not bound in the key map (`global_hotkey.rs`).
            if command.global {
                assert!(bindings.is_empty(), "{} has a key", command.id);
                continue;
            }
            for &(key, place) in &bindings {
                let mut contexts = vec!["Workspace"];
                match place {
                    "Workspace" => {}
                    // The page's items have a context of their own on the same element.
                    "RecycleBin" => contexts.push("RecycleBin RecycleItems"),
                    place => contexts.push(place),
                }
                let contexts: Vec<gpui::KeyContext> = contexts
                    .into_iter()
                    .map(|c| gpui::KeyContext::parse(c).unwrap())
                    .collect();
                let pressed = gpui::Keystroke::parse(key).unwrap();
                let (run, _) = map.bindings_for_input(&[pressed], &contexts);
                assert_eq!(run.len(), 1, "{key} in {place} is one command's");
                assert!(
                    run[0].action().partial_eq(&*command.action()),
                    "{key} in {place} runs {}",
                    command.id
                );
            }
            assert_eq!(
                map.bindings_for_action(&*command.action()).count(),
                bindings.len(),
                "{} is bound somewhere else too",
                command.id
            );
            for key in command.default_keys() {
                assert_eq!(
                    crate::commands::canonical(key).as_deref(),
                    Some(*key),
                    "{key} is not written the way keys are stored"
                );
                assert!(seen.insert(*key), "{key} is the default of two commands");
            }
        }
    });
}

/// `ctrl-pagedown` as the keyboard guide writes it: "Ctrl+Page Down".
fn as_in_the_guide(chord: &str) -> String {
    let mut out = String::new();
    let mut rest = chord;
    for (prefix, name) in [("ctrl-", "Ctrl+"), ("alt-", "Alt+"), ("shift-", "Shift+")] {
        if let Some(after) = rest.strip_prefix(prefix) {
            out.push_str(name);
            rest = after;
        }
    }
    let key = match rest {
        "pageup" => "Page Up",
        "pagedown" => "Page Down",
        "back" => "Browser Back",
        "forward" => "Browser Forward",
        "+" => "numpad plus",
        _ => "",
    };
    if key.is_empty() {
        let mut letters = rest.chars();
        out.extend(letters.next().into_iter().flat_map(char::to_uppercase));
        out.push_str(letters.as_str());
    } else {
        out.push_str(key);
    }
    out
}

/// docs/keyboard.md has every default key in the first column of one of its tables, written out in
/// full ("Ctrl+Shift+1", not "1" after another key), so it can be found there. Keys that share a
/// row have a comma, "or" or a middle dot between them.
#[test]
fn the_keyboard_guide_has_every_default_key() {
    let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/keyboard.md");
    let guide = std::fs::read_to_string(guide).unwrap();
    let listed: BTreeSet<&str> = guide
        .lines()
        .filter_map(|line| line.strip_prefix("| ")?.split(" | ").next())
        .flat_map(|keys| keys.split(" or "))
        .flat_map(|keys| keys.split(" · "))
        .flat_map(|keys| keys.split(", "))
        .map(str::trim)
        .collect();
    let mut missing = Vec::new();
    for command in COMMANDS {
        let also = command.also_keys();
        for key in command.default_keys().iter().copied().chain(also) {
            let written = as_in_the_guide(key);
            if !listed.contains(written.as_str()) {
                missing.push(format!("{written} ({})", command.id));
            }
        }
    }
    assert!(missing.is_empty(), "not in the guide: {missing:?}");
}

#[test]
fn every_command_is_named_in_every_language() {
    for command in COMMANDS {
        let key = format!("cmd.{}", command.id);
        for locale in arke_lang::codes() {
            let name = t!(&key, locale = locale).into_owned();
            assert_ne!(name, key, "{key} has no {locale} name");
        }
    }
}

/// #1627: a web page's address in the "Go to folder" box opens in the browser too.
#[gpui::test]
fn a_web_address_in_the_palette_opens_in_the_browser(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    let tabs = ws.read_with(cx, |ws, _| ws.tab_views().count());
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_input("https://example.com/a?b=1");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let opened = cx.update(|_, cx| crate::workspace::update_page::opened_urls_for_test(cx));
    assert_eq!(opened, ["https://example.com/a?b=1"]);
    ws.read_with(cx, |ws, _| {
        assert!(ws.palette.open.is_none());
        assert_eq!(ws.tab_views().count(), tabs, "no tab for it");
    });
}

#[gpui::test]
fn ctrl_shift_p_searches_commands_and_enter_runs_one(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    let palette_entity = palette(&ws, cx);
    assert!(palette_entity.update(cx, |p, _| p.is_commands()));
    assert_eq!(labels(&ws, cx).len(), 10, "all commands, the first page");

    // Fuzzy search by name, with each command's key.
    cx.simulate_input("clse tab");
    cx.run_until_parked();
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.close_tab").into_owned())
    );
    let shown = palette_entity.update(cx, |p, _| p.row_shortcuts());
    assert_eq!(shown.first(), Some(&Some("Ctrl+W".to_owned())));

    // Enter runs it in the window: "New tab here" opens a tab beside this one.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(ws.update(cx, |ws, _| ws.palette.open.is_none()));
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("new tab here");
    cx.run_until_parked();
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.new_tab").into_owned())
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(ws.update(cx, |ws, _| ws.palette.open.is_none()));
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn commands_run_in_the_active_pane(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    assert!(!cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.show_hidden));
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("hidden files");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.show_hidden));

    // Up one level goes up in the pane that was active.
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("up one level");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
}

#[gpui::test]
fn recent_commands_come_first_and_a_typed_greater_than_switches(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("refresh");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let recent = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .recent_commands
            .clone()
    });
    assert_eq!(recent, ["refresh"]);

    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.refresh").into_owned())
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Ctrl+T is the folder box; ">" in it turns it into the command box, and deleting the ">"
    // turns it back.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    assert!(!palette(&ws, cx).update(cx, |p, _| p.is_commands()));
    cx.simulate_input(">");
    cx.run_until_parked();
    assert!(palette(&ws, cx).update(cx, |p, _| p.is_commands()));
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.refresh").into_owned())
    );
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert!(!palette(&ws, cx).update(cx, |p, _| p.is_commands()));

    // Ctrl+Shift+P in the open folder box switches it too.
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    assert!(palette(&ws, cx).update(cx, |p, _| p.is_commands()));
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_recorded_key_is_stored_and_works_at_once(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-key-go_up");
    assert_eq!(recording(cx), Some(("go_up", false)));

    // A bare letter would be typing; it is not taken, and recording goes on.
    cx.simulate_keystrokes("u");
    assert_eq!(recording(cx), Some(("go_up", false)));
    assert!(shortcuts(cx).is_empty());

    cx.simulate_keystrokes("ctrl-shift-u");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);
    assert_eq!(
        shortcuts(cx),
        Overrides::from([("go_up".to_owned(), vec!["ctrl-shift-u".to_owned()])])
    );

    // The folder keys work over Settings: the new key goes up, the old one no longer does.
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    assert_eq!(current(&ws, cx), PathBuf::from(r"C:\a\sub"));
    cx.simulate_keystrokes("ctrl-shift-u");
    // The folder loads on its own thread.
    let deadline = Instant::now() + Duration::from_secs(20);
    while current(&ws, cx) != Path::new(r"C:\a") && Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let page = shown_page(cx);
    let up = cx.update(|_, cx| {
        let map = cx.key_bindings();
        map.borrow()
            .bindings_for_input(
                &[gpui::Keystroke::parse("ctrl-shift-u").unwrap()],
                &[
                    gpui::KeyContext::parse("Workspace").unwrap(),
                    gpui::KeyContext::parse("SettingsPage").unwrap(),
                ],
            )
            .0
            .len()
    });
    assert_eq!(
        (current(&ws, cx), page, up),
        (PathBuf::from(r"C:\a"), None, 1)
    );
    // Settings is a tab of its own: it closed, and the folder tab under it went up.
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));

    // The palette shows the new key.
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("up one level");
    cx.run_until_parked();
    let shown = palette(&ws, cx).update(cx, |p, _| p.row_shortcuts());
    assert_eq!(shown.first(), Some(&Some("Ctrl+Shift+U".to_owned())));
}

/// Waits for the folder to be `path` (folders load on their own thread).
fn wait_for_folder(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while current(ws, cx) != Path::new(path) && Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// #883: Windows reports Ctrl+Shift+- as the key `_` with no Shift. That is what is stored (the
/// key map matches it that way) and it fires; what is shown is the keys pressed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_recorded_shifted_symbol_is_stored_as_the_keyboard_reports_it_and_fires(
    cx: &mut TestAppContext,
) {
    let (ws, cx) = start(cx);
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-key-go_up");
    cx.simulate_keystrokes("ctrl-_");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);
    assert_eq!(
        shortcuts(cx),
        Overrides::from([("go_up".to_owned(), vec!["ctrl-_".to_owned()])])
    );
    cx.simulate_keystrokes("ctrl-_");
    wait_for_folder(&ws, cx, r"C:\a");
    assert_eq!(current(&ws, cx), PathBuf::from(r"C:\a"));
}

/// #2768: Tab can be a shortcut like any other key. It is another command's by default, which the
/// choice says; there Tab goes to the buttons, as it does everywhere.
#[gpui::test]
fn tab_can_be_recorded(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-key-go_up");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(recording(cx), Some(("go_up", true)), "asked about");
    cx.simulate_keystrokes("tab shift-tab");
    cx.run_until_parked();
    assert_eq!(recording(cx), Some(("go_up", true)), "still asked about");
    assert!(shortcuts(cx).is_empty());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);

    // Free once its command has another key.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            let keys = vec!["f9".to_owned()];
            store.update(
                |s| _ = s.shortcuts.insert("focus_next_stop".to_owned(), keys),
                cx,
            );
        });
    });
    cx.run_until_parked();
    click(cx, "shortcut-key-go_up");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);
    assert_eq!(shortcuts(cx)["go_up"], ["tab"]);
}

/// #883: a letter with Ctrl+Shift is recorded and shown as before.
#[gpui::test]
fn a_recorded_shifted_letter_is_unchanged(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-key-go_up");
    // A free letter (Ctrl+Shift+N is New folder's, which would ask about the clash instead).
    cx.simulate_keystrokes("ctrl-shift-u");
    cx.run_until_parked();
    assert_eq!(
        shortcuts(cx),
        Overrides::from([("go_up".to_owned(), vec!["ctrl-shift-u".to_owned()])])
    );
    let shown = cx.update(|_, cx| crate::commands::display("ctrl-shift-u", cx));
    assert_eq!(shown, "Ctrl+Shift+U");
}

/// #883: a key saved before the fix, `ctrl-_`, is read as it was and still fires.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_saved_shifted_symbol_key_still_loads_and_fires(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| crate::commands::assign(&mut s.shortcuts, "go_up", None, "ctrl-_", false),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        crate::commands::canonical("ctrl-_").as_deref(),
        Some("ctrl-_")
    );
    cx.simulate_keystrokes("ctrl-_");
    wait_for_folder(&ws, cx, r"C:\a");
    assert_eq!(current(&ws, cx), PathBuf::from(r"C:\a"));
}

#[gpui::test]
fn a_command_is_found_by_its_second_key(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    // Next tab is Ctrl+Tab and Ctrl+PageDown; the search finds it by either.
    open_shortcuts(cx, "pagedown");
    assert!(
        cx.debug_bounds("shortcut-key-next_tab").is_some(),
        "Next tab should be listed for its second key"
    );
}

#[gpui::test]
fn escape_stops_recording_and_changes_nothing(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-key-go_up");
    assert!(recording(cx).is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);
    assert!(shortcuts(cx).is_empty());
    // Settings is still open: Esc only ended the recording.
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));
}

/// How many keys are bound to Go up (Backspace in the list is not one that can be changed).
fn go_up_keys(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        map.borrow()
            .bindings_for_action(&crate::explorer::GoUp)
            .filter(|b| b.keystrokes()[0].unparse(gpui::OperatingSystem::Windows) != "backspace")
            .count()
    })
}

/// #604: the "×" of a row clears the command's key; Reset and Reset all bring it back. (Backspace
/// used to do it while recording; it is a key to record now, #881 #891.)
#[gpui::test]
fn the_cross_clears_a_key_and_reset_brings_it_back(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    // The default key, once for each page it works on.
    let default = go_up_keys(cx);
    assert!(default > 0);
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-clear-go_up");
    assert_eq!(recording(cx), None);
    assert_eq!(
        shortcuts(cx),
        Overrides::from([("go_up".to_owned(), Vec::new())])
    );
    assert_eq!(go_up_keys(cx), 0);

    // The command shows no key ("Not set" in the row, nothing in the palette).
    let shown = cx.update(|_, cx| {
        let overrides = SettingsStore::global(cx)
            .read(cx)
            .settings
            .shortcuts
            .clone();
        crate::commands::shown_key(crate::commands::find("go_up").unwrap(), &overrides, cx)
    });
    assert_eq!(shown, None);

    // The old key no longer goes up.
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    assert_eq!(current(&ws, cx), PathBuf::from(r"C:\a\sub"));

    // Reset gives the default back.
    click(cx, "shortcut-reset-go_up");
    assert!(shortcuts(cx).is_empty());
    assert_eq!(go_up_keys(cx), default);

    // Clear again, then Reset all.
    click(cx, "shortcut-clear-go_up");
    assert_eq!(go_up_keys(cx), 0);
    click(cx, "shortcuts-reset-all");
    assert!(shortcuts(cx).is_empty());
    assert_eq!(go_up_keys(cx), default);
}

/// Another keyboard layout binds every key again, the user's own among them: a cleared key stays
/// cleared and a changed one changed. (The test platform has one layout, so this calls what a
/// change of layout calls.)
#[gpui::test]
fn another_keyboard_layout_binds_the_same_keys_again(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    let changed = Overrides::from([
        ("go_up".to_owned(), Vec::new()),
        ("refresh".to_owned(), vec!["ctrl-alt-j".to_owned()]),
    ]);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.shortcuts = changed, cx);
        });
    });
    cx.run_until_parked();
    let bound = |cx: &mut VisualTestContext| -> Vec<(String, String)> {
        cx.update(|_, cx| {
            let map = cx.key_bindings();
            let map = map.borrow();
            map.bindings()
                .map(|b| {
                    let key = b.keystrokes()[0].unparse(gpui::OperatingSystem::Windows);
                    (b.action().name().to_owned(), key)
                })
                .collect()
        })
    };
    let before = bound(cx);
    assert!(before.iter().any(|(_, key)| key == "ctrl-alt-j"));
    assert!(before.iter().any(|(_, key)| key == "ctrl-shift-6"));

    // As if the layout they were loaded with were gone.
    cx.update(|_, cx| {
        cx.clear_key_bindings();
        crate::commands::rebind(cx);
    });
    assert_eq!(bound(cx), before);
    assert_eq!(go_up_keys(cx), 0, "a key taken away stays away");
}

/// #508: Space opening Quick Look is the key of a command in the list, so clearing it turns the
/// key off, and Reset brings it back.
#[gpui::test]
fn clearing_the_quick_look_key_stops_space_opening_it(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let open = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.quick_look.open);
    cx.simulate_keystrokes("down space");
    assert!(open(cx), "Space opens Quick Look by default");
    cx.simulate_keystrokes("space");
    assert!(!open(cx), "and closes it");
    cx.simulate_keystrokes("shift-space");
    assert!(
        open(cx),
        "Shift+Space opens it too, as before it was a command"
    );
    cx.simulate_keystrokes("space");
    assert!(!open(cx));

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| crate::commands::clear(&mut st.shortcuts, "quick_look"),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    assert!(!open(cx), "no key: Space only selects");

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.shortcuts.clear(), cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    assert!(open(cx), "the default key is back");
}

/// #881 #891: Backspace is recorded like any other key (Shift+Backspace is not one); given to
/// another command it is no longer Go up's key in the list.
#[gpui::test]
fn backspace_is_recorded_as_a_key(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "Back");
    click(cx, "shortcut-key-go_back");
    // Shift+Backspace cannot be a shortcut, so it is ignored and recording goes on.
    cx.simulate_keystrokes("shift-backspace");
    assert_eq!(recording(cx), Some(("go_back", false)));
    assert!(shortcuts(cx).is_empty());
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);
    assert_eq!(
        shortcuts(cx),
        Overrides::from([("go_back".to_owned(), vec!["backspace".to_owned()])])
    );
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        let keys: BTreeSet<String> = map
            .borrow()
            .bindings_for_action(&crate::explorer::GoUp)
            .map(|b| b.keystrokes()[0].unparse(gpui::OperatingSystem::Windows))
            .collect();
        assert_eq!(keys, BTreeSet::from(["alt-up".to_owned()]));
    });
}

/// The rows of the shortcuts list as a screen reader meets them: the node and name of each item
/// of the list, in order; `None` when the page has no such list.
fn shortcut_items(cx: &mut VisualTestContext) -> Option<Vec<(accesskit::NodeId, String)>> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let list = screen
        .with_role("List")
        .find(|n| n.label() == t!("settings.shortcuts"))?;
    Some(
        list.children()
            .into_iter()
            .filter(|n| n.role() == "ListItem")
            .map(|n| (n.id(), n.label().to_owned()))
            .collect(),
    )
}

/// What a screen reader reads as the one with the keyboard now.
fn read_focus(cx: &mut VisualTestContext) -> Option<String> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .focused()
        .map(|n| n.label().to_owned())
}

/// #881: the commands are a list for a screen reader, each item named by the command and its keys
/// (or that it has none), and it follows the keys as they change.
#[gpui::test]
fn the_shortcuts_are_a_list_of_commands_and_their_keys(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "up one");
    let items = shortcut_items(cx).expect("the page is a list");
    let go_up = COMMANDS.iter().find(|c| c.id == "go_up").unwrap();
    let name = |keys: &str| format!("{}, {keys}", go_up.plain_label());
    let (_, label) = items
        .iter()
        .find(|(_, label)| label.starts_with(&format!("{}, ", go_up.plain_label())))
        .unwrap_or_else(|| panic!("Go up is an item of the list: {items:?}"));
    assert_ne!(label, &name(&t!("shortcuts.none")), "its keys are told");
    assert_ne!(label, &name(&t!("shortcuts.press")));

    click(cx, "shortcut-clear-go_up");
    let items = shortcut_items(cx).expect("the list is still there");
    assert!(
        items
            .iter()
            .any(|(_, label)| *label == name(&t!("shortcuts.none"))),
        "no keys now: {items:?}"
    );
}

/// #2397: Ctrl+T is called what the "+" button is, on the Shortcuts page and in the palette, as
/// what both do is chosen in Settings; the command without a key is called something else.
#[gpui::test]
fn ctrl_t_is_named_as_the_plus_button(cx: &mut TestAppContext) {
    use crate::settings::NewTabAction;
    let (ws, cx) = start(cx);
    let label = |id: &str, cx: &mut VisualTestContext| {
        let command = COMMANDS.iter().find(|c| c.id == id).expect("a command");
        cx.update(|_, cx| command.label(cx))
    };
    for (action, name) in [
        (NewTabAction::GoToFolder, t!("cmd.go_to_folder")),
        (NewTabAction::Home, t!("sidebar.new_tab")),
        (NewTabAction::CurrentFolder, t!("sidebar.new_tab")),
    ] {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.new_tab = action, cx));
        });
        assert_eq!(label("go_to_folder", cx), name, "{action:?}");
        assert_eq!(cx.update(|_, cx| crate::workspace::new_tab_label(cx)), name);
        assert_ne!(label("new_tab", cx), name, "{action:?}");
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.simulate_input(&name);
        cx.run_until_parked();
        assert_eq!(labels(&ws, cx).first().map(String::as_str), Some(&*name));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    open_shortcuts(cx, "ctrl+t");
    let items = shortcut_items(cx).expect("the page is a list");
    let said = format!("{}, Ctrl+T", t!("sidebar.new_tab"));
    assert!(items.iter().any(|(_, l)| *l == said), "{items:?}");
}

/// #881: Up and Down move the keyboard between the rows, a screen reader reading each; Enter on a
/// row starts recording its keys, and the keys go on working as before (Backspace is recorded).
#[gpui::test]
fn arrows_move_between_the_rows_and_enter_records(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "tab");
    let items = shortcut_items(cx).expect("the page is a list");
    assert!(items.len() >= 3, "{items:?}");
    cx.simulate_a11y_action(items[0].0, gpui::AccessibleAction::Focus);
    cx.run_until_parked();
    assert_eq!(read_focus(cx), Some(items[0].1.clone()));

    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(read_focus(cx), Some(items[1].1.clone()), "down");
    cx.simulate_keystrokes("down up up up");
    cx.run_until_parked();
    assert_eq!(
        read_focus(cx),
        Some(items[0].1.clone()),
        "up, and it stays on the first row at the top"
    );

    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    let second = items[1].1.split(", ").next().unwrap();
    let id = COMMANDS
        .iter()
        .find(|c| c.plain_label() == second)
        .unwrap()
        .id;
    assert_eq!(
        recording(cx),
        Some((id, false)),
        "Enter records the row's keys"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);
    assert!(shortcuts(cx).is_empty());
}

/// #881: the commands are one Tab stop: Tab goes from the search box to one row, then to that
/// row's own buttons and out of the list, never through the other rows. Home, End, Page Down and
/// Space work in it, and Delete takes the row's keys away.
#[gpui::test]
fn the_shortcuts_list_is_one_tab_stop_and_has_its_keys(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "tab");
    let items = shortcut_items(cx).expect("the page is a list");
    assert!(items.len() >= 3, "{items:?}");
    let is_item = |cx: &mut VisualTestContext| {
        read_focus(cx).is_some_and(|label| items.iter().any(|(_, l)| *l == label))
    };

    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        read_focus(cx),
        Some(items[0].1.clone()),
        "Tab enters the list on its first row"
    );
    for _ in 0..3 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert!(
            !is_item(cx),
            "Tab passes the other rows: {:?}",
            read_focus(cx)
        );
    }

    let last = items.len() - 1;
    cx.simulate_a11y_action(items[0].0, gpui::AccessibleAction::Focus);
    cx.run_until_parked();
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert_eq!(read_focus(cx), Some(items[last].1.clone()), "End");
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(read_focus(cx), Some(items[0].1.clone()), "Home");
    cx.simulate_keystrokes("pagedown");
    cx.run_until_parked();
    assert_eq!(
        read_focus(cx),
        Some(items[last.min(8)].1.clone()),
        "Page Down"
    );
    cx.simulate_keystrokes("pageup");
    cx.run_until_parked();
    assert_eq!(read_focus(cx), Some(items[0].1.clone()), "Page Up");

    // Space records, as Enter does.
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(recording(cx).is_some(), "Space records the row's keys");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Delete takes the keys of the row the keyboard is on.
    let none = t!("shortcuts.none").into_owned();
    let (at, (_, label)) = items
        .iter()
        .enumerate()
        .find(|(_, (_, l))| !l.ends_with(&none))
        .expect("a command has keys");
    cx.simulate_a11y_action(items[at].0, gpui::AccessibleAction::Focus);
    cx.run_until_parked();
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    let name = label.split(", ").next().unwrap();
    assert_eq!(
        read_focus(cx),
        Some(format!("{name}, {none}")),
        "its keys are gone and the keyboard is still on it"
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_key_another_command_has_can_be_swapped(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-key-go_up");
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    // Nothing changes until the choice is made.
    assert_eq!(recording(cx), Some(("go_up", true)));
    assert!(shortcuts(cx).is_empty());

    // Cancel keeps both as they were.
    click_named(cx, "shortcut-cancel-go_up".to_owned());
    assert_eq!(recording(cx), None);
    assert!(shortcuts(cx).is_empty());

    // Swap: Go up takes Ctrl+T and "Go to folder" takes Alt+Up.
    click(cx, "shortcut-key-go_up");
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    click_named(cx, "shortcut-swap-go_up".to_owned());
    assert_eq!(recording(cx), None);
    assert_eq!(
        shortcuts(cx),
        Overrides::from([
            ("go_up".to_owned(), vec!["ctrl-t".to_owned()]),
            ("go_to_folder".to_owned(), vec!["alt-up".to_owned()]),
        ])
    );

    // Both work in their new place.
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    assert!(
        ws.update(cx, |ws, _| ws.palette.open.is_some()),
        "Alt+Up opens the folder box now"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
}

#[gpui::test]
fn shortcuts_reset_one_by_one_or_all_together(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    s.shortcuts
                        .insert("go_up".to_owned(), vec!["ctrl-shift-u".to_owned()]);
                    s.shortcuts.insert("refresh".to_owned(), Vec::new());
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    // The changes are live: Refresh has no key, Go up has the new one.
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        let refresh = map
            .borrow()
            .bindings_for_action(&crate::explorer::Refresh)
            .count();
        assert_eq!(refresh, 0);
    });

    open_shortcuts(cx, "up one");
    click(cx, "shortcut-reset-go_up");
    assert_eq!(
        shortcuts(cx),
        Overrides::from([("refresh".to_owned(), Vec::new())])
    );
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        assert!(
            map.borrow()
                .bindings_for_action(&crate::explorer::GoUp)
                .count()
                > 0
        );
    });

    click(cx, "shortcuts-reset-all");
    assert!(shortcuts(cx).is_empty());
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        let keys: BTreeSet<String> = map
            .borrow()
            .bindings_for_action(&crate::explorer::Refresh)
            .map(|b| b.keystrokes()[0].unparse(gpui::OperatingSystem::Windows))
            .collect();
        assert_eq!(keys, BTreeSet::from(["f5".to_owned(), "ctrl-r".to_owned()]));
    });
}

#[gpui::test]
fn a_new_key_replaces_the_default_but_not_the_list_only_ones(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    s.shortcuts
                        .insert("go_up".to_owned(), vec!["ctrl-shift-u".to_owned()]);
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        let keys: BTreeSet<String> = map
            .borrow()
            .bindings_for_action(&crate::explorer::GoUp)
            .map(|b| b.keystrokes()[0].unparse(gpui::OperatingSystem::Windows))
            .collect();
        // Backspace goes up in the list only; it is not one of the keys that can be changed.
        assert_eq!(
            keys,
            BTreeSet::from(["ctrl-shift-u".to_owned(), "backspace".to_owned()])
        );
    });
}

#[gpui::test]
fn keys_of_text_boxes_keep_working_whatever_is_assigned(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    // Ctrl+A is "select all" in a text box and in the list; give it to Refresh as well.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    s.shortcuts.insert("select_all".to_owned(), Vec::new());
                    s.shortcuts
                        .insert("refresh".to_owned(), vec!["ctrl-a".to_owned()]);
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    cx.simulate_input("abc");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("x");
    cx.run_until_parked();
    let filter = view.update(cx, |v, _| v.filter_input_for_test());
    assert_eq!(filter.update(cx, |f, _| f.committed_text()), "x");
}

#[test]
fn only_changes_are_stored_and_a_default_is_not_a_change() {
    let mut overrides = Overrides::new();
    crate::commands::assign(&mut overrides, "go_up", Some(0), "ctrl-shift-u", false);
    assert_eq!(overrides.len(), 1);
    // Back to the default: nothing left to store.
    crate::commands::assign(&mut overrides, "go_up", Some(0), "alt-up", false);
    assert!(overrides.is_empty());

    // A swap changes both commands; swapping back leaves nothing.
    crate::commands::assign(&mut overrides, "go_up", Some(0), "ctrl-t", true);
    assert_eq!(overrides["go_up"], ["ctrl-t"]);
    assert_eq!(overrides["go_to_folder"], ["alt-up"]);
    crate::commands::assign(&mut overrides, "go_up", Some(0), "alt-up", true);
    assert!(overrides.is_empty(), "{overrides:?}");

    // A command with two keys loses only the one that was taken.
    crate::commands::assign(&mut overrides, "go_up", Some(0), "ctrl-w", true);
    assert_eq!(overrides["close_tab"], ["ctrl-f4", "alt-up"]);
}

/// #2399: a command has as many keys as it is given; each is changed and taken away on its own,
/// and none is there twice. A key taken for one more leaves the other command without it.
#[test]
fn a_command_has_several_keys() {
    use crate::commands::{assign, remove_key};
    let mut overrides = Overrides::new();
    assign(&mut overrides, "go_up", None, "ctrl-shift-u", false);
    assign(&mut overrides, "go_up", None, "ctrl-t", true);
    assert_eq!(overrides["go_up"], ["alt-up", "ctrl-shift-u", "ctrl-t"]);
    assert!(overrides["go_to_folder"].is_empty(), "nothing to give back");

    assign(&mut overrides, "go_up", Some(1), "f8", false);
    assert_eq!(overrides["go_up"], ["alt-up", "f8", "ctrl-t"]);
    assign(&mut overrides, "go_up", None, "f8", false);
    assign(&mut overrides, "go_up", Some(2), "alt-up", false);
    assert_eq!(overrides["go_up"], ["alt-up", "f8"], "each once");

    remove_key(&mut overrides, "go_up", 5);
    remove_key(&mut overrides, "go_up", 1);
    assert!(!overrides.contains_key("go_up"), "the default again");
    remove_key(&mut overrides, "go_up", 0);
    assert!(overrides["go_up"].is_empty());
}

/// #2415: resetting a command takes its default keys back from the commands that were given them
/// since, and says which those are.
#[test]
fn a_reset_takes_the_default_keys_back() {
    use crate::commands::{assign, reset, taken_defaults};
    let mut overrides = Overrides::new();
    // Close tab is Ctrl+W and Ctrl+F4 by default.
    assign(&mut overrides, "go_up", None, "ctrl-w", true);
    assign(&mut overrides, "refresh", Some(0), "ctrl-f4", true);
    assert_eq!(overrides["close_tab"], ["f5"]);
    let taken: Vec<(String, &str)> = taken_defaults("close_tab", &overrides)
        .into_iter()
        .map(|(key, by)| (key, by.id))
        .collect();
    assert_eq!(
        taken,
        [
            ("ctrl-w".to_owned(), "go_up"),
            ("ctrl-f4".to_owned(), "refresh")
        ]
    );
    reset(&mut overrides, "close_tab");
    assert_eq!(
        overrides,
        Overrides::from([("refresh".to_owned(), vec!["ctrl-r".to_owned()])])
    );
    // F5 is free again now, so Refresh gets it back without asking.
    assert!(taken_defaults("refresh", &overrides).is_empty());
    reset(&mut overrides, "refresh");
    assert!(overrides.is_empty());
}

/// #2399: "+" records one more key; clicking a key changes that one and its "×" takes it away,
/// and the others stay. A key another command has is moved here, as there is none to swap.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn keys_are_added_changed_and_removed_one_by_one(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    let keys = |cx: &mut VisualTestContext| shortcuts(cx).remove("go_up");
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-add-go_up");
    assert_eq!(recording(cx), Some(("go_up", false)));
    cx.simulate_keystrokes("ctrl-shift-u");
    cx.run_until_parked();
    assert_eq!(recording(cx), None);
    assert_eq!(
        keys(cx),
        Some(vec!["alt-up".to_owned(), "ctrl-shift-u".to_owned()])
    );

    click(cx, "shortcut-key-go_up-2");
    cx.simulate_keystrokes("f8");
    cx.run_until_parked();
    assert_eq!(keys(cx), Some(vec!["alt-up".to_owned(), "f8".to_owned()]));

    click(cx, "shortcut-add-go_up");
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    assert_eq!(recording(cx), Some(("go_up", true)));
    // With the choice open, Tab goes to it and Enter picks "Use here".
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    for _ in 0..4 {
        if read_focus(cx).as_deref() == Some(&*t!("shortcuts.take")) {
            break;
        }
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
    }
    assert_eq!(read_focus(cx), Some(t!("shortcuts.take").into_owned()));
    cx.simulate_keystrokes("enter");
    super::dialog_keys::release(cx, "enter");
    assert_eq!(recording(cx), None);
    assert_eq!(
        keys(cx),
        Some(vec![
            "alt-up".to_owned(),
            "f8".to_owned(),
            "ctrl-t".to_owned()
        ])
    );
    assert_eq!(shortcuts(cx)["go_to_folder"], Vec::<String>::new());

    click(cx, "shortcut-clear-go_up-2");
    assert_eq!(
        keys(cx),
        Some(vec!["alt-up".to_owned(), "ctrl-t".to_owned()])
    );
    // Both work.
    cx.simulate_keystrokes("ctrl-t");
    wait_for_folder(&ws, cx, r"C:\a");
    cx.simulate_keystrokes("alt-up");
    wait_for_folder(&ws, cx, r"C:\");
    assert_eq!(current(&ws, cx), PathBuf::from(r"C:\"));
}

/// #2415: "↺" on a command whose default key was given to another says so and asks, like a key
/// that is recorded; Esc leaves everything as it is.
#[gpui::test]
fn a_reset_asks_about_a_key_given_to_another_command(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    crate::commands::assign(&mut s.shortcuts, "go_up", Some(0), "f8", false);
                    crate::commands::assign(&mut s.shortcuts, "refresh", None, "alt-up", false);
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    let before = shortcuts(cx);
    let said = t!(
        "shortcuts.taken",
        key = "Alt+Up",
        command = t!("cmd.refresh")
    );
    let asks = |cx: &mut VisualTestContext| {
        shortcut_items(cx)
            .expect("the page is a list")
            .iter()
            .any(|(_, name)| name.ends_with(&*said))
    };
    open_shortcuts(cx, "up one");
    click(cx, "shortcut-reset-go_up");
    assert!(asks(cx), "the row says who has the key");
    assert_eq!(shortcuts(cx), before, "nothing changes until the choice");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!asks(cx));
    assert_eq!(shortcuts(cx), before);

    click(cx, "shortcut-reset-go_up");
    click(cx, "shortcut-swap-go_up");
    assert!(!asks(cx));
    assert!(shortcuts(cx).is_empty(), "{:?}", shortcuts(cx));
}

/// #1425: Shift+Insert pastes and Ctrl+Insert copies, in the list and in a text box, where they
/// are the text's: the files copied before stay out of it.
#[gpui::test]
fn insert_copies_and_pastes_as_in_windows(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let bound = |cx: &mut VisualTestContext, key: &'static str, context: &'static str| {
        cx.update(|_, cx| {
            let map = cx.key_bindings();
            let map = map.borrow();
            let contexts: Vec<gpui::KeyContext> = ["Workspace", "Explorer", context]
                .iter()
                .map(|c| gpui::KeyContext::parse(c).unwrap())
                .collect();
            map.bindings_for_input(&[gpui::Keystroke::parse(key).unwrap()], &contexts)
                .0
                .first()
                .map(|b| b.action().name().to_owned())
        })
    };
    for (insert, letter) in [("shift-insert", "ctrl-v"), ("ctrl-insert", "ctrl-c")] {
        for context in ["FileList", "TextInput"] {
            let action = bound(cx, insert, context);
            assert!(action.is_some(), "{insert} in {context}");
            assert_eq!(
                action,
                bound(cx, letter, context),
                "{insert} is {letter} in {context}"
            );
        }
        assert_ne!(
            bound(cx, insert, "FileList"),
            bound(cx, insert, "TextInput")
        );
    }

    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("abc");
    cx.simulate_keystrokes("ctrl-a ctrl-insert end shift-insert");
    cx.run_until_parked();
    let filter = view.update(cx, |v, _| v.filter_input_for_test());
    assert_eq!(filter.update(cx, |f, _| f.committed_text()), "abcabc");

    // #2742: Shift+Delete cuts in a box, and deletes files only in the list.
    for (context, letter) in [("TextInput", "ctrl-x"), ("FileList", "shift-delete")] {
        let action = bound(cx, "shift-delete", context);
        assert!(action.is_some(), "in {context}");
        assert_eq!(action, bound(cx, letter, context), "in {context}");
    }
    assert_ne!(
        bound(cx, "shift-delete", "FileList"),
        bound(cx, "shift-delete", "TextInput")
    );
    cx.simulate_keystrokes("ctrl-a shift-delete");
    assert_eq!(filter.update(cx, |f, _| f.committed_text()), "");
    cx.simulate_keystrokes("shift-insert");
    assert_eq!(filter.update(cx, |f, _| f.committed_text()), "abcabc");
}

/// #1425: Properties is a command like the others: it is in the palette, takes a key of the
/// user's, and the menu shows that one.
#[gpui::test]
fn properties_takes_a_key_of_its_own(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, &t!("cmd.properties"));
    click(cx, "shortcut-key-properties");
    cx.simulate_keystrokes("f8");
    cx.run_until_parked();
    assert_eq!(
        shortcuts(cx),
        Overrides::from([("properties".to_owned(), vec!["f8".to_owned()])])
    );
    cx.update(|_, cx| {
        let map = cx.key_bindings();
        let keys: Vec<String> = map
            .borrow()
            .bindings_for_action(&crate::explorer::ShowProperties)
            .map(|b| b.keystrokes()[0].unparse(gpui::OperatingSystem::Windows))
            .collect();
        assert_eq!(keys, ["f8"], "Alt+Enter is given up");
        assert_eq!(
            crate::commands::key_static("properties", cx),
            Some("F8"),
            "the menu's"
        );
    });
}

#[test]
fn recent_commands_are_kept_newest_first_and_bounded() {
    let mut recent = Vec::new();
    for id in ["a", "b", "c", "a"] {
        crate::commands::remember(&mut recent, id);
    }
    assert_eq!(recent, ["a", "c", "b"]);
    for n in 0..20 {
        crate::commands::remember(&mut recent, &format!("c{n}"));
    }
    assert_eq!(recent.len(), 8);
    assert_eq!(recent[0], "c19");
}

#[gpui::test]
fn ctrl_n_opens_a_new_window_on_the_folder_and_without_one_on_a_page(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    // Nothing left over from other tests on this thread.
    crate::instance::take_new_windows();

    cx.simulate_keystrokes("ctrl-n");
    cx.run_until_parked();
    assert_eq!(
        crate::instance::take_new_windows(),
        [Some(PathBuf::from(r"C:\a\sub"))]
    );
    // A new window is not a new tab.
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 1);

    // The command palette runs it too.
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("new window");
    cx.run_until_parked();
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.new_window").into_owned())
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        crate::instance::take_new_windows(),
        [Some(PathBuf::from(r"C:\a\sub"))]
    );

    // On a page there is no folder: the new window starts where new windows do.
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    assert!(shown_page(cx).is_some());
    cx.dispatch_action(crate::workspace::NewWindow);
    cx.run_until_parked();
    assert_eq!(crate::instance::take_new_windows(), [None]);
}

/// A window on `C:\a\sub` whose fake shell the test can read back.
fn start_with_shell(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("sub")]);
    fs.insert_many(r"C:\a\sub", 1);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\a\sub");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a\sub"));
    (ws, shell, cx)
}

/// #632: Open in Terminal and Duplicate tab are commands with no key by default, so the palette
/// finds them, and Settings > Keyboard shortcuts lists them for a key of the user's choice.
#[gpui::test]
fn open_in_terminal_and_duplicate_tab_are_commands_without_a_key(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    for id in ["open_terminal", "duplicate_tab"] {
        let command = COMMANDS
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("{id} should be a command"));
        assert!(command.default_keys().is_empty(), "{id} has a default key");
        assert!(!command.changes_files, "{id}");
    }
    // Ctrl+D stays Delete: neither command took it.
    assert!(
        COMMANDS
            .iter()
            .all(|c| !c.default_keys().contains(&"ctrl-d") || c.id == "delete")
    );

    for (query, id) in [
        ("terminal", "open_terminal"),
        ("duplicate", "duplicate_tab"),
    ] {
        cx.simulate_keystrokes("ctrl-shift-p");
        cx.run_until_parked();
        cx.simulate_input(query);
        cx.run_until_parked();
        let key = format!("cmd.{id}");
        let label = t!(&key).into_owned();
        assert_eq!(
            labels(&ws, cx).first(),
            Some(&label),
            "{query} in the palette"
        );
        let shown = palette(&ws, cx).update(cx, |p, _| p.row_shortcuts());
        assert_eq!(shown.first(), Some(&None), "{id} shows no key");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

/// #2491: what the notification area icon's menu does is there without the icon too: "Open folders
/// in Arke" on and off, said on the tab, and quitting. Neither has a key by default, and no other
/// program can run them.
#[gpui::test]
fn the_icons_commands_are_in_the_palette(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    for id in ["toggle_takeover", "quit"] {
        let command = COMMANDS.iter().find(|c| c.id == id).expect(id);
        assert!(
            command.default_keys().is_empty() && command.changes_files,
            "{id}"
        );
    }
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.open_folders_in_arke = false;
                    st.keep_running = false;
                },
                cx,
            );
        });
    });
    let toggled = |cx: &mut VisualTestContext| {
        cx.dispatch_action(crate::workspace::ToggleTakeover);
        cx.run_until_parked();
        let on = cx.update(|_, cx| {
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .folders_open_in_arke()
        });
        let said = ws.update(cx, |ws, cx| ws.active_view().read(cx).notice.text.clone());
        (on, said)
    };
    let text = |state: String| Some(t!("takeover.now", state = state).into_owned());
    assert_eq!(
        toggled(cx),
        (true, text(t!("onboarding.on").into_owned())),
        "on, with Arke kept in the background to answer"
    );
    assert_eq!(
        toggled(cx),
        (false, text(t!("onboarding.off").into_owned()))
    );

    assert!(!crate::update_quiet::quit_noted());
    cx.dispatch_action(crate::workspace::Quit);
    cx.run_until_parked();
    assert!(crate::update_quiet::quit_noted());
}

/// #880: "Show or hide file name extensions" is a command with no key by default, in the palette
/// and in Settings > Keyboard shortcuts; running it flips the setting the view options' switch
/// flips.
#[gpui::test]
fn the_extensions_command_toggles_the_setting_and_is_listed(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    let command = COMMANDS
        .iter()
        .find(|c| c.id == "toggle_extensions")
        .expect("toggle_extensions is a command");
    assert!(command.default_keys().is_empty() && !command.changes_files);
    let shown = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.show_extensions)
    };
    let before = shown(cx);

    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("name extensions");
    cx.run_until_parked();
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.toggle_extensions").into_owned())
    );
    assert_eq!(
        palette(&ws, cx)
            .update(cx, |p, _| p.row_shortcuts())
            .first(),
        Some(&None),
        "no key"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(shown(cx), !before);

    open_shortcuts(cx, "extensions");
    assert!(cx.debug_bounds("shortcut-key-toggle_extensions").is_some());
}

/// #878: "Go to Home" is a command, with no key by default (File Explorer on Windows 11 gives
/// Alt+Home nothing).
#[gpui::test]
fn go_to_home_is_a_command(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("go to home");
    cx.run_until_parked();
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.go_home").into_owned())
    );
    assert_eq!(
        palette(&ws, cx)
            .update(cx, |p, _| p.row_shortcuts())
            .first(),
        Some(&None)
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("home-path-row").is_some(), "Home shows");
}

/// What a screen reader was told by "Read status line" (#2206): the status nodes that are not the
/// window's status bar or a pane's own row, as (node id, text).
fn said_on_request(cx: &mut VisualTestContext) -> Vec<(accesskit::NodeId, String)> {
    let screen = screen::Screen::read(cx);
    screen
        .with_role("Status")
        .filter(|n| {
            ["window-status", "status-row", "status-row-a11y"]
                .iter()
                .all(|id| !n.made_as(id))
        })
        .map(|n| (n.id(), n.label().to_owned()))
        .collect()
}

/// #2206: "Read status line" is in the palette with no key, and reads the pane's status line out;
/// run again it is read again, as a new line.
#[gpui::test]
fn read_status_line_reads_the_line_each_time(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    screen::connect(cx);
    assert!(said_on_request(cx).is_empty(), "nothing before it is run");
    let line = ws
        .update(cx, |ws, cx| ws.active_view().read(cx).status_line(cx))
        .expect("the pane has a status line");

    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("read status");
    cx.run_until_parked();
    assert_eq!(
        labels(&ws, cx).first(),
        Some(&t!("cmd.read_status_line").into_owned())
    );
    assert_eq!(
        palette(&ws, cx)
            .update(cx, |p, _| p.row_shortcuts())
            .first(),
        Some(&None),
        "no key"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let first = said_on_request(cx);
    assert_eq!(first.len(), 1, "{first:?}");
    // A folder being read again at that moment adds "Loading…" after the count.
    assert!(first[0].1.starts_with(&line), "{first:?}");

    cx.dispatch_action(crate::workspace::ReadStatusLine);
    cx.run_until_parked();
    let second = said_on_request(cx);
    assert_eq!(second.len(), 1, "{second:?}");
    assert!(second[0].1.starts_with(&line), "{second:?}");
    assert_ne!(second[0].0, first[0].0, "a new line, so it is read again");
}

/// #2206: with the status row hidden (Settings › Browsing) the line is still read; on a page there
/// is no list, and it says so.
#[gpui::test]
fn read_status_line_works_with_the_row_hidden_and_on_a_page(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    screen::connect(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.status_chip = false, cx));
    });
    cx.run_until_parked();
    let line = ws
        .update(cx, |ws, cx| ws.active_view().read(cx).status_line(cx))
        .expect("the pane has a status line with its row hidden");
    cx.dispatch_action(crate::workspace::ReadStatusLine);
    cx.run_until_parked();
    let said = said_on_request(cx);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].1.starts_with(&line), "{said:?}");

    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    cx.dispatch_action(crate::workspace::ReadStatusLine);
    cx.run_until_parked();
    let said = said_on_request(cx);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].1, t!("status.nothing_to_read"));
}

#[gpui::test]
fn open_in_terminal_is_in_the_shortcuts_list(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "terminal");
    assert!(cx.debug_bounds("shortcut-key-open_terminal").is_some());
}

#[gpui::test]
fn duplicate_tab_is_in_the_shortcuts_list(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    open_shortcuts(cx, "duplicate");
    assert!(cx.debug_bounds("shortcut-key-duplicate_tab").is_some());
}

#[gpui::test]
fn the_terminal_command_opens_a_terminal_in_the_current_folder(cx: &mut TestAppContext) {
    let (ws, shell, cx) = start_with_shell(cx);
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("open in terminal");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    wait_shell("terminal", || !shell.terminals.lock().is_empty());
    assert_eq!(*shell.terminals.lock(), [PathBuf::from(r"C:\a\sub")]);
    // A terminal is not a tab.
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 1);
}

#[gpui::test]
fn the_duplicate_tab_command_opens_this_folder_beside_the_tab(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("duplicate tab");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);
    // The new tab lists its folder on a background thread: wait for it before reading its path.
    let tab = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(
        cx,
        &tab,
        "the new tab lists the folder",
        loaded(r"C:\a\sub"),
    );
    assert_eq!(current(&ws, cx), PathBuf::from(r"C:\a\sub"));
}
