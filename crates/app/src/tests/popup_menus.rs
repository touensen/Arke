// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for menus in windows of their own (`popup.rs`): each level opens in a popup window
//! owned by the main window and placed against the monitor's work area, not the window; keys stay
//! in the main window; the menu closes on a press outside it, when the window goes to the
//! background, and when it moves.

use gpui::{AnyWindowHandle, Bounds, Modifiers, MouseButton, point, px, size};

use super::*;
use crate::popup::{Monitor, ScreenRect};

/// Moves the context menu's highlight to the row labelled `label` with ↓, as a keyboard user
/// does, in the level the keys move in. Which row is highlighted is read the way a screen reader
/// is told it: as the focused item.
pub(super) fn highlight_row(cx: &mut VisualTestContext, label: &str) {
    screen::connect(cx);
    for _ in 0..200 {
        let highlighted = screen::Screen::read(cx)
            .focused()
            .is_some_and(|n| n.role() == "MenuItem" && n.label() == label);
        if highlighted {
            return;
        }
        cx.simulate_keystrokes("down");
    }
    panic!("no menu row {label:?} can be highlighted with the arrow keys");
}

/// The popup windows open now.
fn popups(cx: &mut VisualTestContext) -> Vec<AnyWindowHandle> {
    cx.update(|_, cx| {
        crate::popup::open_popups(cx)
            .into_iter()
            .map(Into::into)
            .collect()
    })
}

/// The window of menu level `level` and where its panel was placed on the screen.
fn level_popup(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    level: usize,
) -> Option<(AnyWindowHandle, ScreenRect)> {
    let (window, placed) = view.update(cx, |v, _| {
        v.context_menu.open.as_ref()?.popup_for_test(level)
    })?;
    Some((window, placed?))
}

/// The main window's client area on the screen.
fn window_on_screen(cx: &mut VisualTestContext) -> ScreenRect {
    cx.update(|window, _| {
        crate::popup::rect_to_screen(
            window,
            Bounds::new(point(px(0.), px(0.)), window.viewport_size()),
        )
    })
}

fn open_menu_at(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    at: gpui::Point<gpui::Pixels>,
) {
    cx.update(|window, cx| view.update(cx, |v, cx| v.open_context_menu(at, window, cx)));
    cx.run_until_parked();
}

fn press(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn one_monitor(work: ScreenRect) -> Vec<Monitor> {
    vec![Monitor {
        bounds: work,
        work,
        scale: 1.,
    }]
}

/// The menu opens in a window of its own, at the pointer; keys still reach it from the main
/// window, and a press in the main window closes it and its window.
#[gpui::test]
fn the_context_menu_opens_in_a_window_of_its_own(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1), file("b.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    let main = cx.update(|window, _| window.window_handle());
    assert!(popups(cx).is_empty());

    open_menu_at(&view, cx, point(px(300.), px(200.)));
    let (popup, placed) = level_popup(&view, cx, 0).expect("the menu has a window, placed");
    assert_ne!(popup, main);
    assert_eq!(popups(cx), [popup]);
    let at = cx.update(|window, _| crate::popup::to_screen(window, point(px(300.), px(200.))));
    assert_eq!(
        (placed.left, placed.top),
        at,
        "top-left corner at the pointer"
    );
    // The panel is drawn in the popup, not in the main window.
    let panel = view.update(cx, |v, _| {
        v.context_menu.open.as_ref().unwrap().panel_for_test(0).0
    });
    let drawn = panel.expect("level drawn");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let viewport = popup_cx.update(|window, _| window.viewport_size());
    assert!(drawn.right() <= viewport.width && drawn.bottom() <= viewport.height);
    // The window is fitted to the panel (the test monitor is at 100%).
    assert_eq!(
        (placed.width(), placed.height()),
        (
            f32::from(drawn.size.width).ceil() as i32,
            f32::from(drawn.size.height).ceil() as i32
        ),
        "{placed:?} {drawn:?}"
    );

    // Keys go to the main window, which keeps the menu's focus: Esc closes it.
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert!(popups(cx).is_empty(), "its window closed with it");

    // A press anywhere in the main window closes it too.
    open_menu_at(&view, cx, point(px(300.), px(200.)));
    assert_eq!(popups(cx).len(), 1);
    press(cx, point(px(20.), px(20.)));
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert!(popups(cx).is_empty());
}

/// Clicking a row in the menu's window runs it in the main window.
#[gpui::test]
fn a_row_clicked_in_the_menu_window_runs_in_the_main_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    right_click(&view, cx, Some(0));
    let (popup, _) = level_popup(&view, cx, 0).unwrap();
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let rename = popup_cx
        .debug_bounds("menu-action-Rename")
        .expect("Rename drawn in the menu window");
    press(&mut popup_cx, rename.center());
    assert!(
        view.update(cx, |v, _| v.context_menu.open.is_none()),
        "ran and closed"
    );
    // The rename box is in the main window, and has the keyboard there.
    assert!(view.update(cx, |v, _| v.renaming.is_some()));
    cx.simulate_input("x");
    let input = view.update(cx, |v, _| v.renaming.as_ref().unwrap().input.clone());
    assert_eq!(
        input.read_with(cx, |input, _| input.text().to_owned()),
        "x.txt"
    );
}

/// The menu goes when the window stops being the active one (a click in another program, on the
/// taskbar, Alt+Tab) and when the window moves.
#[gpui::test]
fn the_menu_closes_when_the_window_goes_to_the_background_or_moves(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    open_menu_at(&view, cx, point(px(300.), px(200.)));
    assert_eq!(popups(cx).len(), 1);
    cx.deactivate_window();
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert!(popups(cx).is_empty());

    open_menu_at(&view, cx, point(px(300.), px(200.)));
    assert_eq!(popups(cx).len(), 1);
    cx.simulate_resize(size(px(900.), px(600.)));
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert!(popups(cx).is_empty());
}

/// #1707: a window that belongs to Arke's, as a context menu extension makes one, can take the
/// activation for a moment while the menu fills in. The menu stays if Arke's window is in front
/// again right after; if the other window stays, the menu goes.
#[gpui::test]
fn a_window_of_its_own_flashing_by_leaves_the_menu_open(cx: &mut TestAppContext) {
    use crate::popup::InFront;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    let opened = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        open_menu_at(&view, cx, point(px(300.), px(200.)));
        assert_eq!(popups(cx).len(), 1);
    };
    let later = |cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        view.update(cx, |v, _| v.context_menu.open.is_some())
    };

    for first in [InFront::Belongs, InFront::This] {
        opened(cx);
        crate::popup::set_test_in_front(first);
        cx.deactivate_window();
        crate::popup::set_test_in_front(InFront::This);
        assert!(later(cx), "gone, though Arke is in front ({first:?})");
        cx.simulate_keystrokes("escape");
    }

    opened(cx);
    crate::popup::set_test_in_front(InFront::Belongs);
    cx.deactivate_window();
    assert!(!later(cx), "it stayed in front: a dialog, say");

    // Nor is a menu opened meanwhile closed for what happened to the one before it.
    opened(cx);
    crate::popup::set_test_in_front(InFront::Belongs);
    cx.deactivate_window();
    cx.simulate_keystrokes("escape");
    opened(cx);
    assert!(later(cx), "the next menu was closed");
}

/// Near the bottom right corner of a small window the menu isn't squeezed into it: it opens at the
/// pointer and reaches past the window, kept inside the monitor's work area.
#[gpui::test]
fn a_menu_near_the_window_corner_reaches_past_it(cx: &mut TestAppContext) {
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 4000, 3000)));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_resize(size(px(500.), px(400.)));
    cx.run_until_parked();
    let window = window_on_screen(cx);

    open_menu_at(&view, cx, point(px(480.), px(380.)));
    let (_, placed) = level_popup(&view, cx, 0).unwrap();
    let at = cx.update(|window, _| crate::popup::to_screen(window, point(px(480.), px(380.))));
    assert_eq!(
        (placed.left, placed.top),
        at,
        "opens at the pointer: {placed:?}"
    );
    assert!(
        placed.right > window.right && placed.bottom > window.bottom,
        "{placed:?} {window:?}"
    );

    // At the monitor's corner it flips up and left instead, staying on the screen.
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, at.0 + 10, at.1 + 10)));
    cx.simulate_keystrokes("escape");
    open_menu_at(&view, cx, point(px(480.), px(380.)));
    let (_, placed) = level_popup(&view, cx, 0).unwrap();
    assert_eq!((placed.right, placed.bottom), at, "flipped: {placed:?}");
}

/// The levels "Show more options" and "Send to", as placed after opening them from the empty
/// space menu at `at`.
fn open_send_to(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    at: gpui::Point<gpui::Pixels>,
) -> Vec<ScreenRect> {
    open_menu_at(view, cx, at);
    wait_until(cx, view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
    highlight_row(cx, &t!("menu.more_options"));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    // "Open", then "Compress with 7-Zip", then "Send to".
    cx.simulate_keystrokes("down down right");
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.context_menu.open.as_ref().unwrap().depth()),
        2
    );
    (0..3)
        .map(|level| level_popup(view, cx, level).expect("level placed").1)
        .collect()
}

