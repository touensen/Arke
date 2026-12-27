// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: settings, the report card and the first-run card.

use super::*;

/// Accent hex field: shows the current color, applies only complete codes, and follows changes
/// made elsewhere. The actual color is process-wide and other tests run concurrently, so only the
/// setting is checked here; conversion is tested in theme.
#[gpui::test]
fn accent_hex_field_applies_complete_codes(cx: &mut TestAppContext) {
    use crate::settings::{Accent, SettingsStore};
    use gpui::Focusable;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    let set = |cx: &mut VisualTestContext, accent: Accent| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.accent = accent, cx));
        });
        cx.run_until_parked();
    };
    let chosen = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.accent)
    };

    set(cx, Accent::Color(0x8e_4ec6));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.appearance"));
    // A swatch's color: the code is under "Custom", closed until it is opened.
    assert!(cx.debug_bounds("accent-code").is_none());
    expand_card(cx, &t!("settings.custom"));
    assert!(cx.debug_bounds("accent-code").is_some());
    let input = read_settings(&ws, cx, |p, _| p.accent_input_for_test())
        .expect("settings page should have a hex field");
    assert_eq!(input.update(cx, |i, _| i.text().to_string()), "#8E4EC6");
    cx.update(|window, cx| {
        let handle = input.focus_handle(cx);
        window.focus(&handle, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("#0078d");
    cx.run_until_parked();
    assert_eq!(
        chosen(cx),
        Accent::Color(0x8e_4ec6),
        "incomplete hex code should not apply"
    );
    cx.simulate_input("4");
    cx.run_until_parked();
    assert_eq!(chosen(cx), Accent::Color(0x0078d4));

    // Changed elsewhere (swatch) while not typing: the hex field follows.
    cx.simulate_keystrokes("enter");
    set(cx, Accent::Color(0x2e_8b3a));
    assert_eq!(input.update(cx, |i, _| i.text().to_string()), "#2E8B3A");
    set(cx, Accent::Arke);
    assert_eq!(input.update(cx, |i, _| i.text().to_string()), "#C2410C");
}

/// #772: in a narrow window the categories are icons; resting the pointer on them opens their
/// names over the page, as the collapsed sidebar opens over the content, and moving away closes
/// them. A pass over them opens nothing, and a wide window has its names in the list.
#[gpui::test]
fn the_settings_icons_open_their_names_while_the_pointer_rests(cx: &mut TestAppContext) {
    use std::time::Duration;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(700.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    let none = gpui::Modifiers::none();
    let nav = cx
        .debug_bounds("settings-nav")
        .expect("the categories are drawn");
    let page = gpui::point(nav.right() + gpui::px(300.), nav.center().y);
    let open = |cx: &mut VisualTestContext| cx.debug_bounds("settings-nav-flyout").is_some();

    // Passing over them opens nothing.
    cx.simulate_mouse_move(nav.center(), None, none);
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.simulate_mouse_move(page, None, none);
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(!open(cx), "passed over, not rested");

    // Resting opens the names over the page, wider than the icons, from where they are.
    cx.simulate_mouse_move(nav.center(), None, none);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    let flyout = cx
        .debug_bounds("settings-nav-flyout")
        .expect("rested: the names open");
    assert!(flyout.size.width > nav.size.width);
    assert_eq!(flyout.left(), nav.left());

    // Moving away closes them after a moment.
    cx.simulate_mouse_move(page, None, none);
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert!(!open(cx), "the pointer left");

    // A wide window has the names in the list: nothing opens.
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(700.)));
    cx.run_until_parked();
    let nav = cx
        .debug_bounds("settings-nav")
        .expect("the categories are drawn");
    cx.simulate_mouse_move(nav.center(), None, none);
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(!open(cx), "the names are in the list");
}

/// The controls of the Settings page shown that leave their title less than a third of the row or
/// stick out of their card, and how many titles were measured. Each is found by what a screen
/// reader calls it, which is its row's title.
fn squeezed_rows(cx: &mut VisualTestContext) -> (usize, Vec<String>) {
    use crate::theme;
    let screen = super::screen::Screen::read(cx);
    let width = cx.update(|window, _| window.viewport_size().width);
    // The page's padding right of the cards, then a row's right of its control.
    let end = width - theme::paper_gap() - theme::s_32() - theme::s_16() + gpui::px(0.5);
    let nav = cx
        .debug_bounds("settings-nav")
        .expect("the categories are drawn");
    let heading = cx
        .debug_bounds("settings-page-title")
        .expect("the page has a title");
    let (mut measured, mut wrong) = (0, Vec::new());
    for role in ["ComboBox", "Switch", "Slider", "Button"] {
        for node in screen.with_role(role) {
            let name = node.label();
            // The element's id is its debug selector too.
            let Some(id) = node.element().rsplit('"').nth(1) else {
                continue;
            };
            let Some(control) = cx.debug_bounds(id.to_owned().leak()) else {
                continue;
            };
            // The sidebar, the categories and the window's own buttons.
            if control.left() < nav.right() || control.top() < heading.bottom() {
                continue;
            }
            let title = cx.debug_bounds(format!("row-text {name}").leak());
            if let Some(title) = title {
                measured += 1;
                let row = control.right() - title.left();
                if title.size.width < row / 3. - gpui::px(1.) {
                    wrong.push(format!(
                        "{name}: the title has {title:?} beside {control:?}"
                    ));
                }
            }
            // An expanding card's header is the whole row, its title in it.
            let header = title.is_some_and(|t| control.left() < t.left());
            if !header && control.right() > end {
                wrong.push(format!("{id} ({name}) ends past {end:?}: {control:?}"));
            }
        }
    }
    (measured, wrong)
}

/// #1825: at the window's narrowest with the sidebar open, every row's title keeps a third of it
/// and its control stays in the card, on every page with rows, in the languages with the longest
/// words, and with the interface at 150%. With the default size's slider beside the default view,
/// and that row's "↺" (it isn't at its default).
#[gpui::test]
fn settings_rows_keep_their_titles_in_a_narrow_window(cx: &mut TestAppContext) {
    const PAGES: [&str; 9] = [
        "settings.page_general",
        "settings.appearance",
        "settings.page_browsing",
        "settings.page_tabs_windows",
        "settings.page_sidebar_home",
        "settings.page_file_ops",
        "settings.search",
        "settings.context_menu",
        "settings.page_integration",
    ];
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.default_view = crate::explorer::ViewMode::Photos, cx);
        });
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    let mut wrong = Vec::new();
    for (locale, scale) in [
        ("en", 100),
        ("de", 100),
        ("pl", 100),
        ("vi", 100),
        ("th", 100),
        ("de", 150),
    ] {
        rust_i18n::set_locale(locale);
        crate::theme::set_scale(scale);
        // As narrow as the window goes at that scale, and tall enough for a whole page.
        cx.simulate_resize(gpui::size(
            crate::theme::scaled_px(720.),
            crate::theme::scaled_px(6000.),
        ));
        for page in PAGES {
            settings_category(cx, &t!(page));
            let (measured, squeezed) = squeezed_rows(cx);
            let at = format!("{locale} at {scale}%, {page}");
            if measured == 0 {
                wrong.push(format!("{at}: no row was measured"));
            }
            wrong.extend(squeezed.into_iter().map(|w| format!("{at}: {w}")));
        }
    }
    rust_i18n::set_locale("en");
    crate::theme::set_scale(100);
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The license line on the About page goes onto more lines in a narrow window instead of running
/// out of it (#1825).
#[gpui::test]
fn the_license_line_stays_in_a_narrow_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    let mut line = |width: f32| {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(2000.)));
        cx.run_until_parked();
        cx.debug_bounds("about-legal").expect("the license line")
    };
    let wide = line(1600.);
    let narrow = line(720.);
    assert!(narrow.right() < gpui::px(720.), "cut off: {narrow:?}");
    assert!(narrow.size.height > wide.size.height, "{narrow:?}");
}

