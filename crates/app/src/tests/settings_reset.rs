// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a setting that differs from its default is marked and can be put back, one row at a
//! time ("↺", its menu), by page or all at once, with a confirmation and "Undo"
//! (`workspace/settings_panel/reset.rs`).

use super::*;
use crate::settings::{Settings, SettingsStore, SortBy, ThemeMode};

/// A window on `C:\r` with `change` made to the settings and Settings open, tall enough for the
/// longest page.
fn settings_with(
    cx: &mut TestAppContext,
    change: impl FnOnce(&mut Settings) + 'static,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\r", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\r");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(2400.)));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(change, cx));
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    (ws, cx)
}

/// Clicks what is drawn as `selector`.
fn click_at(cx: &mut VisualTestContext, selector: String) {
    // Selectors are static strings; a few leaked ones in a test are harmless.
    let selector: &'static str = Box::leak(selector.into_boxed_str());
    click_drawn_with(cx, selector, gpui::Modifiers::none());
}

/// Whether row `key` shows the bar of a setting that differs from its default.
fn marked(cx: &mut VisualTestContext, key: &str) -> bool {
    cx.run_until_parked();
    let selector: &'static str = Box::leak(format!("modified {key}").into_boxed_str());
    cx.debug_bounds(selector).is_some()
}

/// The name of row `title`'s "↺", as a screen reader reads it.
fn reset_name(title: &str) -> String {
    t!("settings.reset_row", name = t!(title)).into_owned()
}

/// What has the keyboard, as a screen reader reads it: its role and name.
fn focused(cx: &mut VisualTestContext) -> (String, String) {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let node = screen.focused().expect("something has the keyboard");
    (node.role().to_owned(), node.label().to_owned())
}

/// Presses and releases `key`: a control is pressed on the release of Space or Enter.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    super::dialog_keys::release(cx, key);
}

/// The open confirmation's title, if one is shown.
fn asked(cx: &mut VisualTestContext) -> Option<String> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    screen
        .nodes()
        .find(|n| matches!(n.role(), "Dialog" | "AlertDialog"))
        .map(|n| n.label().to_owned())
}

/// A changed setting's row has the bar, the others don't; its "↺" puts it back and the bar goes.
/// A right-click on a changed row opens its menu, which names the default and resets it too.
#[gpui::test]
fn a_changed_row_is_marked_and_its_reset_puts_it_back(cx: &mut TestAppContext) {
    let (_ws, cx) = settings_with(cx, |s| {
        s.show_hidden = true;
        s.show_extensions = false;
    });
    settings_category(cx, &t!("settings.page_browsing"));
    assert!(marked(cx, "show-hidden"));
    assert!(marked(cx, "show-extensions"));
    assert!(!marked(cx, "folder-sizes"), "a default setting has no bar");

    // The "↺", as a screen reader presses it.
    screen::click(cx, &reset_name("settings.show_hidden"));
    assert!(!settings(cx).show_hidden, "back to its default");
    assert!(!marked(cx, "show-hidden"), "and the bar goes");
    assert!(
        cx.debug_bounds("reset show-hidden").is_none(),
        "so does its reset"
    );

    // The row's menu from a right-click: it says what the default is.
    let bar = cx
        .debug_bounds("modified show-extensions")
        .expect("the bar is drawn");
    let at = gpui::point(bar.right() + gpui::px(40.), bar.center().y);
    cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    cx.run_until_parked();
    let popups: Vec<gpui::AnyWindowHandle> = cx.update(|_, cx| {
        crate::popup::open_popups(cx)
            .into_iter()
            .map(Into::into)
            .collect()
    });
    assert_eq!(popups.len(), 1, "the menu is open in its own window");
    let mut menu = VisualTestContext::from_window(popups[0], &cx.cx);
    screen::connect(&mut menu);
    let default = t!("settings.reset_to", value = t!("onboarding.on")).into_owned();
    assert!(
        screen::Screen::read(&mut menu)
            .with_role("ListBoxOption")
            .any(|n| n.label() == default),
        "the menu offers {default:?}"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(settings(cx).show_extensions);
    assert!(!marked(cx, "show-extensions"));
}

/// The "↺" is a stop of the page's Tab order; Enter on it resets the row and leaves the keyboard
/// on the row's own control. Shift+F10 on a changed row opens its menu, and Enter there resets it
/// with the keyboard staying where it was.
#[gpui::test]
fn the_reset_is_reached_by_keyboard_and_keeps_the_keyboard_on_the_row(cx: &mut TestAppContext) {
    let (_ws, cx) = settings_with(cx, |s| {
        s.show_hidden = true;
        s.show_extensions = false;
    });
    settings_category(cx, &t!("settings.page_browsing"));
    let name = reset_name("settings.show_hidden");
    let mut reached = false;
    for _ in 0..40 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        if focused(cx).1 == name {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab reaches {name:?}");
    press(cx, "enter");
    assert!(!settings(cx).show_hidden, "Enter resets the row");
    assert_eq!(
        focused(cx),
        ("Switch".to_owned(), t!("settings.show_hidden").into_owned()),
        "the keyboard stays on the row, on its switch"
    );

    // On to the next changed row's switch, and its menu from the keyboard.
    let extensions = t!("settings.show_extensions").into_owned();
    let mut on_switch = false;
    for _ in 0..20 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        if focused(cx) == ("Switch".to_owned(), extensions.clone()) {
            on_switch = true;
            break;
        }
    }
    assert!(on_switch, "Tab reaches the {extensions:?} switch");
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(settings(cx).show_extensions, "the menu's reset");
    assert_eq!(
        focused(cx),
        ("Switch".to_owned(), extensions),
        "the keyboard is still on the switch"
    );
}

/// "Reset all" asks first; Cancel changes nothing. Reset puts every setting back, on every page,
/// but not the favorites or the shortcuts; "Undo" brings the settings back and has the keyboard
/// first.
#[gpui::test]
fn reset_all_asks_keeps_the_users_lists_and_can_be_undone(cx: &mut TestAppContext) {
    let favorites = Some(vec![PathBuf::from(r"C:\r")]);
    let kept = favorites.clone();
    let (_ws, cx) = settings_with(cx, move |s| {
        s.show_hidden = true;
        s.sort_by = SortBy::Size;
        s.theme = ThemeMode::Dark;
        s.favorites = kept;
        s.shortcuts
            .insert("go_up".to_owned(), vec!["alt-u".to_owned()]);
    });
    let shortcuts = settings(cx).shortcuts;
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));

    click_at(cx, "settings-reset-all".to_owned());
    let title = tn!("settings.reset_all_title", 3).into_owned();
    assert_eq!(asked(cx), Some(title.clone()));
    click_at(cx, "settings-reset-cancel".to_owned());
    assert_eq!(asked(cx), None);
    assert!(settings(cx).show_hidden, "Cancel changes nothing");

    click_at(cx, "settings-reset-all".to_owned());
    assert_eq!(asked(cx), Some(title));
    click_at(cx, "settings-reset-confirm".to_owned());
    assert_eq!(asked(cx), None);
    let s = settings(cx);
    let defaults = Settings::default();
    assert_eq!(
        (s.show_hidden, s.sort_by, s.theme),
        (defaults.show_hidden, defaults.sort_by, defaults.theme),
        "every setting is back to its default"
    );
    assert_eq!(s.favorites, favorites, "the favorites stay");
    assert_eq!(s.shortcuts, shortcuts, "so do the shortcuts");
    assert_eq!(
        focused(cx),
        ("Button".to_owned(), t!("settings.reset_undo").into_owned()),
        "Undo has the keyboard"
    );

    press(cx, "enter");
    let s = settings(cx);
    assert_eq!(
        (s.show_hidden, s.sort_by, s.theme),
        (true, SortBy::Size, ThemeMode::Dark),
        "Undo brings them back"
    );
    assert_eq!(s.favorites, favorites);
}