/// A submenu that doesn't fit on the right opens left of its own level, covering the level
/// before it like Windows, instead of skipping past every open level; the next one keeps going
/// left. Its row's chevron then points left.
#[gpui::test]
fn a_deep_submenu_near_the_screen_edge_opens_left_of_its_own_level(cx: &mut TestAppContext) {
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 6000, 3000)));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    let at = point(px(100.), px(100.));
    // With room everywhere, each level opens right of the one before.
    let wide = open_send_to(&view, cx, at);
    assert!(
        wide[1].left > wide[0].left && wide[2].left > wide[1].left,
        "{wide:?}"
    );
    cx.simulate_keystrokes("escape escape escape");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));

    // The screen ends just past "Show more options": "Send to" has no room on the right.
    let edge = wide[1].right + 20;
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, edge, 3000)));
    let tight = open_send_to(&view, cx, at);
    assert_eq!(&tight[..2], &wide[..2], "the outer levels stay");
    let overlap = 2;
    assert_eq!(
        tight[2].right,
        tight[1].left + overlap,
        "left of its own level: {tight:?}"
    );
    assert!(tight[2].left < tight[0].right, "covers the level before it");
    assert!(view.update(cx, |v, _| {
        v.context_menu.open.as_ref().unwrap().opens_left_for_test(2)
    }));
}

/// The tab, sidebar and history menus open in a window of their own too.
#[gpui::test]
fn the_tab_menu_opens_in_a_window_of_its_own(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    cx.run_until_parked();
    side_menus::open_tab_menu(cx, 0);
    let popup = ws
        .update(cx, |ws, _| ws.menu_window())
        .expect("the menu has a window");
    assert_eq!(popups(cx), [popup]);
    press(cx, point(px(600.), px(400.)));
    assert!(popups(cx).is_empty(), "a press outside closes it");
}

