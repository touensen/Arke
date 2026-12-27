// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the keyboard on the Home page (#322): Tab brings it there with a ring on a
//! card, the arrow keys move between the cards (and on into the next section at an edge), Enter
//! opens the card and Shift+F10 opens its menu, while Tab keeps walking the window's stops.

use std::sync::Arc;

use super::*;
use crate::home::RecentFile;
use crate::settings::SettingsStore;
use crate::shell::{Place, PlaceKind};

fn drive(letter: char) -> Place {
    Place {
        label: format!("Local Disk ({letter}:)"),
        path: PathBuf::from(format!(r"{letter}:\")),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    }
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
    while !done(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn key(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    refresh(cx);
}

fn stop(_ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    super::sidebar_keys::keyboard_stop(cx)
}

/// The card or recent file a screen reader reports as focused while Home has the keyboard: its
/// name, without the details after it (a drive's space, a file's folder).
fn cursor(_ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    let screen = screen::Screen::read(cx);
    if !screen.focus_holder()?.made_as("home-scroll") {
        return None;
    }
    let label = screen.focused()?.label();
    Some(label.split(", ").next().unwrap_or(label).to_owned())
}

/// The recent files Home lists, by name.
fn recent_rows(cx: &mut VisualTestContext) -> Vec<String> {
    let screen = screen::Screen::read(cx);
    screen
        .in_order()
        .into_iter()
        .filter(|n| n.role() == "Button" && n.element().contains("\"home-recent\""))
        .map(|n| n.label().split(", ").next().unwrap_or_default().to_owned())
        .collect()
}

fn bounds(cx: &mut VisualTestContext, selector: &str) -> gpui::Bounds<gpui::Pixels> {
    let id: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// The ring is drawn around the card whose text is drawn at `selector`.
fn ring_on(cx: &mut VisualTestContext, selector: &str) -> bool {
    let card = bounds(cx, selector);
    cx.debug_bounds("home-focus-ring")
        .is_some_and(|ring| ring.contains(&card.center()))
}

/// Home over `C:\work`: favorites `C:\music`, `C:\work` and `D:\games` (one row of cards), drives
/// `C:` and `D:`, and two recent files.
fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("music"), dir("work")]);
    fs.insert_dir(r"C:\music", Vec::new());
    fs.insert_dir(r"C:\work", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"D:\", vec![dir("games")]);
    fs.insert_dir(r"D:\games", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().extend([drive('C'), drive('D')]);
    let now = SystemTime::now();
    *shell.recent.lock() = ["a.txt", "b.txt"]
        .iter()
        .map(|name| RecentFile {
            path: PathBuf::from(r"C:\work").join(name),
            used: now,
        })
        .collect();
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\work");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\work")(v) && v.places.len() > 2
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.favorites = Some(vec![
                        PathBuf::from(r"C:\music"),
                        PathBuf::from(r"C:\work"),
                        PathBuf::from(r"D:\games"),
                    ]);
                },
                cx,
            );
        });
    });
    screen::connect(cx);
    open_home(cx, false);
    settle(cx, "the recent files", |cx| recent_rows(cx).len() == 2);
    (ws, shell, cx)
}

// The cards and recent files as a screen reader names them.
const MUSIC: &str = "music";
const WORK: &str = "work";
const GAMES: &str = "games";
const DRIVE_C: &str = "Local Disk (C:)";
const DRIVE_D: &str = "Local Disk (D:)";
const RECENT_A: &str = "a.txt";
const RECENT_B: &str = "b.txt";

/// #696: a recent file's menu has "Remove from recent files": the row goes at once, its shortcut
/// is taken off the list through the shell, and the other file stays.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_recent_file_is_removed_from_the_recent_files(cx: &mut TestAppContext) {
    let (ws, shell, cx) = window(cx);
    key(cx, "end");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(RECENT_B));
    key(cx, "shift-f10");
    let labels = side_menus::labels(cx).expect("the file's menu is open");
    assert_eq!(
        labels.last().cloned(),
        Some(t!("menu.remove_recent").into_owned())
    );
    key(cx, "end");
    key(cx, "enter");
    settle(cx, "the row goes", |cx| recent_rows(cx) == [RECENT_A]);
    // The shell is told on a thread of its own, after the row went.
    settle(cx, "the shell is told", |_| {
        !shell.recent_removed.lock().is_empty() && shell.recent.lock().len() == 1
    });
    assert_eq!(
        *shell.recent_removed.lock(),
        [PathBuf::from(r"C:\work\b.txt")]
    );
    assert_eq!(
        shell.recent.lock().len(),
        1,
        "the file stays off the list when it is read again"
    );
}

