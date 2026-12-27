// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the welcome page (`workspace/welcome.rs`, `onboarding.rs`): the first run's
//! first tab, its four steps by keyboard and mouse, Get started writing what was picked at once
//! and turning the tab into Home, leaving it changing nothing, each preset setting exactly its
//! settings, the look applying as it is picked, folder handling held until Get started, narrow
//! windows, opening it again from the command palette and Settings, and the What's new entry
//! after an update.

use gpui::Modifiers;

use super::*;
use crate::build_info::Channel;
use crate::onboarding::Source;
use crate::settings::{DarkShade, FileIcons, Settings, SettingsStore, TabLayout, ThemeMode};

fn start(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    start_with(cx, Arc::new(FakeShell::default()))
}

fn start_with(
    cx: &mut TestAppContext,
    shell: Arc<FakeShell>,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\o");
    // Room for every step with its picture beside it, so nothing in it scrolls.
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(1000.)));
    cx.run_until_parked();
    (ws, cx)
}

/// The settings file was missing at startup: a first run.
fn first_run(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.set_first_run_for_test(true);
            cx.notify();
        });
    });
    cx.run_until_parked();
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings)) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Presses and releases `key`: GPUI presses a focused control on the release of Enter.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    super::dialog_keys::release(cx, key);
}

/// The settings, which hold nothing the window records as it goes (its tabs, place and recent
/// folders are kept apart, `session_state.rs`): only what the page sets.
fn chosen(cx: &mut VisualTestContext) -> Settings {
    settings(cx)
}

/// `before` as Get started leaves it when nothing else was picked: the page is done, and the
/// Start menu shortcut counts as offered.
fn done(mut before: Settings) -> Settings {
    before.onboarding_done = true;
    before.start_menu_offered = true;
    before
}

/// The welcome page is drawn.
fn shown(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("welcome-page").is_some()
}

/// A tab of the window is the welcome page.
fn welcome_tab(cx: &mut VisualTestContext) -> bool {
    let title = t!("onboarding.welcome");
    tab_names(cx).iter().any(|name| *name == title)
}

/// What a screen reader reads as focused: its role and name.
fn focused(cx: &mut VisualTestContext) -> Option<(String, String)> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    screen
        .focused()
        .map(|n| (n.role().to_owned(), n.label().to_owned()))
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "compared with what the screen reports, which may be nothing"
)]
fn button(label: &str) -> Option<(String, String)> {
    Some(("Button".to_owned(), label.to_owned()))
}

/// The step shown, by the page's heading (the sidebar's sections have theirs too).
fn heading(cx: &mut VisualTestContext) -> String {
    let steps = [
        t!("onboarding.welcome"),
        t!("onboarding.look_title"),
        t!("onboarding.connect_title"),
        t!("welcome.step_know"),
    ];
    screen::connect(cx);
    screen::Screen::read(cx)
        .with_role("Heading")
        .map(|n| n.label().to_owned())
        .find(|label| steps.iter().any(|step| step == label))
        .expect("the step has a heading")
}

/// On a first run (and only then) the window's first and only tab is the welcome page, the
/// keyboard on Next; Enter goes through the four steps, and at the end turns that same tab into
/// Home, with a note on where the page is found again. Nothing was picked, so nothing changes.
#[gpui::test]
fn a_first_run_starts_on_the_welcome_page_and_enter_gets_started(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    assert!(!shown(cx), "not a first run");
    let before = chosen(cx);
    first_run(cx);
    assert!(shown(cx));
    assert_eq!(
        tab_names(cx),
        vec![t!("onboarding.welcome").into_owned()],
        "one tab"
    );
    for title in [
        t!("onboarding.welcome"),
        t!("onboarding.look_title"),
        t!("onboarding.connect_title"),
    ] {
        assert_eq!(heading(cx), title);
        assert_eq!(focused(cx), button(&t!("welcome.next")), "{title}");
        press(cx, "enter");
    }
    assert_eq!(heading(cx), t!("welcome.step_know"));
    assert_eq!(focused(cx), button(&t!("welcome.start")), "the last step");
    assert_eq!(chosen(cx), before, "nothing changes by going through it");

    press(cx, "enter");
    assert!(!shown(cx));
    assert_eq!(
        tab_names(cx),
        vec![t!("home.title").into_owned()],
        "the same tab is Home now"
    );
    // No preset is picked: Arke's settings stay as they are.
    assert_eq!(chosen(cx), done(before), "nothing but the page being done");
    assert!(
        cx.debug_bounds("welcome-tip").is_some(),
        "where to find it again"
    );
    click(cx, "welcome-tip-close");
    assert!(cx.debug_bounds("welcome-tip").is_none());
}