/// #1825: the dropdown of "Back and forward" gives way to its title in a narrow window and has
/// its whole width again in a wide one; a screen reader reads its choice whole either way.
#[gpui::test]
fn a_dropdown_narrows_with_its_row(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_browsing"));
    let at = |cx: &mut VisualTestContext, width: f32| {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(5000.)));
        let screen = super::screen::Screen::read(cx);
        let said = screen
            .with_role("ComboBox")
            .find(|n| n.label() == t!("settings.nav_scope"))
            .expect("the dropdown is read by its row's title")
            .value()
            .to_owned();
        assert_eq!(said, t!("settings.nav_scope_across"), "{width} px wide");
        ["nav-scope", "sort-by"].map(|id| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} should be drawn"))
                .size
        })
    };
    let [narrow, _] = at(cx, 720.);
    let [wide, short] = at(cx, 1600.);
    assert!(
        narrow.width < wide.width,
        "narrow {narrow:?}, wide {wide:?}"
    );
    assert!(
        (narrow.height - wide.height).abs() < gpui::px(0.5),
        "one line either way"
    );
    // A short choice's button keeps the least width they all have.
    let least = crate::components::dropdown::min_w();
    assert!(short.width >= least - gpui::px(0.5), "{short:?}");
}

/// "Show in folder" of other programs only reaches Arke through the folder handler setting, so its
/// description says so in every language (#215).
#[test]
fn takeover_setting_mentions_show_in_folder() {
    for (locale, phrase) in [
        ("en", "Show in folder"),
        (
            "zh-TW",
            "\u{5728}\u{8CC7}\u{6599}\u{593E}\u{4E2D}\u{986F}\u{793A}",
        ),
        (
            "zh-CN",
            "\u{5728}\u{6587}\u{4EF6}\u{5939}\u{4E2D}\u{663E}\u{793A}",
        ),
    ] {
        let text = rust_i18n::t!("settings.takeover_desc", locale = locale).into_owned();
        assert!(text.contains(phrase), "{locale}: {text}");
    }
}