/// Tab brings the keyboard to Home with a ring on the first card; the arrows walk the grid of
/// cards (Left and Right inside a section, Up and Down to the nearest card above or below, into
/// the next section at an edge) and the recent files as a column; Tab still goes to the sidebar
/// and back, to the card it was on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn arrows_move_between_the_home_cards(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = window(cx);
    assert_eq!(stop(&ws, cx), "list0", "the page has the keyboard");
    assert!(
        cx.debug_bounds("home-focus-ring").is_none(),
        "opened with the mouse: no ring yet"
    );

    // The keyboard is on the first section: Shift+Tab leaves the page.
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "sidebar");
    assert!(cx.debug_bounds("home-focus-ring").is_none());
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "list0", "back on the page");
    // Shift+Tab comes in at the last section.
    assert_eq!(cursor(&ws, cx).as_deref(), Some(RECENT_A));
    assert!(cx.debug_bounds("home-focus-ring").is_some(), "a ring");
    key(cx, "home");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(MUSIC));
    assert!(
        ring_on(cx, "home-favorite music"),
        "a ring on the first card"
    );

    let walk = [
        ("right", WORK),
        ("right", GAMES),
        // The end of the section: Right goes no further.
        ("right", GAMES),
        ("left", WORK),
        // Down: the nearest drive under it.
        ("down", DRIVE_C),
        ("right", DRIVE_D),
        ("right", DRIVE_D),
        // Up from D: the favorite above it, not the first one.
        ("up", GAMES),
        ("down", DRIVE_D),
        // On into the recent files, a column: Left and Right do nothing there.
        ("down", RECENT_A),
        ("down", RECENT_B),
        ("down", RECENT_B),
        ("right", RECENT_B),
        ("up", RECENT_A),
        ("up", DRIVE_D),
        ("home", MUSIC),
        ("end", RECENT_B),
    ];
    for (keys, to) in walk {
        key(cx, keys);
        assert_eq!(cursor(&ws, cx).as_deref(), Some(to), "{keys}");
        assert!(
            cx.debug_bounds("home-focus-ring").is_some(),
            "{keys}: the ring follows"
        );
    }

    // Tab and Shift+Tab still walk the window's stops; the page keeps its card.
    key(cx, "tab");
    assert_eq!(stop(&ws, cx), "sidebar");
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "list0");
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(RECENT_A),
        "the last section"
    );
    key(cx, "up");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(DRIVE_D));
    assert!(ring_on(cx, "home-card Local Disk (D:)"));
}

