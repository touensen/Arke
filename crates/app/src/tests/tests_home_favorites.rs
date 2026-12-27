// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the favorites on the Home page (#173): the same list, order and names as the
//! sidebar tiles, following edits made there.

use super::*;
use crate::settings::{Settings, SettingsStore};

fn p(name: &str) -> PathBuf {
    PathBuf::from(r"C:\w").join(name)
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

fn refresh(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// The favorite cards Home shows, in order, as `(folder, name)`: the name a screen reader reads,
/// the folder from the card's id (`home-quick-<path>`).
fn listed(_ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<(PathBuf, String)> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    assert!(
        screen
            .with_role("Heading")
            .any(|n| n.label() == t!("home.drives")),
        "Home is open"
    );
    screen
        .in_order()
        .into_iter()
        .filter(|n| n.role() == "Button")
        .filter_map(|n| {
            // The id as GPUI prints it: `Name("home-quick-C:\\w\\a")`.
            let path = n
                .element()
                .strip_prefix("Name(\"home-quick-")?
                .strip_suffix("\")")?;
            Some((
                PathBuf::from(path.replace("\\\\", "\\")),
                n.label().to_owned(),
            ))
        })
        .collect()
}

/// Home lists the sidebar's favorites in its order with the names given to them, and follows
/// edits made in the sidebar without reopening.
#[gpui::test]
fn home_lists_the_sidebar_favorites(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let names = ["a", "b", "c"];
    fs.insert_dir(r"C:\w", names.iter().map(|n| dir(n)).collect());
    for name in names {
        fs.insert_dir(p(name), Vec::new());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| {
        st.favorites = Some(vec![p("c"), p("a")]);
        st.favorite_names
            .insert(crate::place_names::key(&p("a")), "Alpha".to_owned());
    });
    open_home(cx, false);
    refresh(cx);
    assert_eq!(
        listed(&ws, cx),
        [(p("c"), "c".to_owned()), (p("a"), "Alpha".to_owned())],
        "same order, same custom names"
    );

    // Editing the favorites (as the sidebar does) shows on the open page.
    change(cx, |st| st.favorites = Some(vec![p("b")]));
    refresh(cx);
    assert_eq!(listed(&ws, cx), [(p("b"), "b".to_owned())]);

    change(cx, |st| st.favorites = Some(Vec::new()));
    refresh(cx);
    assert!(listed(&ws, cx).is_empty(), "no favorites, no cards");
}

/// "Show all as list" in the sidebar leaves Home's cards as they were (#1602), files of the list
/// left out; moving a card moves the folder in the list, and the list stays one.
#[gpui::test]
fn home_keeps_its_cards_when_the_sidebar_lists_the_favorites(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let names = ["a", "b", "c"];
    fs.insert_dir(r"C:\w", names.iter().map(|n| dir(n)).collect());
    for name in names {
        fs.insert_dir(p(name), Vec::new());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pin_file(&p("notes.txt"));
    });
    open_home(cx, false);
    refresh(cx);
    let tiles = listed(&ws, cx);
    assert_eq!(tiles.len(), 2);
    change(cx, |st| {
        st.set_favorites_in_list(true, &[]);
        st.pinned.push(p("c"));
    });
    refresh(cx);
    let shown = |cx: &mut VisualTestContext| -> Vec<PathBuf> {
        listed(&ws, cx).into_iter().map(|(p, _)| p).collect()
    };
    assert_eq!(shown(cx), [p("a"), p("b"), p("c")]);

    // a takes c's place: past the file between them, which keeps its own.
    change(cx, |st| {
        let slot = st.home_slot(&p("a"), 2);
        st.place_pin(&p("a"), slot, &[]);
    });
    refresh(cx);
    assert_eq!(shown(cx), [p("b"), p("c"), p("a")]);
    cx.update(|_, cx| {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        assert_eq!(settings.pinned, [p("b"), p("notes.txt"), p("c"), p("a")]);
        assert!(settings.favorites_in_list());
    });
}

/// A favorite card dragged over another on Home takes its place, saved as the sidebar's order.
#[gpui::test]
fn home_favorites_reorder_by_drag(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    let names = ["a", "b", "c"];
    fs.insert_dir(r"C:\w", names.iter().map(|n| dir(n)).collect());
    for name in names {
        fs.insert_dir(p(name), Vec::new());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b"), p("c")]));
    open_home(cx, false);
    refresh(cx);
    let card = |cx: &mut VisualTestContext, name: &str| {
        let selector: &'static str = format!("home-favorite {name}").leak();
        cx.debug_bounds(selector).expect("card drawn")
    };
    let a = card(cx, "a");
    let c = card(cx, "c");
    cx.simulate_mouse_down(a.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        a.center() + point(px(8.), px(2.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    cx.simulate_mouse_move(c.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    cx.simulate_mouse_up(c.center(), MouseButton::Left, Modifiers::none());
    refresh(cx);
    let order = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .favorites
            .clone()
    });
    assert_eq!(order, Some(vec![p("b"), p("c"), p("a")]));
    let shown: Vec<PathBuf> = listed(&ws, cx).into_iter().map(|(p, _)| p).collect();
    assert_eq!(shown, [p("b"), p("c"), p("a")], "Home shows the new order");
}

/// Home doesn't show the groups: a card that passes one and comes back, or whose drag is given up,
/// is in none after (#1272).
#[gpui::test]
fn a_card_that_comes_back_on_home_joins_no_group(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a"), dir("b")]);
    for name in ["a", "b"] {
        fs.insert_dir(p(name), Vec::new());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| {
        st.favorites = Some(Vec::new());
        st.pinned = vec![p("a"), p("b")];
        st.favorite_groups = vec![crate::settings::FavoriteGroup {
            name: "Work".to_owned(),
            collapsed: false,
            items: vec![p("b")],
        }];
    });
    open_home(cx, false);
    refresh(cx);
    let saved = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let group = settings.favorite_groups[0].items.clone();
            (settings.pinned.clone(), group)
        })
    };
    let card = |cx: &mut VisualTestContext, selector: &'static str| {
        cx.debug_bounds(selector).expect("card drawn").center()
    };
    let (a, b) = (card(cx, "home-favorite a"), card(cx, "home-favorite b"));
    let before = saved(cx);
    let left = Some(MouseButton::Left);
    for escape in [false, true] {
        cx.simulate_mouse_down(a, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(a + point(px(8.), px(2.)), left, Modifiers::none());
        refresh(cx);
        cx.simulate_mouse_move(b, left, Modifiers::none());
        refresh(cx);
        let both = vec![p("b"), p("a")];
        assert_eq!(saved(cx), (both.clone(), both), "in the group it is over");
        if escape {
            cx.simulate_keystrokes("escape");
        } else {
            cx.simulate_mouse_move(a, left, Modifiers::none());
        }
        refresh(cx);
        assert_eq!(saved(cx), before, "escape: {escape}");
        cx.simulate_mouse_up(a, MouseButton::Left, Modifiers::none());
        refresh(cx);
        assert_eq!(saved(cx), before);
    }
}

/// A click on a Home card follows "Single click to open" like the recent files: with it off, one
/// click only picks the card and a double click opens it; with it on, one click opens (#426).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_cards_follow_the_single_click_setting(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a")]);
    fs.insert_dir(p("a"), Vec::new());
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| st.favorites = Some(vec![p("a")]));
    let click = |cx: &mut VisualTestContext, click_count: usize| {
        let at = cx
            .debug_bounds("home-favorite a")
            .expect("card drawn")
            .center();
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
        });
        cx.run_until_parked();
    };
    let home_open = |_: &Entity<Workspace>, cx: &mut VisualTestContext| {
        shown_page(cx) == Some(t!("home.title").into_owned())
    };
    let open_home = |ws: &Entity<Workspace>, cx: &mut VisualTestContext| {
        open_home(cx, false);
        refresh(cx);
        assert!(home_open(ws, cx), "Home is open");
    };

    cx.update(|_, cx| crate::prefs::apply(&Settings::default(), cx));
    open_home(&ws, cx);
    click(cx, 1);
    assert!(
        home_open(&ws, cx),
        "double-click mode: one click doesn't open"
    );
    refresh(cx);
    click(cx, 1);
    click(cx, 2);
    assert!(
        !home_open(&ws, cx),
        "double-click mode: a double click opens"
    );
    wait_until(cx, &view, "folder", loaded(r"C:\w\a"));

    cx.update(|_, cx| {
        crate::prefs::apply(
            &Settings {
                single_click: true,
                ..Settings::default()
            },
            cx,
        );
    });
    open_home(&ws, cx);
    click(cx, 1);
    assert!(!home_open(&ws, cx), "single-click mode: one click opens");
    wait_until(cx, &view, "folder", loaded(r"C:\w\a"));
    cx.update(|_, cx| crate::prefs::apply(&Settings::default(), cx));
}