/// A settings dropdown's list closes on a press beside it, even when nothing else made the
/// window draw after the list opened (it stayed open on screen).
#[gpui::test]
fn a_settings_dropdown_closes_on_a_press_beside_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(size(px(1400.), px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    for id in ["update", "update-channel"] {
        let at = cx.debug_bounds(id).expect(id).center();
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
    }
    assert_eq!(popups(cx).len(), 1, "the list is open in its own window");
    press(cx, point(px(40.), px(2900.)));
    assert!(
        popups(cx).is_empty(),
        "a press beside it closes the list's window"
    );
}

/// Opens Settings › Tabs and windows in a short window, scrolls it to the bottom (where "New
/// windows open to" is) and opens that dropdown. Returns the button and the list as placed, on the
/// screen.
fn open_start_dropdown_scrolled(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (ScreenRect, ScreenRect) {
    // A monitor around the window, at its scale, so the list has room under the button.
    let scale = cx.update(|window, _| window.scale_factor());
    crate::popup::set_test_monitors(vec![Monitor {
        bounds: ScreenRect::new(0, 0, 8000, 6000),
        work: ScreenRect::new(0, 0, 8000, 6000),
        scale,
    }]);
    cx.simulate_resize(size(px(1200.), px(360.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_tabs_windows"));
    cx.simulate_event(gpui::ScrollEvent {
        position: point(px(700.), px(200.)),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..gpui::ScrollEvent::default()
    });
    cx.run_until_parked();
    let scrolled = read_settings(ws, cx, |p, _| p.scroll_for_test()).unwrap().0;
    assert!(scrolled < px(-100.), "the page scrolled: {scrolled:?}");
    let button = cx
        .debug_bounds("start")
        .expect("New windows open to is drawn");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    let control = cx.update(|window, _| crate::popup::rect_to_screen(window, button));
    let placed = read_settings(ws, cx, |p, _| p.dropdown_placed_for_test())
        .flatten()
        .expect("the list is placed");
    (control, placed)
}

/// A settings dropdown on a scrolled page opens right under its button, its right edge lined up
/// with the button's, not where the button would be without the scroll.
#[gpui::test]
fn a_settings_dropdown_on_a_scrolled_page_opens_under_its_button(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let (control, placed) = open_start_dropdown_scrolled(&ws, cx);
    let gap = cx.update(|window, _| (4. * window.scale_factor()).round() as i32);
    assert_eq!(placed.top, control.bottom + gap, "{control:?} {placed:?}");
    assert_eq!(placed.right, control.right, "{control:?} {placed:?}");
    assert!(placed.width() >= control.width(), "{control:?} {placed:?}");
}

/// A dropdown list that slides in comes to rest where it was placed: its window is fitted to the
/// panel's resting place, not to the first frame of the slide (which left it a few pixels low).
#[gpui::test]
fn a_dropdown_that_slides_in_rests_where_it_was_placed(cx: &mut TestAppContext) {
    crate::motion::force_for_test(true);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let (control, placed) = open_start_dropdown_scrolled(&ws, cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    let popup = popups(cx)[0];
    // Draw the popup again at the end of its slide.
    cx.update(|_, cx| {
        let _ = popup.update(cx, |_, window, _| window.refresh());
    });
    cx.run_until_parked();
    let drawn = read_settings(&ws, cx, |p, _| p.dropdown_drawn_for_test())
        .flatten()
        .expect("the list is drawn");
    crate::motion::force_for_test(false);
    assert_eq!(drawn, placed, "{control:?}");
}

/// Opened with the mouse, a settings dropdown lights no row but the hovered one (its own hover):
/// the keyboard cursor shows once an arrow key moves it, from the current choice.
#[gpui::test]
fn a_settings_dropdown_opened_with_the_mouse_shows_no_keyboard_cursor(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let _ = open_start_dropdown_scrolled(&ws, cx);
    let cursor = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.dropdown_cursor_for_test())
            .flatten()
            .expect("open")
    };
    // The current choice is Home, the second row (Home page is first).
    assert_eq!(cursor(cx), (1, false), "no keyboard cursor shown");
    let popup = popups(cx)[0];
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let row = popup_cx
        .debug_bounds("start-2")
        .expect("third row drawn in the list's window");
    popup_cx.simulate_mouse_move(row.center(), None, Modifiers::none());
    popup_cx.run_until_parked();
    assert_eq!(
        cursor(cx),
        (1, false),
        "hovering lights only the hovered row"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        cursor(cx),
        (2, true),
        "arrow keys start from the current choice"
    );
}

/// The font list, which is longer than the other dropdowns' lists, has the scrollbar of the other
/// long lists (#1136): 120 fonts don't fit, so it scrolls, building only the rows in view.
#[gpui::test]
fn the_font_list_has_a_scrollbar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let scale = cx.update(|window, _| window.scale_factor());
    crate::popup::set_test_monitors(vec![Monitor {
        bounds: ScreenRect::new(0, 0, 8000, 6000),
        work: ScreenRect::new(0, 0, 8000, 6000),
        scale,
    }]);
    // Tall enough that the whole Appearance page is in view.
    cx.simulate_resize(size(px(1200.), px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.appearance"));
    let panel = ws
        .read_with(cx, |ws, _| ws.settings_panel_for_test())
        .expect("Settings is open");
    let names: Vec<String> = (0..120).map(|i| format!("Font {i:03}")).collect();
    panel.update(cx, |p, cx| {
        p.set_fonts_for_test(&names);
        cx.notify();
    });
    cx.run_until_parked();
    let button = cx.debug_bounds("font").expect("the font dropdown is drawn");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    let scrolled = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.list_scroll_for_test()).expect("Settings is open")
    };
    let (top, max) = scrolled(cx);
    assert_eq!(top, px(0.), "starts at the top");
    assert!(max > px(0.), "120 fonts don't fit: {max:?}");

    // Only the rows in view are built, in the list's own window. (A press on the track can't be
    // tried here: in tests a press makes the list's window the active one, and Settings closes
    // its dropdowns when its window stops being active; Windows doesn't activate the list.)
    let popup = popups(cx).pop().expect("the list has a window");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    popup_cx.run_until_parked();
    let drawn = (0..names.len())
        .filter(|ix| {
            let selector: &'static str = Box::leak(format!("font-{ix}").into_boxed_str());
            popup_cx.debug_bounds(selector).is_some()
        })
        .count();
    assert!(drawn > 0 && drawn < names.len(), "{drawn} rows drawn");
}

/// The › menu in the path bar opens under the bar at the › pressed, and above the bar when there
/// is no room below, not over it. Opened with the mouse, it lights no row (the current folder is
/// in bold); an arrow key lights the next one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_path_bar_folder_menu_opens_under_the_bar_or_above_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("b"), dir("c"), dir("d")]);
    fs.insert_dir(r"C:\a\b", vec![file("x.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a\b");
    wait_until(cx, &view, "load", loaded(r"C:\a\b"));
    let scale = cx.update(|window, _| window.scale_factor());
    let gap = (4. * scale).round() as i32;
    let bar = view.update(cx, |v, _| v.path_bar_bounds_for_test());
    let bar = cx.update(|window, _| crate::popup::rect_to_screen(window, bar));
    let open = |cx: &mut VisualTestContext| {
        view.update_in(cx, |v, window, cx| {
            v.show_folders(
                std::path::PathBuf::from(r"C:\a"),
                Some(std::path::PathBuf::from(r"C:\a\b")),
                px(200.),
                false,
                window,
                cx,
            );
        });
        wait_until(cx, &view, "listed", |v| {
            v.path_popup_for_test()
                .is_some_and(|(_, at, _)| at.is_some())
        });
        cx.run_until_parked();
        view.update(cx, |v, _| v.path_popup_for_test()).unwrap()
    };
    // A monitor ending at `bottom`, with plenty of room above the bar.
    let monitor = |bottom: i32| {
        vec![Monitor {
            bounds: ScreenRect::new(0, -4000, 8000, bottom + 4000),
            work: ScreenRect::new(0, -4000, 8000, bottom + 4000),
            scale,
        }]
    };

    crate::popup::set_test_monitors(monitor(6000));
    let (placed, at, lit) = open(cx);
    let placed = placed.expect("placed");
    assert_eq!(
        placed.top,
        bar.bottom + gap,
        "under the bar: {bar:?} {placed:?}"
    );
    assert_eq!(at, Some(0), "the keyboard row starts on the current folder");
    assert!(!lit, "but is not lit when opened with the mouse");
    cx.simulate_keystrokes("down");
    let (_, at, lit) = view.update(cx, |v, _| v.path_popup_for_test()).unwrap();
    assert_eq!(
        (at, lit),
        (Some(1), true),
        "an arrow key lights the next row"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(popups(cx).is_empty());

    // The screen ends just under the bar: above it instead.
    crate::popup::set_test_monitors(monitor(bar.bottom + 40));
    let (placed, ..) = open(cx);
    let placed = placed.expect("placed");
    assert_eq!(
        placed.bottom,
        bar.top - gap,
        "above the bar: {bar:?} {placed:?}"
    );
}

/// A filter's menu opened with the mouse lights no row until an arrow key is used; opened with
/// the keys, its keyboard row shows at once.
#[gpui::test]
fn a_filter_menu_opened_with_the_mouse_lights_no_row(cx: &mut TestAppContext) {
    use arke_core::index_query::Facet;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\k", vec![file("a.jpg", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    cx.dispatch_action(crate::explorer::FocusFilter);
    cx.run_until_parked();
    let (_, button) = view.update(cx, |v, _| v.panel_geometry_for_test(Facet::Size));
    cx.simulate_click(button.expect("drawn").center(), Modifiers::none());
    cx.run_until_parked();
    let state = |cx: &mut VisualTestContext| {
        let (_, at) = super::search::panel_read(cx).2.expect("menu open");
        (at, view.update(cx, |v, _| v.filter_menu_keys_for_test()))
    };
    assert_eq!(
        state(cx),
        (Some(0), false),
        "on the current choice, not lit"
    );
    cx.simulate_keystrokes("down");
    assert_eq!(
        state(cx),
        (Some(1), true),
        "an arrow key lights the next row"
    );
    // Right opens the next filter's menu from the keys: lit at once.
    cx.simulate_keystrokes("right");
    assert!(state(cx).1);
}

/// A dropdown under a control across two monitors goes on the monitor of the edge it lines up
/// with (a settings list's right edge), not the one its left edge is on.
#[gpui::test]
fn a_dropdown_across_two_monitors_takes_the_monitor_of_its_aligned_edge(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let (control, _) = open_start_dropdown_scrolled(&ws, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(popups(cx).is_empty());
    let scale = cx.update(|window, _| window.scale_factor());
    // The seam runs through the button, near its left edge.
    let seam = control.left + 10;
    crate::popup::set_test_monitors(vec![
        Monitor {
            bounds: ScreenRect::new(0, 0, seam, 6000),
            work: ScreenRect::new(0, 0, seam, 6000),
            scale,
        },
        Monitor {
            bounds: ScreenRect::new(seam, 0, 8000, 6000),
            work: ScreenRect::new(seam, 0, 8000, 6000),
            scale,
        },
    ]);
    let button = cx
        .debug_bounds("start")
        .expect("New windows open to is drawn");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    let placed = read_settings(&ws, cx, |p, _| p.dropdown_placed_for_test())
        .flatten()
        .expect("the list is placed");
    assert!(
        placed.left >= seam,
        "on the right-hand monitor: {control:?} {placed:?}"
    );
}

/// Pressing the › that opened the path bar's folder menu again closes it, as a menu's button does,
/// rather than closing it on the press and opening it again on the release.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_path_bar_folder_menu_closes_when_its_chevron_is_pressed_again(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("b"), dir("c")]);
    fs.insert_dir(r"C:\a\b", vec![file("x.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a\b");
    wait_until(cx, &view, "load", loaded(r"C:\a\b"));
    // "C:", "a", "b": the › before "b" starts its crumb.
    let crumb = cx.debug_bounds("crumb-2").expect("crumb drawn");
    let chevron = gpui::point(crumb.left() + px(10.), crumb.center().y);
    let open =
        |cx: &mut VisualTestContext| view.update(cx, |v, _| v.path_popup_for_test().is_some());
    cx.simulate_click(chevron, Modifiers::none());
    cx.run_until_parked();
    assert!(open(cx), "opens");
    cx.simulate_click(chevron, Modifiers::none());
    cx.run_until_parked();
    assert!(!open(cx), "the same › closes it");
    cx.simulate_click(chevron, Modifiers::none());
    cx.run_until_parked();
    assert!(open(cx), "and opens it again after that");
}

/// The › before the drive (#354) lists Home, Documents, every drive with its free space (as the
/// sidebar has it, nothing is read) and the network shares opened before. The drive the path is
/// on is in bold and the keys start there; Enter opens the row, Home opens the Home page.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_path_bar_lists_the_drives_before_the_first_segment(cx: &mut TestAppContext) {
    use arke_core::format::format_size;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("x.txt", 1)]);
    fs.insert_dir(r"D:\e", vec![file("y.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().extend([
        Place {
            label: "Documents".into(),
            path: std::path::PathBuf::from(r"C:\home\Documents"),
            kind: PlaceKind::Folder(KnownFolder::Documents),
        },
        Place {
            label: "Local Disk (C:)".into(),
            path: std::path::PathBuf::from(r"C:\"),
            kind: PlaceKind::Drive {
                remote: false,
                space: Some((10 << 30, 100 << 30)),
            },
        },
        Place {
            label: "Data (D:)".into(),
            path: std::path::PathBuf::from(r"D:\"),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        },
    ]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\a");
    cx.simulate_resize(size(px(1200.), px(800.)));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\a")(v) && v.places.len() > 3
    });
    let open = |cx: &mut VisualTestContext| {
        let lead = cx
            .debug_bounds("crumb-roots")
            .expect("the › before the drive is drawn");
        cx.simulate_click(lead.center(), Modifiers::none());
        cx.run_until_parked();
    };

    open(cx);
    let space = t!(
        "home.space",
        free = format_size(10 << 30),
        total = format_size(100 << 30)
    )
    .into_owned();
    assert_eq!(
        view.update(cx, |v, _| v.path_popup_rows_for_test()),
        Some(vec![
            (t!("home.title").into_owned(), None, false),
            ("Documents".to_owned(), None, false),
            ("Local Disk (C:)".to_owned(), Some(space), true),
            ("Data (D:)".to_owned(), None, false),
        ])
    );
    let (_, at, lit) = view.update(cx, |v, _| v.path_popup_for_test()).unwrap();
    assert_eq!((at, lit), (Some(2), false), "on the drive, not lit");

    cx.simulate_keystrokes("down enter");
    wait_until(cx, &view, "the other drive", loaded(r"D:\"));
    assert!(view.update(cx, |v, _| v.path_popup_for_test().is_none()));

    // From D:, three rows up is Home.
    open(cx);
    cx.simulate_keystrokes("up up up enter");
    cx.run_until_parked();
    assert!(
        shown_page(cx) == Some(t!("home.title").into_owned()),
        "Home opens"
    );
}

/// Whether the menu's access keys are underlined, and how many submenus are open.
fn cues_and_depth(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<(bool, usize)> {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map(|m| (m.cues_shown_for_test(), m.depth()))
    })
}

/// A menu opened with the mouse has no underlines until a key is pressed in it. A letter nothing
/// has does nothing else; the letter of a submenu opens it (#422).
#[gpui::test]
fn a_menu_opened_with_the_mouse_shows_its_access_keys_once_a_key_is_pressed(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    open_menu_at(&view, cx, point(px(300.), px(200.)));
    assert_eq!(cues_and_depth(&view, cx), Some((false, 0)));
    cx.simulate_keystrokes("z");
    assert_eq!(cues_and_depth(&view, cx), Some((true, 0)));
    // "New" is the one with W.
    cx.simulate_keystrokes("w");
    assert_eq!(cues_and_depth(&view, cx), Some((true, 1)));
}

/// A menu opened from the keyboard (Shift+F10) has them from the start.
#[gpui::test]
fn a_menu_opened_from_the_keyboard_shows_its_access_keys(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert_eq!(cues_and_depth(&view, cx), Some((true, 0)));
}

/// Open in Terminal is picked with T, as in File Explorer (#422): the menu runs it and closes.
#[gpui::test]
fn open_in_terminal_is_picked_with_t(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    open_menu_at(&view, cx, point(px(300.), px(200.)));
    assert!(cues_and_depth(&view, cx).is_some());
    cx.simulate_keystrokes("t");
    assert_eq!(cues_and_depth(&view, cx), None);
}

/// Shift with Delete's key in a file's menu is Shift+Delete: it asks before deleting for good and
/// leaves the Recycle Bin alone. A fake shell stands in for it, so nothing real is touched.
#[gpui::test]
fn shift_with_deletes_key_asks_to_delete_permanently(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(cues_and_depth(&view, cx).is_some());
    cx.simulate_keystrokes("shift-d");
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("recycle.confirm_purge_title"))
        );
    });
    assert!(shell.ops().is_empty(), "nothing is deleted before the yes");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(shell.ops().is_empty());
}

/// Clicks the menu's Delete button, with `modifiers` held, in a menu opened on `a.txt`.
fn click_menu_delete(view: &Entity<Explorer>, cx: &mut VisualTestContext, modifiers: Modifiers) {
    right_click(view, cx, Some(0));
    let (popup, _) = level_popup(view, cx, 0).unwrap();
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let at = popup_cx
        .debug_bounds("menu-action-Delete")
        .expect("Delete drawn in the menu window")
        .center();
    popup_cx.simulate_mouse_down(at, MouseButton::Left, modifiers);
    popup_cx.simulate_mouse_up(at, MouseButton::Left, modifiers);
    popup_cx.run_until_parked();
    cx.run_until_parked();
}

/// Shift+click on the menu's Delete button deletes permanently after asking, as in File Explorer:
/// nothing is recycled. Space then confirms and the file is purged.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_click_on_the_menus_delete_button_asks_to_delete_permanently(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    click_menu_delete(&view, cx, Modifiers::shift());
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("recycle.confirm_purge_title"))
        );
    });
    assert!(shell.ops().is_empty(), "nothing is deleted before the yes");

    // Escape still cancels.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.update(cx, |v, _| assert!(v.confirm_title().is_none()));
    assert!(shell.ops().is_empty());

    // Space confirms, on its release.
    click_menu_delete(&view, cx, Modifiers::shift());
    cx.simulate_keystrokes("space");
    super::dialog_keys::release(cx, "space");
    wait_until(cx, &view, "purged", |v| {
        v.running.count() == 0 && names(v).is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\m\a.txt")],
            recycle: false,
        }]
    );
}