/// Settings backup: export to Downloads (a temp folder here); importing after changes restores
/// the exported state and can be undone. JSON that isn't Arke settings isn't applied.
#[gpui::test]
fn settings_export_import_and_undo(cx: &mut TestAppContext) {
    use crate::settings::{Density, SettingsStore};
    let tmp_dir = tempfile::tempdir().unwrap();
    let sandbox = tmp_dir.path().to_path_buf();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\b", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Downloads".into(),
        path: sandbox.clone(),
        kind: PlaceKind::Folder(KnownFolder::Downloads),
    });
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\b");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\b")(v) && v.places.len() > 1
    });
    let density = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.density)
    };
    let set_density = |cx: &mut VisualTestContext, d: Density| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.density = d, cx));
        });
    };
    // The card's result line, as a screen reader hears it (with any other message read out).
    let notes = |cx: &mut VisualTestContext| -> Vec<String> {
        let screen = screen::Screen::read(cx);
        screen
            .nodes()
            .filter(|n| matches!(n.role(), "Status" | "Alert"))
            .map(|n| n.label().to_owned())
            .collect()
    };
    let wait_note = |cx: &mut VisualTestContext, what: &str, pred: &dyn Fn(&str) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            if notes(cx).iter().any(|n| pred(n.as_str())) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for: {what} {:?}",
                notes(cx)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let exported_prefix = before_mark(&t!("backup.exported", path = MARK));
    let imported_prefix = before_mark(&t!("backup.imported", name = MARK));
    set_density(cx, Density::Compact);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_general"));
    expand_card(cx, &t!("backup.title"));
    press_as(cx, "Button", &t!("backup.export"));
    wait_note(cx, "export", &|n| n.starts_with(exported_prefix.as_str()));
    let exported: Vec<PathBuf> = std::fs::read_dir(&sandbox)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(exported.len(), 1, "{exported:?}");
    let file_name = exported[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        file_name.starts_with(&*t!("backup.file_stem"))
            && Path::new(&file_name)
                .extension()
                .is_some_and(|e| e == "json"),
        "{file_name}"
    );

    // Change, then import: back to the exported state.
    set_density(cx, Density::Comfortable);
    browse_to_import(cx, &shell, exported[0].clone());
    wait_note(cx, "import", &|n| n.starts_with(imported_prefix.as_str()));
    assert_eq!(density(cx), Density::Compact);

    // Undo restores the pre-import state.
    press_as(cx, "Button", &t!("backup.undo"));
    assert_eq!(density(cx), Density::Comfortable);

    // Other JSON isn't applied.
    let other = sandbox.join("package.json");
    std::fs::write(&other, br#"{"name": "x"}"#).unwrap();
    browse_to_import(cx, &shell, other);
    wait_note(cx, "rejected", &|n| n.contains(&*t!("backup.not_arke")));
    assert_eq!(density(cx), Density::Comfortable);
}

/// Picks `path` in the file dialog that the backup card's Browse opens, and waits for the dialog
/// (which runs off the UI thread) to be done.
pub(super) fn browse_to_import(cx: &mut VisualTestContext, shell: &FakeShell, path: PathBuf) {
    shell.picks.lock().push(Some(path));
    press_as(cx, "Button", &t!("settings.browse"));
    wait_shell_in(cx, "the file dialog", || shell.picks.lock().is_empty());
}

/// Settings › Search: while "Search this PC" is off, the settings that depend on it are covered
/// and clicks don't reach them; once it is on they work.
#[gpui::test]
fn search_settings_need_search_this_pc(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let skip_build = |cx: &mut VisualTestContext| settings(cx).search_skip_build_dirs;
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.search"));
    cx.run_until_parked();
    assert!(!settings(cx).global_search, "off by default");
    let click_switch = |cx: &mut VisualTestContext| {
        let bounds = cx
            .debug_bounds("search-skip-build")
            .expect("the skip build folders switch should be drawn");
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    };
    click_switch(cx);
    assert!(!skip_build(cx), "covered while whole-PC search is off");

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.global_search = true, cx));
    });
    cx.run_until_parked();
    click_switch(cx);
    assert!(skip_build(cx), "works once whole-PC search is on");
}