/// A first run opened on a folder (`arke <folder>`, another program's request) keeps that
/// folder: the welcome page opens in a tab of its own beside it, and Get started closes that tab
/// instead of turning the folder's into Home.
#[gpui::test]
fn a_first_run_on_a_folder_keeps_the_folder(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    // What `open_explorer_window` does for a window opened on a folder asked for.
    cx.update(|_, cx| ws.update(cx, |ws, _| ws.mark_opened_on_folder()));
    let folder_tab = tab_names(cx);
    assert_eq!(folder_tab.len(), 1);
    first_run(cx);
    assert!(shown(cx), "the welcome page still opens");
    assert_eq!(
        tab_names(cx),
        [
            folder_tab.clone(),
            vec![t!("onboarding.welcome").into_owned()]
        ]
        .concat(),
        "in a tab beside the folder"
    );
    click(cx, "welcome-skip");
    assert!(!shown(cx));
    assert_eq!(tab_names(cx), folder_tab, "the folder is still there");
}

/// Start right away, from any step, is Get started: nothing outside Arke is ticked unless the
/// user ticks it, so folders stay with File Explorer, with no Start menu shortcut and no start at
/// sign-in.
#[gpui::test]
fn starting_right_away_leaves_windows_alone(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-name-2");
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let takeover = screen
        .with_role("RadioButton")
        .find(|n| n.label() == t!(crate::onboarding::KEEP_TITLE))
        .expect("the folder handling choices are read");
    assert_eq!(
        takeover.toggled(),
        Some("True"),
        "File Explorer keeps folders"
    );
    click(cx, "welcome-skip");
    assert!(!shown(cx));
    let s = settings(cx);
    assert!(s.onboarding_done);
    assert!(!s.open_folders_in_arke && !s.win_e_opens_arke);
    assert!(!s.start_menu && !s.autostart);
}

/// The page opens before the window's places are read on a first run: Get started leaves the
/// default tiles as the favorites, all of them, whatever Windows has pinned.
#[gpui::test]
fn get_started_keeps_the_default_favorites(cx: &mut TestAppContext) {
    let desktop = PathBuf::from(r"C:\home\Desktop");
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Music".into(),
        path: PathBuf::from(r"C:\home\Music"),
        kind: PlaceKind::Folder(KnownFolder::Music),
    });
    *shell.quick_access.lock() = Some(vec![desktop]);
    let (ws, cx) = start_with(cx, shell);
    cx.update(|_, cx| {
        let view = ws.read(cx).active_view().clone();
        view.update(cx, |view, _| view.set_places(Arc::default()));
    });
    first_run(cx);
    click(cx, "welcome-skip");
    assert_eq!(settings(cx).favorites, None, "the default tiles stay");
}