/// Hiding the sidebar's Favorites section takes Home's favorite cards with it (#539), showing it
/// again brings them back, and collapsing it keeps them.
#[gpui::test]
fn home_follows_hidden_favorites(cx: &mut TestAppContext) {
    use crate::settings::SidebarSection;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a")]);
    fs.insert_dir(p("a"), Vec::new());
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| st.favorites = Some(vec![p("a")]));
    open_home(cx, false);
    refresh(cx);
    let card_drawn = |cx: &mut VisualTestContext| cx.debug_bounds("home-favorite a").is_some();
    assert!(card_drawn(cx), "the card is shown");

    change(cx, |st| st.set_hidden(SidebarSection::Favorites, true));
    refresh(cx);
    assert!(!card_drawn(cx), "hidden in the sidebar: no card on Home");

    change(cx, |st| st.set_hidden(SidebarSection::Favorites, false));
    refresh(cx);
    assert!(card_drawn(cx), "shown again: the card is back");

    change(cx, |st| st.toggle_collapsed(SidebarSection::Favorites));
    refresh(cx);
    assert!(card_drawn(cx), "collapsed is not hidden: the card stays");
}

/// Each part of Home hides on its own (#1551): a hidden part draws nothing and reads nothing. With
/// nothing to show (the only part left is the list Windows turned off) the page says so, and its
/// button opens Settings.
#[gpui::test]
fn home_parts_hide_on_their_own(cx: &mut TestAppContext) {
    use crate::settings::HomePart;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a")]);
    fs.insert_dir(p("a"), Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell
        .recent_off
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.set_home_shows(HomePart::Drives, false);
        st.set_home_shows(HomePart::Recent, false);
    });
    screen::connect(cx);
    open_home(cx, false);
    refresh(cx);
    let headings = |cx: &mut VisualTestContext| -> Vec<String> {
        screen::Screen::read(cx)
            .with_role("Heading")
            .map(|n| n.label().to_owned())
            // The sidebar's.
            .filter(|label| *label != t!("sidebar.tabs"))
            .collect()
    };
    assert_eq!(headings(cx), [t!("sidebar.favorites").into_owned()]);
    assert_eq!(
        *shell.recent_limit.lock(),
        None,
        "the recent files weren't read"
    );
    assert!(cx.debug_bounds("home-open-settings").is_none());

    change(cx, |st| {
        st.set_home_shows(HomePart::Recent, true);
        st.set_home_shows(HomePart::Favorites, false);
        st.set_home_shows(HomePart::Network, false);
    });
    // The list is asked for, and goes once Windows' answer is there.
    let deadline = Instant::now() + Duration::from_secs(20);
    while cx.debug_bounds("home-open-settings").is_none() {
        assert!(Instant::now() < deadline, "the page never said it is empty");
        std::thread::sleep(Duration::from_millis(10));
        refresh(cx);
    }
    assert!(headings(cx).is_empty(), "no part is left");
    click_drawn(cx, "home-open-settings");
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));
}