/// "Reset this page" shows beside the title of a page with changed settings, says how many, and
/// resets only that page's.
#[gpui::test]
fn reset_this_page_resets_only_its_settings(cx: &mut TestAppContext) {
    let (_ws, cx) = settings_with(cx, |s| {
        s.show_hidden = true;
        s.sort_by = SortBy::Size;
        s.theme = ThemeMode::Dark;
    });
    assert!(
        cx.debug_bounds("settings-reset-page").is_none(),
        "General has no changes"
    );
    settings_category(cx, &t!("settings.page_browsing"));
    screen::connect(cx);
    let link = tn!("settings.reset_page", 2).into_owned();
    assert!(
        screen::Screen::read(cx)
            .with_role("Button")
            .any(|n| n.label() == link),
        "{link:?} is shown"
    );
    click_at(cx, "settings-reset-page".to_owned());
    assert!(asked(cx).is_some(), "it asks first");
    click_at(cx, "settings-reset-confirm".to_owned());
    let s = settings(cx);
    assert!(!s.show_hidden && s.sort_by == Settings::default().sort_by);
    assert_eq!(s.theme, ThemeMode::Dark, "another page's setting stays");
    assert!(
        cx.debug_bounds("settings-reset-page").is_none(),
        "nothing left to reset here"
    );
    assert_eq!(
        focused(cx),
        ("Button".to_owned(), t!("settings.reset_undo").into_owned())
    );
}

/// Changing a shortcut marks its row like a changed setting; its "↺" gives the default keys back.
#[gpui::test]
fn a_changed_shortcut_has_the_same_reset(cx: &mut TestAppContext) {
    let (_ws, cx) = settings_with(cx, |s| {
        s.shortcuts
            .insert("go_up".to_owned(), vec!["alt-u".to_owned()]);
    });
    settings_category(cx, &t!("settings.shortcuts"));
    // Only Go up's row, at the top of the list.
    click_at(cx, "shortcuts-search".to_owned());
    cx.simulate_input("up one");
    cx.run_until_parked();
    assert!(marked(cx, "shortcut go_up"));
    click_at(cx, "shortcut-reset-go_up".to_owned());
    assert!(settings(cx).shortcuts.is_empty());
    assert!(!marked(cx, "shortcut go_up"));
}