/// The path bar's folder menu, when it lists more folders than fit, has the sidebar's scrollbar
/// (#558): a press on its track below the thumb pages down.
#[gpui::test]
fn a_long_path_bar_folder_menu_has_a_scrollbar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", (0..80).map(|i| dir(&format!("f{i:02}"))).collect());
    fs.insert_dir(r"C:\a\f00", vec![file("x.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a\f00");
    wait_until(cx, &view, "load", loaded(r"C:\a\f00"));
    let scale = cx.update(|window, _| window.scale_factor());
    crate::popup::set_test_monitors(vec![Monitor {
        bounds: ScreenRect::new(0, -4000, 8000, 10_000),
        work: ScreenRect::new(0, -4000, 8000, 10_000),
        scale,
    }]);
    view.update_in(cx, |v, window, cx| {
        v.show_folders(
            std::path::PathBuf::from(r"C:\a"),
            Some(std::path::PathBuf::from(r"C:\a\f00")),
            px(200.),
            false,
            window,
            cx,
        );
    });
    // The folders are listed on a thread of their own: the menu is placed at once, showing
    // "Loading", and only draws its list once they arrive. Wait for the list itself, drawn and
    // measured by the menu's window, not just for the window.
    wait_until(cx, &view, "listed", |v| {
        v.path_popup_for_test()
            .is_some_and(|(placed, ..)| placed.is_some())
            && v.path_popup_rows_for_test().is_some()
            && v.path_popup_scroll_for_test()
                .is_some_and(|(_, max)| max > px(0.))
    });
    cx.run_until_parked();

    let popup = popups(cx).pop().expect("the menu has a window");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    popup_cx.run_until_parked();
    let list = popup_cx
        .debug_bounds("path-popup-list")
        .expect("the list is drawn in the menu window");
    let scrolled =
        |cx: &mut VisualTestContext| view.update(cx, |v, _| v.path_popup_scroll_for_test());
    let (top, max) = scrolled(cx).expect("the menu is open");
    assert_eq!(top, px(0.), "starts at the top");
    assert!(max > px(0.), "80 folders don't fit: {max:?}");

    // A press on the track, below the thumb, pages down.
    let at = point(list.right() - px(3.), list.bottom() - px(8.));
    popup_cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    popup_cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    popup_cx.run_until_parked();
    cx.run_until_parked();
    let (top, _) = scrolled(cx).expect("the press on the track doesn't close the menu");
    assert!(top > px(0.), "paged down, to {top:?}");
}

/// A plain click on the menu's Delete button still recycles, without asking.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_plain_click_on_the_menus_delete_button_recycles(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    click_menu_delete(&view, cx, Modifiers::none());
    wait_until(cx, &view, "recycled", |v| {
        v.running.count() == 0 && names(v).is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\m\a.txt")],
            recycle: true,
        }]
    );
}

/// Shift+click on the selection bar's Delete button asks to delete permanently too.
#[gpui::test]
fn shift_click_on_the_selection_bars_delete_button_asks_to_delete_permanently(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let at = cx
        .debug_bounds("sel-delete")
        .expect("Delete drawn in the selection bar")
        .center();
    cx.simulate_click(at, Modifiers::shift());
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert_eq!(
            v.confirm_title().as_deref(),
            Some(&*t!("recycle.confirm_purge_title"))
        );
    });
    assert!(shell.ops().is_empty());
}

/// In a folder's menu, Cut's button takes no letter, so T is Open in Terminal's alone: it runs
/// at once, and nothing is cut (#422).
#[gpui::test]
fn in_a_folders_menu_t_opens_the_terminal(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("sub")]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(cues_and_depth(&view, cx).is_some());
    cx.simulate_keystrokes("t");
    cx.run_until_parked();
    assert_eq!(cues_and_depth(&view, cx), None);
    assert!(shell.clipboard().is_none(), "T did not cut");
}

/// The icon buttons of the menu, each with the text it draws and the key beside its icon.
fn icon_row(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<(String, Option<char>)> {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .expect("the menu is open")
            .icon_row_for_test()
    })
}

/// Whether the open menu draws its icon row at the top (#671).
fn icon_row_on_top(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .expect("the menu is open")
            .icon_row_on_top(0)
    })
}

/// Where the menu's window last drew `selector`, drawn afresh.
fn drawn_in(
    popup_cx: &mut VisualTestContext,
    selector: &'static str,
) -> Option<Bounds<gpui::Pixels>> {
    popup_cx.update(|window, _| window.refresh());
    popup_cx.run_until_parked();
    popup_cx.debug_bounds(selector)
}

/// The four icon buttons of a folder have room for their labels in every language: at the menu's
/// edges as much as the other rows have, and some between them. The menu is as wide as that takes,
/// within its widest; a file's share it evenly.
#[gpui::test]
fn icon_buttons_have_room_for_their_labels(cx: &mut TestAppContext) {
    use crate::theme;
    const BUTTONS: [(&str, &str); 4] = [
        ("menu-action-Cut", "menu.cut"),
        ("menu-action-Copy", "menu.copy"),
        ("menu-action-Rename", "menu.rename"),
        ("menu-action-Delete", "menu.delete"),
    ];
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("docs"), file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    for locale in arke_lang::codes() {
        rust_i18n::set_locale(locale);
        right_click(&view, cx, Some(0));
        let (popup, _) = level_popup(&view, cx, 0).expect("the menu has a window");
        let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
        let panel = drawn_in(&mut popup_cx, "context-menu-0").expect("the menu drawn");
        assert!(
            panel.size.width <= theme::scaled_px(420.) + px(0.5),
            "{locale}: {panel:?}"
        );
        for (ix, (selector, key)) in BUTTONS.into_iter().enumerate() {
            let button = drawn_in(&mut popup_cx, selector).expect("the button drawn");
            let label = t!(key).into_owned();
            let run = gpui::TextRun {
                len: label.len(),
                font: theme::ui_font_at(gpui::FontWeight::NORMAL),
                color: gpui::Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text = popup_cx.update(|window, _| {
                let text_system = window.text_system();
                let line = text_system.shape_line(label.into(), theme::fs_12(), &[run], None);
                line.width
            });
            // The label is centered: half of what it leaves is at each side.
            let room = (button.size.width - text) / 2.;
            let edge = match ix {
                0 => Some(button.left() - panel.left() + room),
                3 => Some(panel.right() - button.right() + room),
                _ => None,
            };
            let least = if edge.is_some() { 12. } else { 4. };
            assert!(
                edge.unwrap_or(room) >= theme::scaled_px(least) - px(1.),
                "{locale}: {key} has {room:?} beside it, {edge:?} to the edge"
            );
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }

    rust_i18n::set_locale("zh-TW");
    right_click(&view, cx, Some(1));
    let (popup, _) = level_popup(&view, cx, 0).expect("the menu has a window");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let widths: Vec<gpui::Pixels> = BUTTONS
        .iter()
        .map(|(selector, _)| drawn_in(&mut popup_cx, selector).expect("drawn").size.width)
        .collect();
    assert!(
        widths.iter().all(|w| (*w - widths[0]).abs() < px(0.5)),
        "{widths:?}"
    );
}

/// In Chinese the icon buttons' text is the label alone, never "剪下(T)", which crowds them. The
/// key shows beside the top of the icon once the underlines do, with a gap, without moving the
/// button, and works whether it is shown or not (#422).
#[gpui::test]
fn icon_buttons_show_their_key_beside_the_icon_only_with_the_underlines(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    rust_i18n::set_locale("zh-TW");
    let labels: Vec<String> = ["menu.cut", "menu.copy", "menu.rename", "menu.delete"]
        .iter()
        .map(|key| t!(*key).to_string())
        .collect();
    let with = |keys: [Option<char>; 4]| -> Vec<(String, Option<char>)> {
        labels.iter().cloned().zip(keys).collect()
    };

    // Opened with the mouse: the labels alone, and no key drawn.
    right_click(&view, cx, Some(0));
    assert_eq!(icon_row(&view, cx), with([None; 4]));
    assert!(
        icon_row(&view, cx)
            .iter()
            .all(|(text, _)| !text.contains('('))
    );
    let (popup, _) = level_popup(&view, cx, 0).expect("the menu has a window");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let cut = drawn_in(&mut popup_cx, "menu-action-Cut").expect("Cut drawn");
    assert!(drawn_in(&mut popup_cx, "menu-action-key-Cut").is_none());

    // A key pressed shows the underlines: the keys come beside the icons, the text stays the label
    // and the button doesn't move or change size.
    cx.simulate_keystrokes("z");
    assert_eq!(
        icon_row(&view, cx),
        with([Some('T'), Some('C'), Some('M'), Some('D')])
    );
    let key = drawn_in(&mut popup_cx, "menu-action-key-Cut").expect("Cut's key drawn");
    assert_eq!(drawn_in(&mut popup_cx, "menu-action-Cut"), Some(cut));
    assert!(
        key.is_contained_within(&cut),
        "the key is in the button: {key:?} {cut:?}"
    );
    // The icon is centered at the button's top: the key starts past its right edge, with a gap,
    // and sits by its upper half.
    let icon = crate::theme::icon();
    let icon_top = cut.top() + crate::theme::s_6();
    assert!(
        key.left() >= cut.center().x + icon / 2. + crate::theme::s_2(),
        "the key is right of the icon: {key:?} {cut:?}"
    );
    assert!(
        key.top() < icon_top + icon / 2.,
        "the key is by the icon's top: {key:?} {cut:?}"
    );
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));

    // The key works while it isn't shown: C copies at once.
    right_click(&view, cx, Some(0));
    assert_eq!(icon_row(&view, cx), with([None; 4]));
    cx.simulate_keystrokes("c");
    wait_shell_in(cx, "copied", || shell.clipboard().is_some_and(|c| !c.cut));
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));

    // And while it is: opened from the keyboard, T cuts.
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert_eq!(
        icon_row(&view, cx),
        with([Some('T'), Some('C'), Some('M'), Some('D')])
    );
    cx.simulate_keystrokes("t");
    wait_shell_in(cx, "cut", || shell.clipboard().is_some_and(|c| c.cut));
    rust_i18n::set_locale("en");
}