/// A right click on a part's heading hides that part, as its switch in Settings does, or goes to
/// that switch.
#[gpui::test]
fn a_heading_s_menu_hides_its_part(cx: &mut TestAppContext) {
    use crate::settings::HomePart;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", Vec::new());
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    open_home(cx, false);
    refresh(cx);
    let right_click = |cx: &mut VisualTestContext, heading: &'static str| {
        let at = cx.debug_bounds(heading).expect("the heading").center();
        let none = gpui::Modifiers::none();
        cx.simulate_mouse_down(at, gpui::MouseButton::Right, none);
        cx.simulate_mouse_up(at, gpui::MouseButton::Right, none);
        cx.run_until_parked();
    };

    right_click(cx, "home-section-recent");
    let hide = t!("layout.hide_item", name = t!("home.recent")).into_owned();
    side_menus::pick(cx, &hide);
    refresh(cx);
    let shows = |cx: &mut VisualTestContext, part| {
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.home_shows(part))
    };
    assert!(!shows(cx, HomePart::Recent));
    assert!(shows(cx, HomePart::Drives), "only that one");
    assert!(cx.debug_bounds("home-section-recent").is_none());

    right_click(cx, "home-section-drives");
    side_menus::pick(cx, &t!("cmd.open_settings"));
    refresh(cx);
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));
}