/// Settings › Search with whole-PC search off: the dimmed sections ignore clicks, but the wheel
/// over them still scrolls the page.
#[gpui::test]
fn the_wheel_over_dimmed_settings_scrolls_the_page(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(px(1200.), px(500.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.search"));
    cx.run_until_parked();
    assert!(!settings(cx).global_search, "off by default");
    let page = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.scroll_for_test())
            .expect("settings should be open")
            .0
    };
    assert_eq!(page(cx), px(0.));
    let over = cx
        .debug_bounds("search-skip-build")
        .expect("the skip build folders switch should be drawn")
        .center();
    cx.simulate_event(ScrollEvent {
        position: over,
        delta: ScrollDelta::Pixels(point(px(0.), px(-200.))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    assert!(
        page(cx) < px(0.),
        "the page should scroll, got {:?}",
        page(cx)
    );
}

/// Settings › Search: a service installed by another version of Arke offers Update next to
/// Remove, and says why; an up-to-date one shows only Remove.
#[gpui::test]
#[cfg_attr(
    not(any(windows, target_os = "linux")),
    ignore = "the background service is Windows' and Linux's"
)]
fn an_outdated_search_service_offers_an_update(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    cx.update(|_, cx| {
        crate::global_search::GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            crate::global_search::Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        );
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.global_search = true, cx));
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.search"));
    let set = |cx: &mut VisualTestContext, outdated: Option<&str>| {
        cx.update(|_, cx| {
            let global = crate::global_search::GlobalSearch::global(cx).expect("global search");
            global.update(cx, |g, cx| {
                g.service_installed = Some(true);
                g.service_outdated = outdated.map(str::to_owned);
                cx.notify();
            });
            cx.refresh_windows();
        });
        cx.run_until_parked();
    };
    set(cx, None);
    assert!(cx.debug_bounds("search-service").is_some(), "Remove");
    assert!(cx.debug_bounds("search-service-update").is_none());
    set(cx, Some("0.5.2"));
    assert!(cx.debug_bounds("search-service-update").is_some(), "Update");
    assert!(cx.debug_bounds("search-service").is_some(), "Remove stays");
}

/// Settings › Search › Drives: part of a name finds folders (no files) to leave out of the search,
/// Enter takes the first, and the box is empty and ready for the next. A full path works as
/// well; what is inside a folder left out isn't offered.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_to_exclude_is_found_by_name(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    let dir = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
    fs.insert_dir(
        r"C:\",
        vec![dir("Games"), dir("Work"), file("steam.txt", 1)],
    );
    fs.insert_dir(r"C:\Games", vec![dir("steamapps")]);
    fs.insert_dir(r"C:\Games\steamapps", vec![dir("steamcache")]);
    fs.insert_dir(r"C:\Games\steamapps\steamcache", vec![]);
    fs.insert_dir(r"C:\Work", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\Work");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2400.)));
    cx.update(|_, cx| {
        crate::global_search::GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            crate::global_search::Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        );
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.global_search = true, cx));
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.search"));
    let until = |cx: &mut VisualTestContext, what: &str, ok: &dyn Fn(&mut App) -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !cx.update(|_, cx| ok(cx)) {
            assert!(std::time::Instant::now() < deadline, "{what}");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until(cx, "the index", &|cx| {
        crate::global_search::GlobalSearch::local_service(cx)
            .is_some_and(|s| s.status().count.is_some() && s.status().scanning.is_none())
    });
    let found = |cx: &mut VisualTestContext, folder: &str| {
        let (place, name) = folder.rsplit_once('\\').unwrap();
        let button = format!("{name}, {}", t!("settings.index_hot_exclude"));
        let screen = super::screen::Screen::read(cx);
        screen
            .find(&button)
            .is_some_and(|b| b.description().trim_end_matches('\\') == place)
    };

    click_drawn(cx, "exclude-folder");
    let offered = |cx: &mut VisualTestContext, folder: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !found(cx, folder) {
            assert!(
                std::time::Instant::now() < deadline,
                "{folder} isn't offered"
            );
            std::thread::sleep(Duration::from_millis(5));
            cx.run_until_parked();
        }
    };
    cx.simulate_input("steam");
    offered(cx, r"C:\Games\steamapps\steamcache");
    assert!(found(cx, r"C:\Games\steamapps"));
    assert!(!found(cx, r"C:\steam.txt"), "folders only");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let excluded = settings(cx).search_excluded;
    assert_eq!(excluded, [PathBuf::from(r"C:\Games\steamapps")]);
    assert!(!found(cx, r"C:\Games\steamapps\steamcache"), "emptied");

    // The keyboard is still in the box. What is inside the one left out isn't offered; a full
    // path is.
    cx.simulate_input(r"C:\Games\steamapps\steamcache");
    cx.run_until_parked();
    assert!(!found(cx, r"C:\Games\steamapps\steamcache"));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(r"C:\Work");
    offered(cx, r"C:\Work");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(settings(cx).search_excluded.len(), 2);
}