/// With another command among them the icon buttons have no names under them (#2350): the one the
/// keyboard is on shows its name over the row beside, a screen reader reads each, and their letters
/// work as before.
#[gpui::test]
fn icon_buttons_without_names_tell_them_and_keep_their_letters(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    super::menu_customize::change(cx, |st| {
        st.menu_layout = super::menu_customize::layout_with_buttons(&["copy_path"]);
    });
    let copy_path = t!("menu.copy_path").into_owned();

    right_click(&view, cx, Some(0));
    let (popup, _) = level_popup(&view, cx, 0).expect("the menu has a window");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    assert!(
        drawn_in(&mut popup_cx, "menu-action-name").is_none(),
        "opened with the mouse: no name until the pointer rests on one"
    );
    let button = drawn_in(&mut popup_cx, "menu-action-CopyPath").expect("the button drawn");
    // From the row beside the icon row into it.
    let on_top = icon_row_on_top(&view, cx);
    cx.simulate_keystrokes(if on_top { "down up" } else { "up down" });
    assert_eq!(highlighted(cx).as_ref(), Some(&copy_path));
    let name = drawn_in(&mut popup_cx, "menu-action-name").expect("its name drawn");
    assert!(!name.intersects(&button), "beside the icons: {name:?}");
    assert_eq!(
        drawn_in(&mut popup_cx, "menu-action-CopyPath"),
        Some(button),
        "nothing moves for it"
    );
    cx.simulate_keystrokes("right");
    assert_eq!(highlighted(cx).as_deref(), Some(&*t!("menu.cut")));
    cx.simulate_keystrokes("escape");

    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    let buttons = icon_row(&view, cx);
    assert_eq!(buttons.len(), 5, "{buttons:?}");
    let (popup, _) = level_popup(&view, cx, 0).expect("the menu has a window");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    assert!(
        drawn_in(&mut popup_cx, "menu-action-key-Copy").is_some(),
        "its letter beside the icon, as there is no name to underline it in"
    );
    cx.simulate_keystrokes("c");
    wait_shell_in(cx, "copied", || shell.clipboard().is_some_and(|c| !c.cut));
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
}

/// How far the rows of menu level `level` are scrolled, how far they can be, and the box they
/// scroll in (in that level's window).
fn rows_scroll(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    level: usize,
) -> (gpui::Pixels, gpui::Pixels, Bounds<gpui::Pixels>) {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .unwrap()
            .rows_scroll_for_test(level)
    })
}

/// Where row `ix` of level `level` is drawn now, as scrolled.
fn row_drawn(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    level: usize,
    ix: usize,
) -> Bounds<gpui::Pixels> {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .unwrap()
            .row_drawn_for_test(level, ix)
    })
    .expect("row drawn")
}

/// The highlighted row of the innermost menu level, as a screen reader is told it: the name of
/// the item reported as focused.
fn highlighted(cx: &mut VisualTestContext) -> Option<String> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .focused()
        .filter(|n| n.role() == "MenuItem")
        .map(|n| n.label().to_owned())
}

/// The name of row `ix` of menu level `level` (a submenu's without its arrow).
fn row_name(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    level: usize,
    ix: usize,
) -> Option<String> {
    view.update(cx, |v, _| {
        let labels = v.context_menu.open.as_ref()?.labels_at(level);
        let label = labels.get(ix)?;
        Some(label.trim_end_matches(" ›").to_owned())
    })
}

fn assert_row_in_view(rows: Bounds<gpui::Pixels>, row: Bounds<gpui::Pixels>, what: &str) {
    assert!(
        row.top() >= rows.top() - px(0.5) && row.bottom() <= rows.bottom() + px(0.5),
        "{what}: {row:?} in {rows:?}"
    );
}

/// One notch of the mouse wheel down (Windows scrolls three lines a notch) over `at`.
fn wheel_down(popup_cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    popup_cx.simulate_event(gpui::ScrollEvent {
        position: at,
        delta: gpui::ScrollDelta::Lines(point(0., -3.)),
        ..gpui::ScrollEvent::default()
    });
    popup_cx.run_until_parked();
}

/// A menu taller than the screen (here a short one, under a short window) is capped to it and
/// kept on it; its rows scroll by the wheel a notch at a time and by the keys, every row can be
/// reached, and the buttons at its bottom stay in view below them.
#[gpui::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: the wheel, then the keys, over the same menu"
)]
fn a_menu_taller_than_the_screen_fits_on_it_and_every_row_can_be_reached(cx: &mut TestAppContext) {
    let work = ScreenRect::new(0, 0, 1600, 300);
    crate::popup::set_test_monitors(one_monitor(work));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_resize(size(px(700.), px(280.)));
    cx.run_until_parked();
    right_click(&view, cx, Some(0));
    let (popup, placed) = level_popup(&view, cx, 0).expect("placed");
    assert!(
        placed.top >= work.top && placed.bottom <= work.bottom,
        "on the screen: {placed:?}"
    );
    let (offset, max, rows) = rows_scroll(&view, cx, 0);
    assert_eq!(offset, px(0.));
    assert!(max > px(0.), "taller than the screen: its rows scroll");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let viewport = popup_cx.update(|window, _| window.viewport_size());
    let panel = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().panel_for_test(0).0
        })
        .expect("drawn");
    assert!(panel.bottom() <= viewport.height, "{panel:?} {viewport:?}");
    let buttons = |popup_cx: &mut VisualTestContext| {
        popup_cx.debug_bounds("menu-action-Cut").expect("Cut drawn")
    };
    // Placed over the pointer with more of it above (the pointer is 200 px down a 300 px
    // screen): it counts as opened up, so its buttons are at the bottom (#671), and Up from the
    // first row comes round to the last row below.
    assert!(
        !icon_row_on_top(&view, cx),
        "opened up over the pointer: {placed:?}"
    );
    let cut = buttons(&mut popup_cx);
    assert!(
        cut.top() >= rows.bottom() && cut.bottom() <= panel.bottom(),
        "the buttons are below the rows, in the panel: {cut:?} {rows:?} {panel:?}"
    );

    // The wheel: a notch moves by more than a few pixels, and notches reach the end.
    wheel_down(&mut popup_cx, rows.center());
    let (one, max, _) = rows_scroll(&view, cx, 0);
    assert!(
        one <= px(-20.) || one == -max,
        "a notch scrolls a normal amount: {one:?}"
    );
    for _ in 0..40 {
        wheel_down(&mut popup_cx, rows.center());
    }
    let (end, max, rows) = rows_scroll(&view, cx, 0);
    assert_eq!(end, -max, "scrolled to the end");
    let (selectable, footer) = view.update(cx, |v, _| {
        v.context_menu.open.as_ref().unwrap().rows_for_test(0)
    });
    assert_row_in_view(rows, row_drawn(&view, cx, 0, footer - 1), "the last row");
    assert_eq!(buttons(&mut popup_cx), cut, "the buttons didn't move");

    // Home goes back to the first row, at the top.
    let first = *selectable.first().unwrap();
    let last = *selectable.last().unwrap();
    let (first_name, last_name) = (row_name(&view, cx, 0, first), row_name(&view, cx, 0, last));
    assert!(first_name.is_some() && first_name != last_name);
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(highlighted(cx), first_name);
    let (_, _, rows) = rows_scroll(&view, cx, 0);
    assert_row_in_view(
        rows,
        row_drawn(&view, cx, 0, first),
        "the first row, by Home",
    );
    // Down, row by row, reaches the last one, which is in view when highlighted.
    for _ in 1..selectable.len() {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
    }
    assert_eq!(highlighted(cx), last_name);
    let (offset, _, rows) = rows_scroll(&view, cx, 0);
    assert!(offset < px(0.), "scrolled along: {offset:?}");
    assert_row_in_view(rows, row_drawn(&view, cx, 0, last), "the last row, by Down");
    // Back with Home, then End: the last row again.
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert_eq!(highlighted(cx), last_name);
    let (_, _, rows) = rows_scroll(&view, cx, 0);
    assert_row_in_view(rows, row_drawn(&view, cx, 0, last), "the last row, by End");
    // Home, then Up wraps around to it.
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(highlighted(cx), last_name);
    let (_, _, rows) = rows_scroll(&view, cx, 0);
    assert_row_in_view(rows, row_drawn(&view, cx, 0, last), "the last row, by Up");

    // Opened from the keyboard (Shift+F10) too: on the screen, the buttons whole in the panel.
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    let (popup, placed) = level_popup(&view, cx, 0).expect("placed");
    assert!(
        placed.top >= work.top && placed.bottom <= work.bottom,
        "on the screen: {placed:?}"
    );
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let panel = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().panel_for_test(0).0
        })
        .expect("drawn");
    let cut = buttons(&mut popup_cx);
    assert!(cut.bottom() <= panel.bottom(), "{cut:?} {panel:?}");
}