/// #1251, #2088, #1766: a part folds to its heading, which stays with how many items it has and
/// draws no cards. With the mouse a click on the heading does it; from the keyboard Left goes from
/// a card to the heading, Left folds, Right and Enter open it. The choice is kept.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_part_of_home_folds_to_its_heading(cx: &mut TestAppContext) {
    use crate::settings::HomePart;
    let (ws, _shell, cx) = window(cx);
    let folded = |cx: &mut VisualTestContext| settings(cx).home_folded;
    let click = |cx: &mut VisualTestContext, heading: &str| {
        let at = bounds(cx, heading).center();
        cx.simulate_click(at, gpui::Modifiers::none());
        refresh(cx);
    };
    let drives = t!("home.drives").into_owned();

    let open = bounds(cx, "home-section-recent").top();
    click(cx, "home-section-drives");
    assert_eq!(folded(cx), ["drives"]);
    assert!(cx.debug_bounds("home-card Local Disk (C:)").is_none());
    assert!(
        bounds(cx, "home-section-recent").top() < open,
        "what follows comes up"
    );
    // Tab stops at the heading, which says how many it stands for (the bin is in the sidebar).
    key(cx, "home");
    key(cx, "tab");
    let screen = screen::Screen::read(cx);
    let label = screen.focused().expect("the heading").label().to_owned();
    assert_eq!(label, format!("{drives}, {}", tn!("props.items", 2)));
    // Up and Down meet it on their way, too.
    key(cx, "up");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(MUSIC));
    key(cx, "down");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(drives.as_str()));
    key(cx, "down");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(RECENT_A));
    key(cx, "up");

    key(cx, "right");
    assert!(folded(cx).is_empty(), "Right opens it");
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(drives.as_str()),
        "the keyboard stays on the heading"
    );
    key(cx, "right");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(DRIVE_C), "into its cards");
    key(cx, "left");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(drives.as_str()));
    key(cx, "enter");
    assert_eq!(folded(cx), ["drives"]);
    key(cx, "enter");
    assert!(folded(cx).is_empty());
    // Its menu, from the keyboard as from a right click.
    key(cx, "shift-f10");
    let hide = t!("layout.hide_item", name = drives.as_str()).into_owned();
    assert!(side_menus::labels(cx).is_some_and(|rows| rows.contains(&hide)));
    key(cx, "escape");

    // Folded with the mouse while the keyboard is on a card in it: it goes to the heading.
    key(cx, "home right");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(WORK));
    click(cx, "home-section-favorites");
    key(cx, "right");
    assert!(folded(cx).is_empty(), "the keyboard was on its heading");

    // All of them: every heading is a stop.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    for part in [HomePart::Favorites, HomePart::Drives, HomePart::Recent] {
                        st.set_home_folded(part, true);
                    }
                },
                cx,
            );
        });
    });
    refresh(cx);
    assert!(recent_rows(cx).is_empty());
    key(cx, "home");
    let favorites = t!("sidebar.favorites").into_owned();
    assert_eq!(cursor(&ws, cx).as_deref(), Some(favorites.as_str()));
    key(cx, "end");
    let recent = t!("home.recent").into_owned();
    assert_eq!(cursor(&ws, cx).as_deref(), Some(recent.as_str()));
}

/// Enter opens the card under the ring, in double-click mode too (the click setting is about
/// the mouse): a recent file opens, a favorite opens its folder in the tab.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_opens_the_home_card(cx: &mut TestAppContext) {
    let (ws, shell, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.update(|_, cx| crate::prefs::apply(&crate::settings::Settings::default(), cx));
    key(cx, "end");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(RECENT_B));
    key(cx, "enter");
    settle(cx, "the file opens", |_| {
        shell
            .opened
            .lock()
            .contains(&PathBuf::from(r"C:\work\b.txt"))
    });
    assert!(cursor(&ws, cx).is_some(), "Home stays");

    key(cx, "home right");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(WORK));
    key(cx, "home");
    key(cx, "enter");
    wait_until(cx, &view, "the folder", loaded(r"C:\music"));
    assert!(shown_page(cx).is_none(), "Home gave way to the folder");
}

/// With nothing picked and no ring showing (Home opened with the mouse), the first key only
/// brings the ring up on the first card; Enter doesn't open a card the user couldn't see picked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_first_key_shows_the_ring(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = window(cx);
    key(cx, "enter");
    assert!(
        shown_page(cx) == Some(t!("home.title").into_owned()),
        "Home is still open"
    );
    assert_eq!(cursor(&ws, cx).as_deref(), Some(MUSIC));
    assert!(ring_on(cx, "home-favorite music"));
    key(cx, "down");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(DRIVE_C), "now it moves");
}

/// Shift+F10 (or the Menu key) opens the card's menu, the one its right click opens, and Esc
/// closes it back on the card.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_f10_opens_the_home_cards_menu(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = window(cx);
    key(cx, "home");
    key(cx, "right");
    assert_eq!(side_menus::labels(cx), None);
    key(cx, "shift-f10");
    let labels = side_menus::labels(cx).expect("the favorite's menu");
    assert!(!labels.is_empty());
    // The menu has the keys while it is open (#795); Esc gives them back to the card.
    key(cx, "escape");
    assert_eq!(side_menus::labels(cx), None);
    assert_eq!(cursor(&ws, cx).as_deref(), Some(WORK), "on the same card");
}

/// Where the keyboard is: the page with its card, or the stop.
fn at(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    match stop(ws, cx).as_str() {
        "list0" => format!("page {}", cursor(ws, cx).unwrap_or_default()),
        other => other.to_owned(),
    }
}