/// Settings › Integration: while "Open folders in Arke" is on and programs running as
/// administrator still open File Explorer, the setting's row says so with "Fix", which asks for
/// approval again (#451, #629). Not while the setting is off, not once they reach Arke, and "Fix"
/// can't be pressed while a prompt is up.
#[cfg(windows)]
#[gpui::test]
fn admin_programs_line_offers_a_fix_while_the_setting_is_on(cx: &mut TestAppContext) {
    use crate::platform::takeover::{
        AdminProgramsJob, AdminProgramsStatus, set_admin_programs_for_test,
    };
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1400.)));
    let missing = AdminProgramsStatus {
        missing: true,
        busy: false,
    };
    let jobs = cx.update(|_, cx| set_admin_programs_for_test(missing, cx));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_integration"));
    cx.run_until_parked();
    assert!(!settings(cx).open_folders_in_arke, "off by default");
    assert!(
        cx.debug_bounds("takeover-admin-fix").is_none(),
        "setting off"
    );

    let turn = |cx: &mut VisualTestContext, on: bool| {
        cx.update(|_, cx| {
            SettingsStore::global(cx)
                .update(cx, |s, cx| s.update(|st| st.open_folders_in_arke = on, cx));
        });
        cx.run_until_parked();
    };
    turn(cx, true);
    let fix = cx
        .debug_bounds("takeover-admin-fix")
        .expect("the line and Fix show while the setting is on");
    cx.simulate_click(fix.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(jobs.try_recv().ok(), Some(AdminProgramsJob::Register));

    // While the prompt is up, Fix is shown but does nothing.
    let busy_jobs = cx.update(|_, cx| {
        set_admin_programs_for_test(
            AdminProgramsStatus {
                missing: true,
                busy: true,
            },
            cx,
        )
    });
    cx.run_until_parked();
    let fix = cx
        .debug_bounds("takeover-admin-fix")
        .expect("still shown while busy");
    cx.simulate_click(fix.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(busy_jobs.try_recv().is_err(), "disabled while busy");

    let _ = cx.update(|_, cx| set_admin_programs_for_test(AdminProgramsStatus::default(), cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("takeover-admin-fix").is_none(), "reached");

    let _ = cx.update(|_, cx| set_admin_programs_for_test(missing, cx));
    turn(cx, false);
    assert!(cx.debug_bounds("takeover-admin-fix").is_none(), "off again");
}

/// Opens Settings › Integration with Windows' direct launch `forced` on or off, and says whether
/// the taskbar icon note shows with "Open folders in Arke" off, then on.
fn icon_note_shown(cx: &mut TestAppContext, forced: bool) -> (bool, bool) {
    use crate::platform::takeover::DirectLaunchForTest;
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1400.)));
    cx.update(|_, cx| cx.set_global(DirectLaunchForTest(forced)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_integration"));
    cx.run_until_parked();
    let off = cx.debug_bounds("takeover-icon-note").is_some();
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.open_folders_in_arke = true, cx);
        });
    });
    cx.run_until_parked();
    (off, cx.debug_bounds("takeover-icon-note").is_some())
}

/// #1281: where Windows sends the taskbar's File Explorer icon straight to File Explorer, the
/// setting says so, but only while it is on.
#[gpui::test]
fn taskbar_icon_note_shows_only_with_direct_launch(cx: &mut TestAppContext) {
    assert_eq!(icon_note_shown(cx, true), (false, true));
}

/// #1281: on a PC without direct launch there is nothing to say.
#[gpui::test]
fn taskbar_icon_note_is_absent_without_direct_launch(cx: &mut TestAppContext) {
    assert_eq!(icon_note_shown(cx, false), (false, false));
}