/// Right-clicks the first file and opens "Show more options", once it has loaded: level 1.
fn open_more_options(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    right_click(view, cx, Some(0));
    wait_until(cx, view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
    highlight_row(cx, &t!("menu.more_options"));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.context_menu.open.as_ref().unwrap().depth()),
        1
    );
}

/// A shell whose "Show more options" has `extra` commands of its own after the usual ones.
fn shell_with_extra_commands(extra: u32) -> Arc<FakeShell> {
    let shell = Arc::new(FakeShell::default());
    *shell.extra_menu.lock() = (0..extra)
        .map(|n| crate::shell::ShellMenuEntry::Item {
            id: 100 + n,
            verb: None,
            label: format!("Command {n}"),
            access: None,
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        })
        .collect();
    shell
}

/// "Show more options" with more commands than the screen has room for: kept on the screen,
/// capped to it, and End reaches its last command, in view.
#[gpui::test]
fn a_submenu_taller_than_the_screen_is_capped_and_scrolls(cx: &mut TestAppContext) {
    let work = ScreenRect::new(0, 0, 1600, 500);
    crate::popup::set_test_monitors(one_monitor(work));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, shell_with_extra_commands(40), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_resize(size(px(800.), px(450.)));
    cx.run_until_parked();
    open_more_options(&view, cx);
    let (popup, placed) = level_popup(&view, cx, 1).expect("level 1 placed");
    assert!(
        placed.top >= work.top && placed.bottom <= work.bottom,
        "on the screen: {placed:?}"
    );
    let (offset, max, _) = rows_scroll(&view, cx, 1);
    assert_eq!(offset, px(0.));
    assert!(max > px(0.), "capped: its rows scroll");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let viewport = popup_cx.update(|window, _| window.viewport_size());
    let panel = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().panel_for_test(1).0
        })
        .expect("drawn");
    assert!(panel.bottom() <= viewport.height, "{panel:?} {viewport:?}");

    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    let (selectable, _) = view.update(cx, |v, _| {
        v.context_menu.open.as_ref().unwrap().rows_for_test(1)
    });
    let last = *selectable.last().unwrap();
    assert_eq!(highlighted(cx), row_name(&view, cx, 1, last));
    let (offset, _, rows) = rows_scroll(&view, cx, 1);
    assert!(offset < px(0.), "scrolled: {offset:?}");
    assert_row_in_view(rows, row_drawn(&view, cx, 1, last), "the last command");
}

/// "Show more options" that fits the screen but would run past its bottom where its row is: it
/// moves up whole, as a Windows submenu does, not squeezed and not scrolling.
#[gpui::test]
fn a_submenu_that_would_run_past_the_bottom_moves_up(cx: &mut TestAppContext) {
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 1600, 3000)));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, shell_with_extra_commands(4), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    open_more_options(&view, cx);
    let (_, roomy) = level_popup(&view, cx, 1).expect("level 1 placed");
    let (_, roomy_parent) = level_popup(&view, cx, 0).expect("level 0 placed");
    cx.simulate_keystrokes("escape escape");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));

    // The screen ends halfway down the submenu, still below the top level.
    let bottom = (roomy.top + roomy.height() / 2).max(roomy_parent.bottom + 1);
    assert!(bottom < roomy.bottom, "the submenu runs past it");
    let work = ScreenRect::new(0, 0, 1600, bottom);
    crate::popup::set_test_monitors(one_monitor(work));
    open_more_options(&view, cx);
    let (_, placed) = level_popup(&view, cx, 1).expect("level 1 placed");
    assert!(
        placed.top >= work.top && placed.bottom <= work.bottom,
        "on the screen: {placed:?}"
    );
    assert!(placed.top < roomy.top, "moved up: {placed:?} {roomy:?}");
    assert_eq!(placed.height(), roomy.height(), "whole, not squeezed");
    assert_eq!(rows_scroll(&view, cx, 1).1, px(0.), "nothing to scroll");
}

/// A menu that fits is laid out as before: the same size on a screen just big enough for it as on
/// a large one, at the pointer, and nothing to scroll (not even by its padding).
#[gpui::test]
fn a_menu_that_fits_is_not_capped_and_does_not_scroll(cx: &mut TestAppContext) {
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 1600, 3000)));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    right_click(&view, cx, Some(0));
    let (_, roomy) = level_popup(&view, cx, 0).expect("placed");
    let at = cx.update(|window, _| crate::popup::to_screen(window, point(px(300.), px(200.))));
    assert_eq!((roomy.left, roomy.top), at, "at the pointer");
    assert_eq!(rows_scroll(&view, cx, 0).1, px(0.), "nothing to scroll");
    cx.simulate_keystrokes("escape");

    // A screen with just room for it below the pointer, and its shadow.
    let work = ScreenRect::new(0, 0, 1600, roomy.bottom + 60);
    crate::popup::set_test_monitors(one_monitor(work));
    right_click(&view, cx, Some(0));
    let (_, placed) = level_popup(&view, cx, 0).expect("placed");
    assert_eq!(placed, roomy, "same place and size");
    let (offset, max, rows) = rows_scroll(&view, cx, 0);
    assert_eq!((offset, max), (px(0.), px(0.)), "nothing to scroll");
    let (_, footer) = view.update(cx, |v, _| {
        v.context_menu.open.as_ref().unwrap().rows_for_test(0)
    });
    assert_row_in_view(rows, row_drawn(&view, cx, 0, footer - 1), "the last row");
}