/// Tab from the sidebar enters the page on the first section, favorites, and walks on in the
/// order the sections are drawn: drives, recent files, then out of the page. Shift+Tab from the
/// first section goes back to the sidebar. When the mouse moved after Tab came in, so the ring
/// isn't on screen, the next Tab shows the first card instead of walking past it (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_enters_the_home_page_on_favorites(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = window(cx);
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "sidebar");

    let page = |card: &str| format!("page {card}");
    let mut went = Vec::new();
    for _ in 0..4 {
        key(cx, "tab");
        went.push(at(&ws, cx));
    }
    assert_eq!(
        went,
        [
            page(MUSIC),
            page(DRIVE_C),
            page(RECENT_A),
            "sidebar".to_owned()
        ]
    );

    // Shift+Tab from the first section leaves the page.
    key(cx, "tab");
    assert_eq!(at(&ws, cx), page(MUSIC));
    key(cx, "shift-tab");
    assert_eq!(stop(&ws, cx), "sidebar");

    // The mouse moves after Tab came in: the ring is gone, and Tab brings it back on favorites.
    key(cx, "tab");
    assert_eq!(at(&ws, cx), page(MUSIC));
    cx.simulate_mouse_move(
        gpui::point(gpui::px(900.), gpui::px(800.)),
        None,
        gpui::Modifiers::none(),
    );
    refresh(cx);
    assert!(cx.debug_bounds("home-focus-ring").is_none(), "no ring");
    key(cx, "tab");
    assert_eq!(at(&ws, cx), page(MUSIC), "the first card, not the drives");
    assert!(ring_on(cx, "home-favorite music"));
    key(cx, "tab");
    assert_eq!(at(&ws, cx), page(DRIVE_C));
}

/// Tab walks the page's sections (favorites, drives, recent files), then leaves it for the
/// sidebar, and Shift+Tab walks them back: a round visits more than two stops, and the arrow keys
/// still move inside a section (#322).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_walks_the_home_sections_then_leaves_the_page(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = window(cx);
    // The ring is up on the first card.
    key(cx, "home");
    assert_eq!(at(&ws, cx), format!("page {MUSIC}"));
    let mut forward = Vec::new();
    for _ in 0..4 {
        key(cx, "tab");
        forward.push(at(&ws, cx));
    }
    let page = |card: &str| format!("page {card}");
    assert_eq!(
        forward,
        [
            page(DRIVE_C),
            page(RECENT_A),
            "sidebar".to_owned(),
            page(MUSIC)
        ]
    );
    // The arrow keys stay inside the section.
    key(cx, "right");
    assert_eq!(at(&ws, cx), page(WORK));

    let mut back = Vec::new();
    for _ in 0..5 {
        key(cx, "shift-tab");
        back.push(at(&ws, cx));
    }
    assert_eq!(
        back,
        [
            "sidebar".to_owned(),
            page(RECENT_A),
            page(DRIVE_C),
            page(MUSIC),
            "sidebar".to_owned()
        ]
    );
    let mut distinct: Vec<&String> = forward.iter().chain(&back).collect();
    distinct.sort();
    distinct.dedup();
    assert!(distinct.len() > 2, "{distinct:?}");
}

/// #836: Shift+Alt with the arrows moves the favorite card the ring is on, as dragging it does:
/// the order is saved (the sidebar's), the ring stays on the card and a screen reader is told
/// where it went. Home and End go to the first or last place; a recent file doesn't move.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_alt_arrows_move_a_favorite_card(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = window(cx);
    let p = |s: &str| PathBuf::from(s);
    let order = |cx: &mut VisualTestContext| settings(cx).favorites.unwrap_or_default();
    let told = |cx: &mut VisualTestContext, position: &str| {
        let text = t!("a11y.position", position = position, count = "3").into_owned();
        screen::Screen::read(cx)
            .with_role("Status")
            .any(|n| n.label() == text)
    };
    key(cx, "home");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(MUSIC));

    key(cx, "alt-shift-right");
    assert_eq!(order(cx), [p(r"C:\work"), p(r"C:\music"), p(r"D:\games")]);
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(MUSIC),
        "the ring stays on it"
    );
    assert!(ring_on(cx, "home-favorite music"));
    assert!(told(cx, "2"));
    key(cx, "alt-shift-end");
    assert_eq!(order(cx), [p(r"C:\work"), p(r"D:\games"), p(r"C:\music")]);
    assert!(told(cx, "3"));
    key(cx, "alt-shift-down");
    assert_eq!(
        order(cx),
        [p(r"C:\work"), p(r"D:\games"), p(r"C:\music")],
        "already last"
    );
    key(cx, "alt-shift-home");
    assert_eq!(order(cx), [p(r"C:\music"), p(r"C:\work"), p(r"D:\games")]);
    assert_eq!(cursor(&ws, cx).as_deref(), Some(MUSIC));
    assert!(told(cx, "1"));
    key(cx, "alt-shift-up");
    assert_eq!(
        order(cx),
        [p(r"C:\music"), p(r"C:\work"), p(r"D:\games")],
        "already first"
    );

    // A recent file isn't a favorite: nothing moves.
    key(cx, "end");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(RECENT_B));
    key(cx, "alt-shift-home");
    assert_eq!(order(cx), [p(r"C:\music"), p(r"C:\work"), p(r"D:\games")]);
    assert_eq!(cursor(&ws, cx).as_deref(), Some(RECENT_B));
}