/// Settings › About › Show settings file shows the file in Arke, selected, in a tab of its own
/// (as every other "show in Arke" does, #2045) and leaves File Explorer alone (someone who opens
/// folders in Arke expects Arke there too).
#[gpui::test]
fn the_settings_file_is_shown_in_arke(cx: &mut TestAppContext) {
    let path = crate::settings::default_path().expect("APPDATA is set");
    let dir = path.parent().expect("settings folder").to_path_buf();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    fs.insert_dir(
        dir.to_str().expect("UTF-8 path"),
        vec![file("folder_views.json", 1), file("settings.json", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    let button = cx
        .debug_bounds("reveal-settings")
        .expect("the settings file card should be drawn");
    let tabs_before = ws.update(cx, |ws, cx| tab_paths(ws, cx));
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let folder = dir.to_str().expect("UTF-8 path").to_owned();
    wait_until(cx, &view, "the settings folder", loaded(&folder));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["settings.json"]);
    let tabs = ws.update(cx, |ws, cx| tab_paths(ws, cx));
    assert_eq!(tabs.len(), tabs_before.len() + 1, "a new tab: {tabs:?}");
    assert_eq!(
        tabs[..tabs_before.len()],
        tabs_before[..],
        "the tabs there were stay as they were"
    );
    assert_eq!(
        tabs.last().and_then(Option::as_deref),
        Some(dir.as_path()),
        "the folder is the new, last tab"
    );
    assert!(
        ws.update(cx, |ws, _| ws.settings_panel_for_test().is_some()),
        "Settings stays open in its tab"
    );
    assert!(
        shell.revealed.lock().is_empty(),
        "File Explorer isn't opened"
    );
}

/// Settings › About › Report a problem: Copy next to the e-mail address puts the address on the
/// clipboard, off the UI thread.
#[gpui::test]
fn the_report_card_copies_the_support_address(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    // Tall enough that the whole card is in view.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2400.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    // The report is there already: written in the background, it would move the button when it
    // comes in.
    cx.update(|_, cx| Workspace::set_report_text_for_test("report".to_owned(), cx));
    expand_card(cx, &t!("report.title"));
    let copy = cx
        .debug_bounds("report-email-copy")
        .expect("the address has a Copy button");
    cx.simulate_click(copy.center(), gpui::Modifiers::none());
    wait_shell_in(cx, "the copy", || shell.clipboard_text.lock().is_some());
    assert_eq!(
        shell.clipboard_text.lock().as_deref(),
        Some("service@koimsurai.com")
    );
}

/// Settings › About › Report a problem: "Copy report" of a long one puts no more on the clipboard
/// than a GitHub issue takes, its newest log lines (#1584). The card shows all of it, as the saved
/// file has.
#[gpui::test]
fn a_long_report_is_copied_as_far_as_it_fits(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2400.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    let report_of = |lines: u32| {
        let line = |i| format!("[12:00] 第 {i} 行記錄，一段文字\n");
        let log: String = (0..lines).map(line).collect();
        format!("## x\n\n## {}\n\n```\n{log}```\n", t!("report.log"))
    };
    let report = report_of(2000);
    cx.update(|_, cx| Workspace::set_report_text_for_test(report.clone(), cx));
    expand_card(cx, &t!("report.title"));
    let copied = |cx: &mut VisualTestContext| {
        *shell.clipboard_text.lock() = None;
        let copy = cx.debug_bounds("report-copy").expect("Copy report");
        cx.simulate_click(copy.center(), gpui::Modifiers::none());
        wait_shell_in(cx, "the copy", || shell.clipboard_text.lock().is_some());
        shell.clipboard_text.lock().clone().unwrap()
    };
    assert_eq!(copied(cx), report, "one that fits is copied whole");

    cx.update(|_, cx| Workspace::set_report_text_for_test(report_of(9000), cx));
    cx.run_until_parked();
    let text = copied(cx);
    assert!(text.chars().count() <= 55_000, "{}", text.chars().count());
    assert!(text.starts_with("## x\n"));
    assert!(text.contains("```\n…\n[12:00] 第 "));
    assert!(text.ends_with("第 8999 行記錄，一段文字\n```\n"));
}

/// Settings › About › Report a problem: the wheel over the report text scrolls the text, not the
/// page, until the text reaches its end; then the page takes over.
#[gpui::test]
fn the_wheel_over_the_report_scrolls_the_report_first(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    // Short enough that the page itself scrolls.
    cx.simulate_resize(gpui::size(px(1200.), px(600.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    expand_card(cx, &t!("report.title"));
    let report: Vec<String> = (0..200).map(|i| format!("- line {i}")).collect();
    cx.update(|_, cx| Workspace::set_report_text_for_test(report.join("\n"), cx));
    cx.run_until_parked();
    let offsets = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.scroll_for_test()).expect("settings should be open")
    };
    let preview = |cx: &mut VisualTestContext| {
        cx.debug_bounds("report-preview")
            .expect("the report text should be drawn")
    };
    let wheel = |cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, dy: f32| {
        cx.simulate_event(ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
    };
    assert_eq!(offsets(cx), (px(0.), px(0.)));

    // Above the report (still below the window's edge), the wheel scrolls the page, which brings
    // the report into view.
    let above = point(preview(cx).origin.x, px(300.));
    wheel(cx, above, -400.);
    let (page, text) = offsets(cx);
    assert!(page < px(0.), "the page scrolls: {page:?}");
    assert_eq!(text, px(0.));

    // Over the report, the report scrolls and the page stays.
    let over = preview(cx).center();
    wheel(cx, over, -60.);
    let (still, text) = offsets(cx);
    assert!(text < px(0.), "the report text scrolls: {text:?}");
    assert_eq!(still, page, "the page stays put");
    // Back up too.
    wheel(cx, over, 30.);
    assert_eq!(offsets(cx), (page, text + px(30.)));
    let text = text + px(30.);

    // At the end of the text, the page scrolls instead.
    for _ in 0..100 {
        let over = preview(cx).center();
        wheel(cx, over, -60.);
    }
    let (after, end) = offsets(cx);
    assert!(end < text, "{end:?}");
    assert!(after < page, "then the page scrolls: {after:?}");
}

/// Browse buttons: the file dialog runs off the UI thread with a filter for the card, and the
/// chosen file is applied; Cancel changes nothing.
#[gpui::test]
fn browse_buttons_apply_the_chosen_file(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    // Browse on the card shown, with `pick` chosen in the dialog (`None`: Cancel).
    let browse = |cx: &mut VisualTestContext, pick: Option<&str>| {
        shell.picks.lock().push(pick.map(PathBuf::from));
        press_as(cx, "Button", &t!("settings.browse"));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !shell.picks.lock().is_empty() {
            assert!(Instant::now() < deadline, "file dialog never ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Let the result come back to the UI thread.
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    settings_category(cx, &t!("settings.appearance"));
    expand_card(cx, &t!("settings.background"));
    browse(cx, None);
    assert_eq!(
        settings(cx).background_image,
        None,
        "cancel changes nothing"
    );
    browse(cx, Some(r"C:\pics\sky.png"));
    assert_eq!(
        settings(cx).background_image,
        Some(PathBuf::from(r"C:\pics\sky.png"))
    );
    let request = shell.pick_requests.lock().last().cloned().unwrap();
    assert!(request.patterns.contains("*.png"), "{request:?}");

    settings_category(cx, &t!("settings.context_menu"));
    browse(cx, Some(r"C:\tools\editor.exe"));
    assert_eq!(
        settings(cx).open_with_extra,
        vec![PathBuf::from(r"C:\tools\editor.exe")]
    );
    let request = shell.pick_requests.lock().last().cloned().unwrap();
    assert_eq!(request.patterns, "*.exe");
}

/// "A folder you choose" for new windows (#1841) and new tabs (#781): picking it asks for the
/// folder, and nothing changes when none is chosen; the folder stays for the next time.
#[gpui::test]
fn a_folder_of_your_choice_is_asked_for(cx: &mut TestAppContext) {
    use crate::settings::{NewTabAction, StartLocation};
    let p = |path: &str| PathBuf::from(path);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_tabs_windows"));
    // The first or the last of a list's few choices: the arrows stop there.
    let list = |cx: &mut VisualTestContext, title: &str, key: &str| {
        press_as(cx, "ComboBox", title);
        for _ in 0..8 {
            cx.simulate_keystrokes(key);
        }
        cx.simulate_keystrokes("enter");
        super::dialog_keys::release(cx, "enter");
        cx.run_until_parked();
    };
    let dialogs = || shell.pick_requests.lock().len();
    let wait = |cx: &mut VisualTestContext, done: &dyn Fn(&crate::settings::Settings) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            let now = settings(cx);
            if done(&now) && shell.picks.lock().is_empty() {
                return now;
            }
            assert!(Instant::now() < deadline, "the folder never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let start = t!("settings.start").into_owned();
    let new_tab = t!("settings.new_tab").into_owned();

    let before = settings(cx);
    shell.picks.lock().push(None);
    list(cx, &start, "down");
    let after = wait(cx, &|_| dialogs() == 1);
    assert_eq!(after.start_location, before.start_location, "cancelled");
    assert!(shell.pick_requests.lock()[0].folders, "asks for a folder");

    shell.picks.lock().push(Some(p(r"C:\mine")));
    list(cx, &start, "down");
    let now = wait(cx, &|s| s.start_folder.is_some());
    assert_eq!(now.start_location, StartLocation::Folder);
    assert_eq!(now.start_folder, Some(p(r"C:\mine")));
    assert_eq!(now.new_tab, before.new_tab, "new tabs have their own");

    shell.picks.lock().push(Some(p(r"C:\tabs")));
    list(cx, &new_tab, "down");
    let now = wait(cx, &|s| s.new_tab_folder.is_some());
    assert_eq!(now.new_tab, NewTabAction::Folder);
    assert_eq!(now.start_folder, Some(p(r"C:\mine")));

    // Another choice and back: the folder is known, so nothing is asked.
    let asked = dialogs();
    list(cx, &start, "up");
    assert_ne!(settings(cx).start_location, StartLocation::Folder);
    list(cx, &start, "down");
    assert_eq!(settings(cx).start_location, StartLocation::Folder);
    assert_eq!(settings(cx).start_folder, Some(p(r"C:\mine")));
    assert_eq!(dialogs(), asked);
}

/// #1408: the weights the chosen font comes in are listed under it and apply at once; another
/// font starts at its regular weight, and one with a single weight offers none.
#[gpui::test]
fn the_font_can_be_heavier(cx: &mut TestAppContext) {
    use crate::theme;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.appearance"));
    let title = t!("settings.font_weight").into_owned();
    let offered = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        super::screen::Screen::read(cx)
            .with_role("ComboBox")
            .find(|n| n.label() == title)
            .map(|n| n.value().to_owned())
    };
    // Read on a thread of its own.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while offered(cx).as_deref() != Some("Regular") {
        assert!(std::time::Instant::now() < deadline, "no weights");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    press_as(cx, "ComboBox", &title);
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("enter");
    super::dialog_keys::release(cx, "enter");
    assert_eq!(offered(cx).as_deref(), Some("Semibold"));
    assert_eq!(settings(cx).font_weight, 600);
    assert_eq!(theme::fw_text(), gpui::FontWeight(600.));
    assert_eq!(
        theme::ui_font_at(gpui::FontWeight::NORMAL).weight,
        gpui::FontWeight(600.),
        "text is measured as it is drawn"
    );

    let panel = ws
        .read_with(cx, |ws, _| ws.settings_panel_for_test())
        .expect("Settings is open");
    panel.update(cx, |p, cx| {
        p.set_fonts_for_test(&["Plain".to_owned()]);
        cx.notify();
    });
    cx.run_until_parked();
    press_as(cx, "ComboBox", &t!("settings.font"));
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("enter");
    super::dialog_keys::release(cx, "enter");
    assert_eq!(offered(cx), None, "one weight is no choice");
    let now = settings(cx);
    assert_eq!((now.font.as_str(), now.font_weight), ("Plain", 400));
    assert_eq!(theme::fw_text(), gpui::FontWeight::NORMAL);
}

/// Settings › About › Remove Arke: the confirmation opens over the page, "Keep my settings"
/// toggles, and Esc closes it without removing anything.
#[cfg(windows)]
#[gpui::test]
fn uninstall_asks_before_removing(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("uninstall-open").is_some(),
        "the About page shows the remove button"
    );
    assert!(
        cx.debug_bounds("about-source").is_some() && cx.debug_bounds("about-licenses").is_some(),
        "the license line links to the source code and the license texts"
    );
    press_as(cx, "Button", &t!("uninstall.button"));
    assert_eq!(uninstall_asked(cx), Some(false));
    assert!(cx.debug_bounds("uninstall-confirm").is_some());
    let keep = cx
        .debug_bounds("uninstall-keep")
        .expect("the keep settings box is drawn");
    cx.simulate_click(keep.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(uninstall_asked(cx), Some(true));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(uninstall_asked(cx), None);
    assert!(
        cx.debug_bounds("uninstall-open").is_some(),
        "Esc closes the dialog, not the settings page"
    );
}

/// Whether the Remove Arke confirmation is shown, as a screen reader finds it, and then whether
/// its "Keep my settings" box is ticked.
#[cfg(windows)]
fn uninstall_asked(cx: &mut VisualTestContext) -> Option<bool> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let title = t!("uninstall.confirm_title");
    let dialog = screen
        .nodes()
        .find(|n| matches!(n.role(), "Dialog" | "AlertDialog") && n.label() == title)?;
    let keep = t!("uninstall.keep");
    let ticked = dialog
        .descendants()
        .into_iter()
        .find(|n| n.label() == keep)
        .expect("the confirmation has the keep settings box")
        .toggled()
        == Some("True");
    Some(ticked)
}

/// The note after a first run's Get started stays in the bottom right while it slides in: the
/// slide sets `left` and `top`, which on the placed box itself pinned such a card to the top left,
/// as tall as the window (tests run with motion off, which hid it).
#[gpui::test]
fn welcome_tip_stays_in_the_corner_with_motion_on(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
    crate::motion::force_for_test(true);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.set_first_run_for_test(true);
            cx.notify();
        });
    });
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds("welcome-skip")
        .expect("a first run opens the welcome page");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    for wait in [0, 50, 400] {
        cx.executor().advance_clock(Duration::from_millis(wait));
        cx.run_until_parked();
        let b = cx.debug_bounds("welcome-tip").expect("the note is drawn");
        assert!(
            b.origin.x > gpui::px(1000.)
                && b.origin.y > gpui::px(100.)
                && b.size.height < gpui::px(900.),
            "after {wait} ms: {b:?}"
        );
    }
    crate::motion::force_for_test(false);
}

/// While the settings file can't be read, a note in the corner says that nothing is saved, in
/// place of the others there, until it is closed.
#[gpui::test]
fn a_note_says_that_settings_are_not_saved(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    assert!(cx.debug_bounds("unsaved-note").is_none());
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.unsaved_note = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("unsaved-note").is_some());
    let close = cx.debug_bounds("unsaved-note-close").expect("drawn");
    cx.simulate_click(close.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("unsaved-note").is_none());
}

/// Settings › File operations › Copy and move: the dropdown for a drag with no key held opens on
/// the current choice, and picking the other one changes the setting (the store writes it to
/// disk).
#[gpui::test]
fn the_drag_default_dropdown_shows_and_changes_the_setting(cx: &mut TestAppContext) {
    use crate::explorer::drop_policy::DragDefault;
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    // Tall enough that the whole File operations page is in view.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(4000.)));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.drag_default = DragDefault::Copy, cx);
        });
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_file_ops"));
    cx.run_until_parked();
    let cursor = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.dropdown_cursor_for_test())
            .flatten()
            .expect("the list is open")
    };

    let button = cx
        .debug_bounds("drag-default")
        .expect("the drag dropdown is drawn on the File operations page");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cursor(cx), (1, false), "the list opens on \"Always copy\"");

    cx.simulate_keystrokes("up");
    assert_eq!(cursor(cx), (0, true));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(settings(cx).drag_default, DragDefault::Explorer);
    assert_eq!(
        read_settings(&ws, cx, |p, _| p.dropdown_cursor_for_test()).flatten(),
        None,
        "Enter closes the list"
    );
}