/// A submenu opened by resting on its row closes when the pointer rests on the icon buttons
/// below the rows, as it does on any other row without a submenu (#549).
#[gpui::test]
fn a_submenu_closes_when_the_pointer_rests_on_the_icon_row(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    right_click(&view, cx, Some(0));
    wait_until(cx, &view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
    let more = format!("{} ›", t!("menu.more_options"));
    let ix = menu_labels(&view, cx)
        .unwrap()
        .iter()
        .position(|l| *l == more)
        .expect("the menu has a 'more options' submenu row");
    let (popup, _) = level_popup(&view, cx, 0).expect("placed");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let row = view
        .update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .and_then(|m| m.submenu_row_for_test(0, ix))
        })
        .expect("the row is drawn")
        .center();
    popup_cx.simulate_mouse_move(row, None, Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(cues_and_depth(&view, cx).map(|c| c.1), Some(1), "opens");

    let button = popup_cx
        .debug_bounds("menu-action-Cut")
        .expect("Cut drawn")
        .center();
    popup_cx.simulate_mouse_move(button, None, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cues_and_depth(&view, cx).map(|c| c.1),
        Some(1),
        "not before the delay"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(cues_and_depth(&view, cx).map(|c| c.1), Some(0), "closes");
}

/// A menu that opens with a submenu row under the pointer (one too tall to flip, which is placed
/// over the pointer) doesn't open that submenu by itself; it does once the pointer moves (#601).
#[gpui::test]
fn a_submenu_row_under_the_opening_pointer_waits_for_the_pointer_to_move(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    right_click(&view, cx, Some(0));
    wait_until(cx, &view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
    let more = format!("{} ›", t!("menu.more_options"));
    let ix = menu_labels(&view, cx)
        .unwrap()
        .iter()
        .position(|l| *l == more)
        .expect("the menu has a 'more options' submenu row");
    let (popup, _) = level_popup(&view, cx, 0).expect("placed");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let row = view
        .update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .and_then(|m| m.submenu_row_for_test(0, ix))
        })
        .expect("the row is drawn")
        .center();
    // The menu opened with the pointer on that row.
    let at = popup_cx.update(|window, _| crate::popup::to_screen(window, row));
    view.update(cx, |v, _| {
        if let Some(menu) = v.context_menu.open.as_mut() {
            menu.opened_at_for_test(at);
        }
    });
    popup_cx.simulate_mouse_move(row, None, Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(
        cues_and_depth(&view, cx).map(|c| c.1),
        Some(0),
        "a pointer that hasn't moved opens nothing"
    );

    popup_cx.simulate_mouse_move(row + point(px(12.), px(0.)), None, Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(
        cues_and_depth(&view, cx).map(|c| c.1),
        Some(1),
        "opens once it moves"
    );
}

/// Where the rows of a list of six files are: the list's top, a row's height, where the rows
/// start and end across.
struct Rows {
    top: gpui::Pixels,
    row: gpui::Pixels,
    left: gpui::Pixels,
    end: gpui::Pixels,
}

impl Rows {
    /// The point at `x`, `rows` row heights below the top of the list (`0.5`: the first row's
    /// middle).
    fn at(&self, x: gpui::Pixels, rows: f32) -> gpui::Point<gpui::Pixels> {
        point(x, self.top + self.row * rows)
    }
}

/// A folder of six files in Details, with room for three more rows below them and to the left and
/// right of a menu.
fn six_rows(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext, Rows) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\m", 6);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_resize(size(px(1200.), px(800.)));
    cx.run_until_parked();
    let (bounds, row, width) = view.update(cx, |v, _| {
        (
            v.list_bounds_for_test(),
            v.row_height(),
            v.row_width_for_test().expect("Details rows have a width"),
        )
    });
    assert!(
        bounds.size.height > row * 10.,
        "need empty space below the rows: {bounds:?}"
    );
    let left = bounds.left() + crate::theme::list_inset();
    let rows = Rows {
        top: bounds.top(),
        row,
        left,
        end: left + width,
    };
    assert!(
        rows.end - rows.left > px(300.),
        "rows too narrow: {width:?}"
    );
    (view, cx, rows)
}

/// A right press and release at `at` in the main window.
fn right_press(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

/// The names of the selected rows.
fn selected(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.update(cx, |v, _| selected_names(v))
}

/// The names of the rows, in the order they are shown.
fn shown(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.update(cx, |v, _| {
        v.view()
            .map_or_default(|view| view.iter().map(|e| e.name.to_string()).collect())
    })
}

/// A context menu is open, opened at `at` in the main window: the folder's (its first row is
/// "New") if `folder`, an item's otherwise.
fn assert_menu_at(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    at: gpui::Point<gpui::Pixels>,
    folder: bool,
    what: &str,
) {
    let labels = menu_labels(view, cx);
    let labels = labels.unwrap_or_else(|| panic!("{what}: no menu open"));
    let new = format!("{} ›", t!("menu.new"));
    assert_eq!(
        labels.first() == Some(&new),
        folder,
        "{what}: the wrong menu: {labels:?}"
    );
    let placed = level_popup(view, cx, 0).map(|(_, placed)| placed);
    let placed = placed.unwrap_or_else(|| panic!("{what}: no menu window"));
    let (x, y) = cx.update(|window, _| crate::popup::to_screen(window, at));
    // A menu that doesn't fit beside the pointer opens on its other side: a corner is at it.
    assert!(
        (placed.left == x || placed.right == x) && (placed.top == y || placed.bottom == y),
        "{what}: opens at the pointer ({x}, {y}): {placed:?}"
    );
}

/// #600: with a menu open, a right click anywhere else in the window closes it and opens the menu
/// of what is under the pointer there, as in File Explorer: the folder's on empty space, an item's
/// on an item. A left click outside only closes it.
#[gpui::test]
fn a_right_click_outside_an_open_menu_opens_the_menu_there(cx: &mut TestAppContext) {
    let (view, cx, rows) = six_rows(cx);
    let names = shown(&view, cx);
    let (left, right) = (rows.left + px(40.), rows.end - px(30.));

    right_press(cx, rows.at(right, 0.5));
    assert_menu_at(&view, cx, rows.at(right, 0.5), false, "the first row");
    assert_eq!(selected(&view, cx), [names[0].clone()]);

    // Empty space left of that menu: the folder's menu, there, with nothing selected.
    let blank = rows.at(left, 8.5);
    right_press(cx, blank);
    assert_menu_at(&view, cx, blank, true, "empty space");
    assert!(selected(&view, cx).is_empty());

    // Another row, above that menu: its menu, there.
    let fourth = rows.at(left, 3.5);
    right_press(cx, fourth);
    assert_menu_at(&view, cx, fourth, false, "the fourth row");
    assert_eq!(selected(&view, cx), [names[3].clone()]);

    // A left press outside closes it, opens nothing and selects what it is on.
    press(cx, rows.at(left, 1.5));
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert_eq!(selected(&view, cx), [names[1].clone()]);
}

/// A press of `button` on the open menu's shadow, 10 px left of its panel and `down` below the
/// panel's top, and its release. Returns the point under it in the main window.
fn press_on_shadow(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    button: MouseButton,
    down: gpui::Pixels,
) -> gpui::Point<gpui::Pixels> {
    let (popup, placed) = level_popup(view, cx, 0).expect("placed");
    let panel = view
        .update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .and_then(|m| m.panel_for_test(0).0)
        })
        .expect("the menu is drawn");
    // `down` below the menu's corner and a little left of it in the main window, then the same
    // point in the popup (the test monitor is at 100%, the test window isn't).
    let (below, (x, y)) = cx.update(|window, _| {
        let origin = window.bounds().origin;
        let scale = window.scale_factor();
        let below = point(
            px(placed.left as f32 / scale) - origin.x - px(5.),
            px(placed.top as f32 / scale) - origin.y + down,
        );
        (below, crate::popup::to_screen(window, below))
    });
    let in_popup = point(
        panel.left() + px((x - placed.left) as f32),
        panel.top() + px((y - placed.top) as f32),
    );
    assert!(
        in_popup.x > px(0.) && in_popup.y < panel.bottom(),
        "{down:?} is beside the panel: {in_popup:?}"
    );
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    popup_cx.simulate_mouse_down(in_popup, button, Modifiers::none());
    cx.run_until_parked();
    // The release goes where the press went, to the menu's window; once that is gone, to what is
    // under the pointer.
    if popups(cx).contains(&popup) {
        popup_cx.simulate_mouse_up(in_popup, button, Modifiers::none());
    } else {
        cx.simulate_mouse_up(below, button, Modifiers::none());
    }
    cx.run_until_parked();
    below
}

/// #600: the room around a menu's panel for its shadow isn't part of the menu: a right press there
/// closes it and opens the menu of what is below, at that point, and a left press closes it.
#[gpui::test]
fn a_press_on_a_menus_shadow_acts_on_what_is_below(cx: &mut TestAppContext) {
    let (view, cx, rows) = six_rows(cx);
    let names = shown(&view, cx);
    let x = rows.left + px(60.);
    right_press(cx, rows.at(x, 0.5));
    assert_menu_at(&view, cx, rows.at(x, 0.5), false, "the first row");

    // Two rows down, over the third row: its menu.
    let below = press_on_shadow(&view, cx, MouseButton::Right, rows.row * 2.);
    assert_menu_at(&view, cx, below, false, "the shadow over the third row");
    assert_eq!(selected(&view, cx), [names[2].clone()]);

    // Five rows further down, below the last row: the folder's menu.
    let below = press_on_shadow(&view, cx, MouseButton::Right, rows.row * 5.);
    assert_menu_at(&view, cx, below, true, "the shadow over empty space");
    assert!(selected(&view, cx).is_empty());

    // A left press on the shadow closes it and selects the row below, as a press outside does
    // (nothing was selected on empty space).
    press_on_shadow(&view, cx, MouseButton::Left, rows.row);
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert_eq!(selected(&view, cx).len(), 1, "the row below is selected");
}

/// #600: the tab menu and the file list's menu take each other's place on a right click, as the
/// file list's menus do.
#[gpui::test]
fn a_right_click_on_a_tab_or_the_list_replaces_the_other_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\o", 3);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    assert!(
        bounds.size.height > row * 7.,
        "need empty space below the rows: {bounds:?}"
    );
    let blank = point(
        bounds.left() + crate::theme::list_inset() + px(40.),
        bounds.top() + row * 6.5,
    );
    let new = format!("{} ›", t!("menu.new"));

    right_press(cx, blank);
    assert_eq!(
        menu_labels(&view, cx).and_then(|l| l.first().cloned()),
        Some(new.clone()),
        "the folder's menu"
    );
    super::side_menus::right_click(cx, "tab-0");
    assert!(
        view.update(cx, |v, _| v.context_menu.open.is_none()),
        "the folder's menu closed"
    );
    let labels = super::side_menus::labels(cx).expect("the tab's menu opens");
    assert!(
        labels.contains(&t!("sidebar.close_tab").into_owned()),
        "{labels:?}"
    );

    right_press(cx, blank);
    assert_eq!(
        ws.update(cx, |ws, _| ws.menu_labels()),
        None,
        "the tab's menu closed"
    );
    assert_eq!(
        menu_labels(&view, cx).and_then(|l| l.first().cloned()),
        Some(new),
        "the folder's menu opens"
    );
}