/// #836: in rows of cards, Shift+Alt+Up and Down move a favorite to where Up and Down alone take
/// the keyboard, a row up or down, not one place.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_alt_up_and_down_move_a_card_a_row(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = window(cx);
    let p = |s: &str| PathBuf::from(s);
    let order = |cx: &mut VisualTestContext| settings(cx).favorites.unwrap_or_default();
    // Narrow enough that the third card goes to a second row, under the first.
    let top = |cx: &mut VisualTestContext, card: &str| bounds(cx, card).top();
    let two_rows = (0..40).map(|n| 1100. - 20. * n as f32).any(|width| {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        refresh(cx);
        let music = top(cx, "home-favorite music");
        top(cx, "home-favorite work") == music && top(cx, "home-favorite games") > music
    });
    assert!(two_rows, "a width with two cards in the first row");
    key(cx, "home");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(MUSIC));
    key(cx, "down");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(GAMES), "Down goes a row");
    key(cx, "up");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(MUSIC));

    key(cx, "alt-shift-down");
    assert_eq!(order(cx), [p(r"C:\work"), p(r"D:\games"), p(r"C:\music")]);
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some(MUSIC),
        "the ring stays on it"
    );
    key(cx, "alt-shift-up");
    assert_eq!(order(cx), [p(r"C:\music"), p(r"C:\work"), p(r"D:\games")]);
    key(cx, "alt-shift-up");
    assert_eq!(
        order(cx),
        [p(r"C:\music"), p(r"C:\work"), p(r"D:\games")],
        "no row above"
    );
}

/// A window on `D:\`, a drive's root, with drives `C:` and `D:` on Home's list.
fn drive_root_window(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("music")]);
    fs.insert_dir(r"D:\", vec![dir("games")]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().extend([drive('C'), drive('D')]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"D:\");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"D:\")(v) && v.places.len() > 2
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
    (ws, shell, cx)
}

/// #878: Up in a drive's root has no folder to go to, so it opens Home in this tab with the
/// keyboard on the drive that was left, which a screen reader reads out. The key and the button do
/// the same.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn up_in_a_drive_root_opens_home_on_that_drive(cx: &mut TestAppContext) {
    let (ws, _shell, cx) = drive_root_window(cx);
    assert!(cx.debug_bounds("home-path-row").is_none(), "a folder shows");

    key(cx, "alt-up");
    settle(cx, "Home opens", |cx| {
        cx.debug_bounds("home-path-row").is_some()
    });
    settle(cx, "the drive is focused", |cx| {
        cursor(&ws, cx).as_deref() == Some(DRIVE_D)
    });
    assert_eq!(stop(&ws, cx), "list0", "the page has the keyboard");

    // Back is the folder, and the Up button there works too.
    key(cx, "alt-left");
    settle(cx, "the folder is back", |cx| {
        cx.debug_bounds("home-path-row").is_none()
    });
    click_drawn_with(cx, "up", gpui::Modifiers::none());
    settle(cx, "Home opens from the button", |cx| {
        cx.debug_bounds("home-path-row").is_some() && cursor(&ws, cx).as_deref() == Some(DRIVE_D)
    });
}

/// #878: nothing is above Home, so Alt+Up there leaves it as it is, rather than going back to the
/// drive it was opened from.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn up_on_home_stays_on_home(cx: &mut TestAppContext) {
    let (_ws, _shell, cx) = drive_root_window(cx);
    key(cx, "alt-up");
    settle(cx, "Home opens", |cx| {
        cx.debug_bounds("home-path-row").is_some()
    });
    key(cx, "alt-up");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("home-path-row").is_some(),
        "Home still shows"
    );
}