/// Home turned off, by its own switch or with its last part (they are the same to everything
/// here): the page that is open closes onto its folder, Back doesn't lead to it, and what would
/// open it opens the user folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_that_is_off_opens_nowhere(cx: &mut TestAppContext) {
    use crate::settings::{HomePart, NewTabAction, SidebarSection};
    let user = crate::app_windows::home_folder();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("w")]);
    fs.insert_dir(r"C:\w", vec![dir("a")]);
    fs.insert_dir(p("a"), Vec::new());
    fs.insert_dir(user.clone(), Vec::new());
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    let folder = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| {
            let shown = ws.active_view().read(cx).display_path();
            shown.map(Path::to_path_buf)
        })
    };

    // By its last part, with the page open.
    open_home(cx, false);
    assert_eq!(shown_page(cx), Some(t!("home.title").into_owned()));
    change(cx, |st| {
        st.new_tab = NewTabAction::Home;
        for part in [
            HomePart::Favorites,
            HomePart::Drives,
            HomePart::Network,
            HomePart::Recent,
        ] {
            st.set_home_shows(part, false);
        }
    });
    refresh(cx);
    assert_eq!(shown_page(cx), None, "the page is closed");
    assert_eq!(folder(cx), Some(PathBuf::from(r"C:\w")));
    assert!(cx.debug_bounds("open-home").is_none(), "nor is its row");
    let back = view.update(cx, |v, _| v.history_menu(true));
    assert_eq!(back, [], "Back has nowhere to go");

    // The command and Ctrl+T open the user folder.
    cx.dispatch_action(crate::workspace::GoHome);
    refresh(cx);
    assert_eq!(shown_page(cx), None);
    assert_eq!(folder(cx), Some(user.clone()));
    let tabs = tab_names(cx).len();
    cx.dispatch_action(crate::workspace::OpenPalette);
    refresh(cx);
    assert_eq!(tab_names(cx).len(), tabs + 1);
    assert_eq!(folder(cx), Some(user));

    // Up from a drive's root stays there.
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "the drive", loaded(r"C:\"));
    cx.dispatch_action(crate::explorer::GoUp);
    refresh(cx);
    assert_eq!(shown_page(cx), None);
    assert_eq!(folder(cx), Some(PathBuf::from(r"C:\")));

    // Shown in the sidebar again, it is back with all its parts; hidden there, it is off.
    change(cx, |st| st.set_hidden(SidebarSection::Home, false));
    refresh(cx);
    open_home(cx, false);
    assert_eq!(shown_page(cx), Some(t!("home.title").into_owned()));
    change(cx, |st| st.set_hidden(SidebarSection::Home, true));
    refresh(cx);
    assert_eq!(shown_page(cx), None);
}

/// Home's cards drag with the sidebar tiles' reorder (`arke_ui::reorder`): the card taken leaves
/// its cell empty, the card it passes slides over into its new cell, and let go, it glides from
/// under the pointer into its own.
#[gpui::test]
fn home_cards_reorder_like_the_tiles(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    crate::motion::force_for_test(true);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a"), dir("b")]);
    fs.insert_dir(p("a"), Vec::new());
    fs.insert_dir(p("b"), Vec::new());
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b")]));
    open_home(cx, false);
    refresh(cx);
    let a = cx.debug_bounds("home-favorite a").expect("card a");
    let b = cx.debug_bounds("home-favorite b").expect("card b");
    let card = |ws: &Entity<Workspace>, cx: &mut VisualTestContext, name: &str| {
        ws.update(cx, |ws, cx| ws.home_card_drag_for_test(&p(name), cx))
            .expect("Home is open")
    };

    cx.simulate_mouse_down(a.center(), MouseButton::Left, Modifiers::none());
    for nudge in [6., 8.] {
        cx.simulate_mouse_move(
            a.center() + point(px(nudge), px(4.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        refresh(cx);
    }
    cx.update(|_, cx| assert!(cx.has_active_drag()));
    assert!(card(&ws, cx, "a").0, "its cell is left empty");

    cx.simulate_mouse_move(b.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    let order: Vec<PathBuf> = listed(&ws, cx).into_iter().map(|(path, _)| path).collect();
    assert_eq!(order, [p("b"), p("a")]);
    assert!(
        card(&ws, cx, "b").1.is_some(),
        "b slides over into the cell a left"
    );

    let at = b.center() + point(px(12.), px(6.));
    cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    let (lifted, glide) = card(&ws, cx, "a");
    assert!(!lifted, "put back once let go");
    assert!(
        glide.is_some(),
        "it glides into its cell from under the pointer"
    );
    crate::motion::force_for_test(false);
}

/// A favorite that has a custom folder icon (#274) shows it on its Home card, as its sidebar tile
/// does: the icon is asked for at the size the card draws it, not left to the plain folder glyph.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini folder icons")]
fn home_cards_show_a_favorites_custom_icon(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![Entry::new("a", EntryKind::Dir, 0, None, 0x11), dir("b")],
    );
    fs.insert_dir(p("a"), Vec::new());
    fs.insert_dir(p("b"), Vec::new());
    // As File Explorer writes it: UTF-16 with a byte order mark.
    let mut ini = vec![0xFF, 0xFE];
    ini.extend(
        "[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    fs.set_content(r"C:\w\a\desktop.ini", ini);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b")]));
    open_home(cx, true);
    refresh(cx);
    let scale = cx.update(|window, _| window.scale_factor());
    let card = crate::media::icon_source_px(f32::from(crate::home::card_icon()), scale);
    let cover = PathBuf::from(r"C:\w\a\cover.ico");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shell
        .resource_icons
        .lock()
        .iter()
        .any(|(file, _, px)| *file == cover && *px == card)
    {
        assert!(
            Instant::now() < deadline,
            "Home never asked for the icon at its card's size {card}: {:?}",
            shell.resource_icons.lock()
        );
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        shell
            .resource_icons
            .lock()
            .iter()
            .all(|(file, ..)| !file.starts_with(p("b"))),
        "a favorite without a custom icon asks for none"
    );
}

/// #808: with the sidebar collapsed, a favorite with a custom folder icon (#274) shows it in the
/// column of icons too, asked for at the size drawn there, as on its tile.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini folder icons")]
fn the_collapsed_sidebar_shows_a_favorites_custom_icon(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![Entry::new("a", EntryKind::Dir, 0, None, 0x11), dir("b")],
    );
    fs.insert_dir(p("a"), Vec::new());
    fs.insert_dir(p("b"), vec![file("x.txt", 1)]);
    let mut ini = vec![0xFF, 0xFE];
    ini.extend(
        "[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    fs.set_content(r"C:\w\a\desktop.ini", ini);
    let shell = Arc::new(FakeShell::default());
    // On another folder: the list showing `a` would ask for its icon at this size itself.
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w\b");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w\b"));
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.sidebar_collapsed = true;
    });
    refresh(cx);
    let scale = cx.update(|window, _| window.scale_factor());
    let rail = crate::media::icon_source_px(f32::from(crate::theme::icon()), scale);
    let cover = PathBuf::from(r"C:\w\a\cover.ico");
    let asked = |shell: &FakeShell| {
        shell
            .resource_icons
            .lock()
            .iter()
            .any(|(file, _, px)| *file == cover && *px == rail)
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !asked(&shell) {
        assert!(
            Instant::now() < deadline,
            "the column never asked for the icon at its size {rail}: {:?}",
            shell.resource_icons.lock()
        );
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Ejecting a USB drive from its card on Home: when the drive is in use the notice says so on
/// Home itself, which covers the folder's list where notices otherwise show. It offers Retry, by
/// Arke again, and "Eject with Windows", by the shell's own eject, which asks Windows whether to
/// force it: Arke never does.
#[gpui::test]
fn a_failed_eject_from_home_is_said_on_home(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a")]);
    fs.insert_dir(r"E:\", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "USB Drive (E:)".into(),
        path: PathBuf::from(r"E:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: Some((1, 2)),
        },
    });
    shell.ejectable.lock().push(PathBuf::from(r"E:\"));
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\w")(v) && v.places.len() > 1
    });
    open_home(cx, false);
    refresh(cx);
    side_menus::right_click(cx, "home-card USB Drive (E:)");
    side_menus::pick(cx, &t!("sidebar.eject"));
    let wait_for = |cx: &mut VisualTestContext, done: &dyn Fn(&mut VisualTestContext) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(cx) {
            if Instant::now() >= deadline {
                let text = view.read_with(cx, |v, _| v.notice.text.clone());
                panic!("not as expected; the pane's notice: {text:?}");
            }
            refresh(cx);
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait_for(cx, &|cx| cx.debug_bounds("toast-notice-action-1").is_some());
    let labels = view.read_with(cx, |v, _| {
        v.notice
            .actions
            .iter()
            .map(|a| a.label.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        labels,
        [
            t!("toast.retry").into_owned(),
            t!("eject.with_windows").into_owned()
        ]
    );
    let press = |cx: &mut VisualTestContext, selector: &'static str| {
        let at = cx.debug_bounds(selector).expect("drawn").center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
    };
    press(cx, "toast-notice-action-0");
    wait_for(cx, &|_| shell.ejects.lock().len() == 2);
    wait_for(cx, &|cx| cx.debug_bounds("toast-notice-action-1").is_some());
    press(cx, "toast-notice-action-1");
    wait_for(cx, &|_| !shell.windows_ejects.lock().is_empty());
    assert_eq!(*shell.windows_ejects.lock(), [PathBuf::from(r"E:\")]);
    assert_eq!(shell.ejects.lock().len(), 2, "Arke didn't try again itself");
}

/// Where the shell has no eject of its own to hand a drive in use over to (Linux: udisks only
/// says it is busy), the notice offers Retry alone, never "Eject with Windows".
#[gpui::test]
fn a_drive_in_use_offers_only_retry_without_a_system_eject(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a")]);
    fs.insert_dir(r"E:\", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell
        .no_windows_eject
        .store(true, std::sync::atomic::Ordering::Relaxed);
    shell.extra_places.lock().push(Place {
        label: "USB Drive (E:)".into(),
        path: PathBuf::from(r"E:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: Some((1, 2)),
        },
    });
    shell.ejectable.lock().push(PathBuf::from(r"E:\"));
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\w")(v) && v.places.len() > 1
    });
    open_home(cx, false);
    refresh(cx);
    side_menus::right_click(cx, "home-card USB Drive (E:)");
    side_menus::pick(cx, &t!("sidebar.eject"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while cx.debug_bounds("toast-notice-action-0").is_none() {
        assert!(Instant::now() < deadline, "the notice offers Retry");
        refresh(cx);
        std::thread::sleep(Duration::from_millis(20));
    }
    let labels = view.read_with(cx, |v, _| {
        v.notice
            .actions
            .iter()
            .map(|a| a.label.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(labels, [t!("toast.retry").into_owned()]);
}