/// The labels of the icon buttons: Cut, Copy, Rename, Delete.
fn icon_labels() -> [String; 4] {
    ["menu.cut", "menu.copy", "menu.rename", "menu.delete"].map(|key| t!(key).to_string())
}

/// The highlighted row after pressing `keys`.
fn after_keys(cx: &mut VisualTestContext, keys: &str) -> String {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
    highlighted(cx).unwrap_or_default()
}

/// Opens the menu of the selected file at `at` in the window once "Show more options" has come
/// in, so the menu doesn't change size afterwards by itself.
fn open_file_menu_at(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    at: gpui::Point<gpui::Pixels>,
) {
    open_menu_at(view, cx, at);
    wait_until(cx, view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
}

/// The rows a screen reader is told the menu has, in order.
fn told_rows(cx: &mut VisualTestContext) -> Vec<String> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    screen.with_role("Menu").next().map_or_default(|menu| {
        menu.children()
            .into_iter()
            .filter(|n| n.role() == "MenuItem")
            .map(|n| n.label().to_owned())
            .collect()
    })
}

/// The icon row (#671) is on the pointer's side of the menu, as in File Explorer: at the top
/// when the menu opens down from the pointer, at the bottom when it has to open upward. The other
/// rows keep their order, and a screen reader is told the buttons where they are drawn.
#[gpui::test]
fn the_icon_row_is_at_the_top_when_the_menu_opens_down_and_at_the_bottom_when_up(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("down");
    let cut = t!("menu.cut").to_string();
    let mut orders = Vec::new();
    for (y, down) in [(50., true), (900., false)] {
        let point_in_window = point(px(300.), px(y));
        let at = cx.update(|window, _| crate::popup::to_screen(window, point_in_window));
        // Room below the pointer, or only above it.
        let bottom = if down { 4000 } else { at.1 + 10 };
        crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 4000, bottom)));
        open_file_menu_at(&view, cx, point_in_window);
        let (popup, placed) = level_popup(&view, cx, 0).expect("placed");
        if down {
            assert_eq!(placed.top, at.1, "opened down: {placed:?}");
        } else {
            assert_eq!(placed.bottom, at.1, "opened up: {placed:?}");
        }
        assert_eq!(icon_row_on_top(&view, cx), down);
        let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
        let button = drawn_in(&mut popup_cx, "menu-action-Cut").expect("Cut drawn");
        let (_, _, rows) = rows_scroll(&view, cx, 0);
        if down {
            assert!(
                button.bottom() <= rows.top(),
                "the buttons are above the rows: {button:?} {rows:?}"
            );
        } else {
            assert!(
                button.top() >= rows.bottom(),
                "the buttons are below the rows: {button:?} {rows:?}"
            );
        }
        let told = told_rows(cx);
        let ix = told.iter().position(|l| *l == cut).expect("Cut is told");
        if down {
            assert_eq!(ix, 0, "told first: {told:?}");
        } else {
            assert_eq!(ix + 4, told.len(), "told last: {told:?}");
        }
        orders.push(
            told.into_iter()
                .filter(|l| !icon_labels().contains(l))
                .collect::<Vec<_>>(),
        );
        cx.simulate_keystrokes("escape");
        assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    }
    assert_eq!(orders[0], orders[1], "the other rows keep their order");
}

/// Where the icon row goes is decided once, as the menu opens (#671): a menu that opened down
/// and then grows past the bottom of the screen is placed again, above the pointer, but keeps its
/// icon row at the top instead of moving it to the other end.
#[gpui::test]
fn the_icon_row_stays_put_when_the_menu_grows_and_is_placed_again(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("down");
    let point_in_window = point(px(300.), px(600.));
    let at = cx.update(|window, _| crate::popup::to_screen(window, point_in_window));
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 4000, 4000)));
    open_file_menu_at(&view, cx, point_in_window);
    let (_, roomy) = level_popup(&view, cx, 0).expect("placed");
    cx.simulate_keystrokes("escape");

    // A screen with just room for it below the pointer.
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(
        0,
        0,
        4000,
        at.1 + roomy.height(),
    )));
    open_file_menu_at(&view, cx, point_in_window);
    let (popup, placed) = level_popup(&view, cx, 0).expect("placed");
    assert_eq!(placed.top, at.1, "opened down: {placed:?}");
    assert!(icon_row_on_top(&view, cx));

    // Rows come in (as pinned commands and Windows' own do): it no longer fits below.
    view.update(cx, |v, cx| {
        let menu = v.context_menu.open.as_mut().expect("the menu is open");
        let (_, footer) = menu.rows_for_test(0);
        for _ in 0..4 {
            let row = menu.entries[0].clone();
            menu.entries.insert(footer, row);
        }
        cx.notify();
    });
    for _ in 0..3 {
        cx.update(|_, cx| {
            for popup in crate::popup::open_popups(cx) {
                let _ = popup.update(cx, |_, window, _| window.refresh());
            }
        });
        cx.run_until_parked();
    }
    let (_, grown) = level_popup(&view, cx, 0).expect("placed");
    assert!(grown.height() > placed.height(), "{grown:?} {placed:?}");
    assert_eq!(
        grown.bottom, at.1,
        "placed again, above the pointer: {grown:?}"
    );
    assert!(icon_row_on_top(&view, cx), "the icon row didn't move");
    let mut popup_cx = VisualTestContext::from_window(popup, &cx.cx);
    let button = drawn_in(&mut popup_cx, "menu-action-Cut").expect("Cut drawn");
    let (_, _, rows) = rows_scroll(&view, cx, 0);
    assert!(
        button.bottom() <= rows.top(),
        "still above the rows: {button:?} {rows:?}"
    );
}

/// The icon row is reached with the arrows (#795) past the end of the rows it is drawn at
/// (#671). Opened down from the pointer it is at the top: Up from the first row enters it, Left
/// and Right move along it and stop at its ends, Up from it comes round to the last row and Down
/// goes to the first, Down from the last row comes round to the first, past it, and Enter presses
/// the button a screen reader is told is focused. Down from nothing still goes to the first row.
#[gpui::test]
fn the_arrow_keys_reach_the_icon_row_above_the_first_row(cx: &mut TestAppContext) {
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 4000, 4000)));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("down shift-f10");
    cx.run_until_parked();
    assert!(
        icon_row_on_top(&view, cx),
        "opened down: the icon row on top"
    );
    let first = after_keys(cx, "down");
    let [cut, copy, rename, delete] = icon_labels();
    let icons = [&cut, &copy, &rename, &delete];
    assert!(!first.is_empty() && !icons.contains(&&first), "{first}");
    assert_eq!(after_keys(cx, "up"), cut, "Up from the first row enters it");
    assert_eq!(after_keys(cx, "left"), cut, "stops at the first button");
    assert_eq!(after_keys(cx, "right"), copy);
    assert_eq!(after_keys(cx, "right right"), delete);
    assert_eq!(after_keys(cx, "right"), delete, "stops at the last button");
    assert_eq!(after_keys(cx, "left"), rename);
    let last = after_keys(cx, "up");
    assert!(
        !icons.contains(&&last) && last != first,
        "Up from the icon row comes round to the last row: {last}"
    );
    assert_eq!(
        after_keys(cx, "down"),
        first,
        "Down from the last row comes round to the first, past the icon row"
    );
    assert_eq!(after_keys(cx, "up right"), copy);
    assert_eq!(after_keys(cx, "down"), first, "Down from the icon row");
    assert_eq!(after_keys(cx, "up right"), copy);
    assert!(shell.clipboard().is_none());
    cx.simulate_keystrokes("enter");
    // The copy goes through the shell off the UI thread: a busy machine gets there later.
    wait_shell_in(cx, "Enter pressed Copy", || shell.clipboard().is_some());
    assert!(view.read_with(cx, |v, _| v.context_menu.open.is_none()));
}

/// Opened up, near the bottom of the screen, the icon row is at the bottom and the arrows reach
/// it as before (#795): Down from the last row enters it, Up from the first row comes round to
/// the last row, Up from the icon row goes back there and Down to the first row.
#[gpui::test]
fn the_arrow_keys_reach_the_icon_row_below_the_last_row_when_the_menu_opens_up(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_keystrokes("down");
    let point_in_window = point(px(300.), px(900.));
    let at = cx.update(|window, _| crate::popup::to_screen(window, point_in_window));
    crate::popup::set_test_monitors(one_monitor(ScreenRect::new(0, 0, 4000, at.1 + 10)));
    open_file_menu_at(&view, cx, point_in_window);
    assert!(
        !icon_row_on_top(&view, cx),
        "opened up: the icon row at the bottom"
    );
    let [cut, copy, rename, delete] = icon_labels();
    let icons = [&cut, &copy, &rename, &delete];
    let first = after_keys(cx, "down");
    assert!(!first.is_empty() && !icons.contains(&&first), "{first}");
    let last = after_keys(cx, "up");
    assert!(
        !icons.contains(&&last) && last != first,
        "Up from the first row comes round to the last row: {last}"
    );
    assert_eq!(
        after_keys(cx, "down"),
        cut,
        "Down from the last row enters it"
    );
    assert_eq!(after_keys(cx, "right"), copy);
    assert_eq!(after_keys(cx, "up"), last, "Up from the icon row");
    assert_eq!(after_keys(cx, "down down"), first, "Down from the icon row");
}