/// Esc leaves the page changing nothing: the tab shows its folder, and the page isn't offered
/// again.
#[gpui::test]
fn leaving_it_changes_nothing(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    let before = chosen(cx);
    first_run(cx);
    assert!(shown(cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!shown(cx));
    assert_eq!(shown_page(cx), None, "the folder under it");
    assert_eq!(tab_names(cx).len(), 1);
    assert_eq!(chosen(cx), done(before), "nothing else changes");
}

/// Tab goes through a step's controls and around: from Next to the step names, the choices (one
/// stop, on the one picked, moved with the arrow keys) and Start right away.
#[gpui::test]
fn tab_goes_through_the_step(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    let next = button(&t!("welcome.next"));
    assert_eq!(focused(cx), next);
    let mut stops = Vec::new();
    for _ in 0..20 {
        cx.simulate_keystrokes("tab");
        let at = focused(cx);
        if at == next {
            break;
        }
        stops.push(at.expect("something has the keyboard").1);
    }
    let arke = t!("welcome.source_arke").into_owned();
    assert_eq!(stops.iter().filter(|s| **s == arke).count(), 1, "{stops:?}");
    for name in [t!("welcome.skip"), t!("welcome.sum_look")] {
        assert!(stops.contains(&name.into_owned()), "{stops:?}");
    }
    assert!(
        !stops.contains(&Source::Explorer.label().into_owned()),
        "a group is one stop: {stops:?}"
    );

    // To the choices, and down them.
    while focused(cx).is_none_or(|(_, name)| name != arke) {
        cx.simulate_keystrokes("shift-tab");
    }
    cx.simulate_keystrokes("down");
    assert_eq!(
        focused(cx).map(|(_, name)| name),
        Some(Source::Explorer.label().into_owned())
    );
    let before = chosen(cx);
    click(cx, "welcome-skip");
    assert_ne!(chosen(cx), done(before), "the preset picked is set");
    assert_eq!(settings(cx).tab_layout, TabLayout::Horizontal);
}

/// The names in the bottom row go to their step; Back from the last one goes to the one before.
#[gpui::test]
fn the_step_names_and_back_turn_the_page(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    assert!(cx.debug_bounds("welcome-back").is_none(), "names do it");
    click(cx, "welcome-name-3");
    assert_eq!(heading(cx), t!("welcome.step_know"));
    assert!(cx.debug_bounds("welcome-skip").is_none(), "Get started is");
    click(cx, "welcome-back");
    assert_eq!(heading(cx), t!("onboarding.connect_title"));
    click(cx, "welcome-name-0");
    assert_eq!(heading(cx), t!("onboarding.welcome"));
    assert!(shown(cx));
}

/// The last step's topics are one Tab stop: the arrow keys choose, and the one chosen says how.
#[gpui::test]
fn the_topics_are_chosen_with_the_arrow_keys(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-name-3");
    click(cx, "welcome-topic-0");
    assert_eq!(
        focused(cx),
        Some(("Tab".to_owned(), t!("welcome.know_search").into_owned()))
    );
    cx.simulate_keystrokes("down down");
    cx.run_until_parked();
    assert_eq!(
        focused(cx),
        Some(("Tab".to_owned(), t!("op.tags").into_owned()))
    );
    cx.simulate_keystrokes("up up up");
    cx.run_until_parked();
    assert_eq!(
        focused(cx),
        Some(("Tab".to_owned(), t!("welcome.know_menu").into_owned())),
        "around"
    );
}

/// In a narrow window the step names have no room: Back is there from the second step on, and the
/// picture is under the choices.
#[gpui::test]
fn a_narrow_window_has_back_instead_of_the_names(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    let beside = cx.debug_bounds("welcome-stage").expect("the picture");
    let choice = cx.debug_bounds("welcome-source-0").expect("the choices");
    assert!(beside.left() > choice.right());
    cx.simulate_resize(gpui::size(gpui::px(760.), gpui::px(1600.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("welcome-name-0").is_none());
    assert!(cx.debug_bounds("welcome-back").is_none(), "the first step");
    let under = cx.debug_bounds("welcome-stage").expect("the picture");
    let last = cx.debug_bounds("welcome-source-4").expect("the choices");
    assert!(under.top() > last.bottom());
    press(cx, "enter");
    assert_eq!(heading(cx), t!("onboarding.look_title"));
    click(cx, "welcome-back");
    assert_eq!(heading(cx), t!("onboarding.welcome"));
}

/// Opened again, no program is picked: Get started changes nothing. Picking one changes
/// nothing either until Get started, which sets exactly that preset's settings.
#[gpui::test]
fn each_preset_applies_exactly_its_settings_on_get_started(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    let choices = [
        ("welcome-source-0", None),
        ("welcome-source-1", Some(Source::Explorer)),
        ("welcome-source-2", Some(Source::Commander)),
        ("welcome-source-3", Some(Source::Opus)),
        ("welcome-source-4", Some(Source::Finder)),
    ];
    for (choice, source) in choices {
        // Back to the defaults for each program.
        change(cx, |s| *s = Settings::default());
        cx.dispatch_action(crate::workspace::OpenSetupGuide);
        cx.run_until_parked();
        assert!(shown(cx), "{source:?}");
        let before = chosen(cx);
        click(cx, choice);
        assert_eq!(chosen(cx), before, "{source:?}: nothing until Get started");
        click(cx, "welcome-skip");
        assert!(!welcome_tab(cx), "{source:?}: its tab closed");
        let mut expected = done(before);
        if let Some(source) = source {
            source.apply(&mut expected);
        }
        assert_eq!(chosen(cx), expected, "{source:?}");
    }
}

/// The first choice is Arke's own way while everything the presets set is as it comes, and the
/// user's settings once something of it was changed.
#[gpui::test]
fn the_first_choice_names_what_it_keeps(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    for (full_dates, name) in [
        (false, t!("welcome.source_arke")),
        (true, t!("welcome.source_now")),
    ] {
        change(cx, |s| s.full_dates = full_dates);
        cx.dispatch_action(crate::workspace::OpenSetupGuide);
        cx.run_until_parked();
        screen::connect(cx);
        let screen = screen::Screen::read(cx);
        let first = screen
            .with_role("RadioButton")
            .next()
            .expect("the choices are read");
        assert_eq!(first.label(), name);
        assert_eq!(first.toggled(), Some("True"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

/// The look applies as it is picked, as in Settings; a tab position picked here wins over the
/// preset's (File Explorer's tabs on top).
#[gpui::test]
fn the_look_applies_as_it_is_picked(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-source-1");
    click(cx, "welcome-next");
    for (tile, mode, shade) in [
        ("welcome-theme-4", ThemeMode::Dark, DarkShade::Pure),
        ("welcome-theme-3", ThemeMode::Dark, DarkShade::Gray),
        ("welcome-theme-2", ThemeMode::Dark, DarkShade::Black),
        ("welcome-theme-1", ThemeMode::Light, DarkShade::Black),
        ("welcome-theme-0", ThemeMode::System, DarkShade::Black),
    ] {
        click(cx, tile);
        let s = settings(cx);
        assert_eq!((s.theme, s.dark_shade), (mode, shade), "{tile}");
    }
    click(cx, "welcome-icons-1");
    assert_eq!(settings(cx).file_icons, FileIcons::System);
    assert_eq!(settings(cx).tab_layout, TabLayout::Vertical);
    click(cx, "welcome-tabs-0");
    click(cx, "welcome-skip");
    let s = settings(cx);
    assert_eq!(s.tab_layout, TabLayout::Vertical, "picked here");
    assert!(s.full_dates, "the rest of File Explorer's preset");
}

/// Folder handling, the Start menu shortcut and starting with Windows are only written by Get
/// started, by the same rules as Settings › Integration.
#[gpui::test]
fn folder_handling_waits_for_get_started(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-name-2");
    let before = chosen(cx);
    // The most it offers: with Win+E on Windows, folders alone elsewhere.
    if cfg!(windows) {
        click(cx, "welcome-takeover-2");
    } else {
        assert!(cx.debug_bounds("welcome-takeover-2").is_none(), "no Win+E");
        click(cx, "welcome-takeover-1");
    }
    click(cx, "welcome-autostart");
    click(cx, "welcome-start-menu");
    click(cx, "welcome-next");
    assert_eq!(chosen(cx), before, "nothing until Get started");
    assert!(!before.open_folders_in_arke && !before.win_e_opens_arke);

    click(cx, "welcome-next");
    assert!(!shown(cx));
    let s = settings(cx);
    assert!(s.open_folders_in_arke && s.keep_running);
    assert_eq!(s.win_e_opens_arke, cfg!(windows));
    assert!(s.autostart && s.start_menu && s.start_menu_offered);
}

/// Keep File Explorer: nothing is registered, and keeping Arke in the background can be turned
/// off; it can't while Arke opens folders.
#[gpui::test]
fn keep_running_can_only_go_off_without_taking_over(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-name-2");
    click(cx, "welcome-takeover-1");
    click(cx, "welcome-keep-running");
    click(cx, "welcome-takeover-0");
    click(cx, "welcome-keep-running");
    click(cx, "welcome-skip");
    let s = settings(cx);
    assert!(!s.open_folders_in_arke && !s.win_e_opens_arke && !s.keep_running);
    assert!(!s.start_menu && s.start_menu_offered);
}

/// Every topic of the last step has its clip, in both themes.
#[test]
fn every_topic_has_its_clip() {
    for name in ["search", "split", "tags", "workspaces", "shelf", "menu"] {
        assert!(crate::whats_new::tour_clip(name).is_some(), "{name}");
    }
}

/// Ctrl+Shift+P › Welcome page opens it again, in a tab of its own; Esc closes that tab.
#[gpui::test]
fn opens_again_from_the_palette(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    change(cx, |s| s.onboarding_done = true);
    assert!(!shown(cx));
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("welcome");
    cx.run_until_parked();
    let first = ws.update(cx, |ws, cx| {
        ws.palette
            .open
            .as_ref()
            .map(|(p, _)| p.read(cx).row_labels())
            .and_then(|rows| rows.first().cloned())
    });
    assert_eq!(first, Some(t!("cmd.open_setup_guide").into_owned()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shown(cx));
    assert_eq!(tab_names(cx).len(), 2, "a tab of its own");
    assert_eq!(focused(cx), button(&t!("welcome.next")));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!shown(cx));
    assert_eq!(tab_names(cx).len(), 1, "its tab closed");
}

/// Settings › About › Welcome page opens it again with nothing picked; Get started then
/// changes nothing, and the Settings tab comes back.
#[gpui::test]
fn opens_again_from_settings_about(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    change(cx, |s| {
        s.onboarding_done = true;
        s.start_menu_offered = true;
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    assert!(!shown(cx));
    click(cx, "setup-guide-open");
    assert!(shown(cx));
    assert!(welcome_tab(cx));
    let before = chosen(cx);
    click(cx, "welcome-skip");
    assert!(!welcome_tab(cx));
    assert_eq!(chosen(cx), before, "nothing was picked");
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));
}

/// Someone who updates gets an entry in What's new, not the page itself; the entry opens it,
/// and is gone once the page was left.
#[gpui::test]
fn an_update_offers_the_page_in_whats_new(cx: &mut TestAppContext) {
    // Versions with highlights: their pages open by themselves.
    super::whats_new::use_highlights();
    let (ws, cx) = start(cx);
    change(cx, |s| s.whats_new_seen = Some("0.2.0".into()));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, _| s.set_first_run_for_test(false));
        Workspace::pretend_build_for_test("0.3.0", Some(Channel::Stable), cx);
    });
    ws.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(whats_new_tab(cx));
    assert!(!welcome_tab(cx), "not the page itself");
    click(cx, "whats-new-guide-open");
    assert!(shown(cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!welcome_tab(cx));
    assert!(cx.debug_bounds("whats-new-guide").is_none(), "done");
}

/// Whether a tab of the window shows What's new.
fn whats_new_tab(cx: &mut VisualTestContext) -> bool {
    let title = t!("whats_new.title");
    tab_names(cx).iter().any(|name| *name == title)
}

/// The entry shows after the first update that has the page only, even if it wasn't used.
#[gpui::test]
fn the_whats_new_entry_shows_once(cx: &mut TestAppContext) {
    super::whats_new::use_highlights();
    let (ws, cx) = start(cx);
    change(cx, |s| s.whats_new_seen = Some("0.2.0".into()));
    for (version, entry) in [("0.3.0", true), ("0.4.0", false)] {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, _| s.set_first_run_for_test(false));
            Workspace::pretend_build_for_test(version, Some(Channel::Stable), cx);
        });
        ws.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(whats_new_tab(cx), "{version}: What's new opens");
        assert_eq!(
            cx.debug_bounds("whats-new-guide").is_some(),
            entry,
            "{version}"
        );
    }
    let s = settings(cx);
    assert!(s.onboarding_offered && !s.onboarding_done);
    assert!(!welcome_tab(cx), "an update never opens the page");
}
