// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tabs on top when there are many (#533, #541): titles stay readable, the strip scrolls with
//! buttons at its ends, and an inactive tab's hidden close button takes no room from its title
//! (`workspace/tabstrip.rs`).

use std::sync::Arc;

use gpui::{Modifiers, Pixels, Point, px, size};

use super::kit::{bounds, click_at_and_settle as press, come_to_rest, settle};
use super::*;
use crate::theme;

/// Every tab shows this folder name, the title measured in #533.
const NAME: &str = "Quarterly Reports 2026";

fn folder_named(name: &str, ix: usize) -> String {
    format!(r"C:\q{ix}\{name}")
}

fn folder(ix: usize) -> String {
    folder_named(NAME, ix)
}

/// `debug_bounds` takes static names.
fn tab_part(part: &str, ix: usize) -> &'static str {
    Box::leak(format!("{part}-{ix}").into_boxed_str())
}

/// Opens tabs on folders `from..to` after the ones already open, each waited on to list.
fn open_more(ws: &Entity<Workspace>, cx: &mut VisualTestContext, from: usize, to: usize) {
    open_more_named(ws, cx, NAME, from, to);
}

/// [`open_more`] on folders named `name`.
fn open_more_named(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    name: &str,
    from: usize,
    to: usize,
) {
    for ix in from..to {
        let path = folder_named(name, ix);
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(PathBuf::from(&path), at, true, window, cx);
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "load", loaded(&path));
    }
}

/// Tabs on top with `tabs` tabs open (of `folders` folders named [`NAME`]) in a window `width`
/// wide; the first tab is active.
fn strip_with_tabs(
    cx: &mut TestAppContext,
    folders: usize,
    tabs: usize,
    width: f32,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    strip_with_names(cx, NAME, folders, tabs, width)
}

/// [`strip_with_tabs`] on folders named `name`.
fn strip_with_names<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    folders: usize,
    tabs: usize,
    width: f32,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    for ix in 0..folders {
        fs.insert_many(folder_named(name, ix), 1);
    }
    let (ws, cx) = setup_workspace_with(
        cx,
        fs,
        Arc::new(FakeShell::default()),
        &folder_named(name, 0),
    );
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&folder_named(name, 0)));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.tab_layout = crate::settings::TabLayout::Horizontal,
                cx,
            );
        });
    });
    open_more_named(&ws, cx, name, 1, tabs);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.simulate_resize(size(px(width), px(700.)));
    settle(cx);
    (ws, cx)
}

/// How wide `text` is in the UI font at the tabs' size.
fn text_width(cx: &mut VisualTestContext, text: &str) -> Pixels {
    text_width_at(cx, text, theme::fs_14())
}

/// How wide `text` is in the UI font at `size`.
fn text_width_at(cx: &mut VisualTestContext, text: &str, size: Pixels) -> Pixels {
    cx.update(|window, _| {
        let run = gpui::TextRun {
            len: text.len(),
            font: theme::ui_font_at(gpui::FontWeight::NORMAL),
            color: gpui::Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(
                gpui::SharedString::from(text.to_owned()),
                size,
                &[run],
                None,
            )
            .width
    })
}

/// The first `chars` characters of the title and the ellipsis after them.
fn title_start(cx: &mut VisualTestContext, chars: usize) -> Pixels {
    let start: String = NAME.chars().take(chars).collect();
    text_width(cx, &format!("{start}\u{2026}"))
}

fn offset(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Pixels {
    ws.update(cx, |ws, _| ws.strip_offset_for_test())
}

/// #533: twelve tabs in a 1200 px window used to shrink to "Qu…". They now stop at the minimum
/// width and the strip scrolls, so each title keeps a dozen characters on an inactive tab and
/// most of that with the close button showing.
#[gpui::test]
fn many_tabs_keep_readable_titles(cx: &mut TestAppContext) {
    let (ws, cx) = strip_with_tabs(cx, 12, 12, 1200.);
    assert!(
        ws.update(cx, |ws, _| ws.strip_max_offset_for_test()) > px(0.),
        "twelve tabs overflow the strip"
    );
    let inactive_room = title_start(cx, 12);
    let active_room = title_start(cx, 10);
    for ix in 0..12 {
        let tab = bounds(cx, tab_part("tab", ix));
        assert!(
            tab.size.width >= theme::scaled_px(160.) - px(0.5),
            "tab {ix} stops at the minimum width: {tab:?}"
        );
        let title = bounds(cx, tab_part("tab-title", ix)).size.width;
        let room = if ix == 0 { active_room } else { inactive_room };
        assert!(
            title >= room,
            "tab {ix}'s title has {title:?}, wanted at least {room:?}"
        );
    }
}

/// An inactive tab's close button is hidden and leaves the title its room; it takes it only
/// while the pointer rests on the tab (#533).
#[gpui::test]
fn an_inactive_tab_keeps_the_close_buttons_room(cx: &mut TestAppContext) {
    let (_ws, cx) = strip_with_tabs(cx, 3, 3, 1200.);
    let active = bounds(cx, "tab-title-0").size.width;
    let inactive = bounds(cx, "tab-title-1").size.width;
    let tab_active = bounds(cx, "tab-0").size.width;
    let tab_inactive = bounds(cx, "tab-1").size.width;
    assert!(
        (tab_active - tab_inactive).abs() < px(0.5),
        "the tabs are as wide: {tab_active:?} and {tab_inactive:?}"
    );
    assert!(
        inactive >= active + theme::s_20(),
        "the inactive title ({inactive:?}) has the close button's room the active one ({active:?}) gives up"
    );

    // The pointer on the inactive tab: its close button shows and the title gives way.
    let tab = bounds(cx, "tab-1");
    let at = Point::new(tab.left() + px(20.), tab.center().y);
    cx.simulate_mouse_move(at, None, Modifiers::none());
    settle(cx);
    let hovered = bounds(cx, "tab-title-1").size.width;
    assert!(
        (hovered - active).abs() < px(0.5),
        "under the pointer the title is as wide as the active one's: {hovered:?}, {active:?}"
    );

    // And back once the pointer leaves the strip.
    cx.simulate_mouse_move(Point::new(px(600.), px(500.)), None, Modifiers::none());
    settle(cx);
    let left = bounds(cx, "tab-title-1").size.width;
    assert!(
        (left - inactive).abs() < px(0.5),
        "the room comes back: {left:?}, {inactive:?}"
    );
}

/// Whether the strip can scroll back and forward, as its buttons show it.
fn edges(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> (bool, bool) {
    ws.update(cx, |ws, _| ws.strip_edges_for_test())
}

/// #541: the scroll buttons show only while the tabs overflow, sit at both ends of the tabs, are
/// dimmed at the ends, and step the strip about a tab at a time.
#[gpui::test]
fn scroll_buttons_show_when_the_tabs_overflow(cx: &mut TestAppContext) {
    let (ws, cx) = strip_with_tabs(cx, 14, 3, 1200.);
    assert!(
        cx.debug_bounds("strip-scroll-left").is_none()
            && cx.debug_bounds("strip-scroll-right").is_none(),
        "three tabs fit: no buttons"
    );

    open_more(&ws, cx, 3, 14);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    settle(cx);
    let tabs = bounds(cx, "tab-strip-tabs");
    let left = bounds(cx, "strip-scroll-left");
    let right = bounds(cx, "strip-scroll-right");
    assert!(
        left.right() <= tabs.left() + px(0.5) && right.left() >= tabs.right() - px(0.5),
        "the buttons at both ends of the tabs: {left:?} {tabs:?} {right:?}"
    );
    assert_eq!(offset(&ws, cx), px(0.), "the first tab, active, is in view");
    assert_eq!(edges(&ws, cx), (false, true), "only forward at the start");
    // "All tabs" right after them, before "+", as in the title bar (#318).
    let all = bounds(cx, "all-tabs");
    let new_tab = bounds(cx, "strip-new-tab");
    assert!(
        all.left() >= right.right() - px(0.5) && all.right() <= new_tab.left() + px(0.5),
        "between the forward button and +: {right:?} {all:?} {new_tab:?}"
    );

    // Back at the start does nothing.
    press(cx, left.center());
    assert_eq!(offset(&ws, cx), px(0.));

    // Forward: about one tab.
    let step = bounds(cx, "tab-1").size.width + theme::s_4();
    press(cx, right.center());
    let moved = -offset(&ws, cx);
    assert!(
        moved > px(0.) && moved <= step + px(1.),
        "one press moves about a tab: {moved:?} of {step:?}"
    );
    assert_eq!(edges(&ws, cx), (true, true));

    // On to the end, where forward stops.
    let max = ws.update(cx, |ws, _| ws.strip_max_offset_for_test());
    for _ in 0..20 {
        if offset(&ws, cx) <= -max + px(0.5) {
            break;
        }
        let at = bounds(cx, "strip-scroll-right").center();
        press(cx, at);
    }
    assert!(offset(&ws, cx) <= -max + px(0.5), "the end is reached");
    assert_eq!(edges(&ws, cx), (true, false), "only back at the end");
    let end = offset(&ws, cx);
    let at = bounds(cx, "strip-scroll-right").center();
    press(cx, at);
    assert_eq!(offset(&ws, cx), end, "forward at the end does nothing");
    let last = tab_part("tab", 13);
    let last_tab = bounds(cx, last);
    assert!(
        last_tab.right() <= tabs.right() + px(1.),
        "the last tab shows: {last_tab:?} in {tabs:?}"
    );

    // Back steps toward the start again.
    let at = bounds(cx, "strip-scroll-left").center();
    press(cx, at);
    assert!(offset(&ws, cx) > end, "back moves toward the start");

    // Switching tabs still brings the active one into view.
    for ix in [5, 0] {
        ws.update_in(cx, |ws, window, cx| ws.activate(ix, window, cx));
        settle(cx);
    }
    let first = bounds(cx, "tab-0");
    assert!(
        first.left() >= tabs.left() - px(1.),
        "the active tab is scrolled into view: {first:?} in {tabs:?}"
    );

    // Fewer tabs again: the buttons go.
    for _ in 0..11 {
        ws.update_in(cx, |ws, window, cx| {
            let last = ws.tab_views().count() - 1;
            ws.close_tab(last, window, cx);
        });
    }
    settle(cx);
    assert!(
        cx.debug_bounds("strip-scroll-left").is_none()
            && cx.debug_bounds("strip-scroll-right").is_none(),
        "three tabs fit again: no buttons"
    );
    assert!(cx.debug_bounds("all-tabs").is_none(), "nor the list");
}

/// The wheel over the tabs scrolls them all the way to both ends, wherever on them the pointer
/// rests, just above and below them in their row too: nothing happened there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_wheel_scrolls_the_tabs_to_both_ends(cx: &mut TestAppContext) {
    use crate::settings::TabStripPlace;
    let (ws, cx) = strip_with_tabs(cx, 30, 30, 1200.);
    let mut stuck = Vec::new();
    for place in [TabStripPlace::OwnRow, TabStripPlace::TitleBar] {
        super::kit::change(cx, |st| st.tab_strip_place = place);
        for active in [0, 15] {
            ws.update_in(cx, |ws, window, cx| ws.activate(active, window, cx));
            settle(cx);
            let tabs = bounds(cx, "tab-strip-tabs");
            let row = bounds(cx, "tab-strip");
            for (share, y) in [
                (0.02, tabs.center().y),
                (0.55, row.top() + px(1.)),
                (0.55, row.bottom() - px(1.)),
            ] {
                let at = Point::new(tabs.left() + tabs.size.width * share, y);
                cx.simulate_mouse_move(at, None, Modifiers::none());
                settle(cx);
                for way in [-9., 9.] {
                    let max = ws.update(cx, |ws, _| ws.strip_max_offset_for_test());
                    let end = if way < 0. { -max } else { px(0.) };
                    let mut notches = 0;
                    while (offset(&ws, cx) - end).abs() > px(0.5) {
                        let before = offset(&ws, cx);
                        cx.simulate_event(gpui::ScrollEvent {
                            position: at,
                            delta: gpui::ScrollDelta::Lines(gpui::point(0., way)),
                            ..gpui::ScrollEvent::default()
                        });
                        settle(cx);
                        notches += 1;
                        let now = offset(&ws, cx);
                        if (now - before).abs() < px(0.5) || notches > 400 {
                            stuck.push(format!(
                                "{place:?} active {active} at {at:?} way {way}: at {now:?} of {end:?} after {notches}"
                            ));
                            break;
                        }
                    }
                }
            }
        }
    }
    assert!(stuck.is_empty(), "{stuck:#?}");
}

/// #2376: once enough tabs are closed, the scroll buttons and "All tabs" go by themselves, with
/// nothing else to draw the window again, and then the window comes to rest.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_buttons_go_by_themselves_once_the_tabs_fit(cx: &mut TestAppContext) {
    let (ws, cx) = strip_with_tabs(cx, 14, 14, 1100.);
    settle(cx);
    assert!(cx.debug_bounds("all-tabs").is_some(), "too many to fit");

    ws.update_in(cx, |ws, window, cx| {
        while ws.tab_views().count() > 3 {
            let last = ws.tab_views().count() - 1;
            ws.close_tab(last, window, cx);
        }
    });
    come_to_rest(cx);
    assert!(cx.debug_bounds("all-tabs").is_none(), "the list goes");
    assert!(
        cx.debug_bounds("strip-scroll-left").is_none()
            && cx.debug_bounds("strip-scroll-right").is_none(),
        "and the scroll buttons"
    );
}

/// A tab on the strip shows its folder's full path on hover, as a tab in the sidebar does; the
/// tabs keep their width and the strip its scroll buttons.
#[gpui::test]
fn a_tab_on_the_strip_shows_its_path_on_hover(cx: &mut TestAppContext) {
    let (ws, cx) = strip_with_tabs(cx, 14, 14, 1200.);
    let tab = bounds(cx, "tab-1");
    assert!(
        tab.size.width >= theme::scaled_px(160.) - px(0.5),
        "{tab:?}"
    );
    assert!(cx.debug_bounds("strip-scroll-right").is_some());
    assert_eq!(
        ws.update(cx, |ws, cx| ws.tab_tip(1, cx)),
        Some(folder(1)),
        "the full path"
    );
    // Over the title, clear of the close button at the tab's end.
    let at = Point {
        x: tab.left() + px(24.),
        y: tab.center().y,
    };
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    settle(cx);
    assert!(
        cx.debug_bounds("tooltip-card").is_some(),
        "the path, on hover"
    );
    let away = Point {
        x: px(1100.),
        y: px(650.),
    };
    cx.simulate_mouse_move(away, None, Modifiers::none());
    settle(cx);
    assert!(
        cx.debug_bounds("tooltip-card").is_none(),
        "gone with the pointer"
    );
}

/// #1513: a pinned tab on top is as wide as its title needs, up to a normal tab's width, so
/// there is room for the whole name while the strip has room, and no more. It was a fixed
/// 132 px, which cut a name of ten characters whatever the window's width.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_tab_on_top_shows_its_whole_title_while_there_is_room(cx: &mut TestAppContext) {
    const TITLE: &str = "Reports 2026";
    let (ws, cx) = strip_with_names(cx, TITLE, 2, 2, 1400.);
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    settle(cx);
    // Pinned tabs are drawn smaller than the others.
    let wanted = text_width_at(cx, TITLE, theme::fs_13());
    let title = bounds(cx, tab_part("tab-title", 0)).size.width;
    assert!(
        title >= wanted - px(0.5),
        "the pinned tab's title has {title:?}, the whole name takes {wanted:?}"
    );
    assert!(
        title <= wanted + px(4.),
        "and no more than it needs: {title:?} for {wanted:?}"
    );
}

/// Splitting and unsplitting a tab, at any window width, never moves the tabs off the top: only
/// a click on a tab layout control writes the layout (#2105).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn splitting_a_tab_never_moves_the_tabs_to_the_sidebar(cx: &mut TestAppContext) {
    let (ws, cx) = strip_with_tabs(cx, 2, 2, 1400.);
    let layout = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let s = &crate::settings::SettingsStore::global(cx).read(cx).settings;
            (s.tab_layout, s.tab_strip_place)
        })
    };
    let before = layout(cx);
    assert_eq!(before.0, crate::settings::TabLayout::Horizontal);
    for width in [1400., 700., 420.] {
        cx.simulate_resize(size(px(width), px(700.)));
        settle(cx);
        for _ in 0..3 {
            let view = ws.update(cx, |ws, _| ws.active_view().clone());
            view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
            settle(cx);
            assert_eq!(layout(cx), before, "split at {width} px wide");
            let view = ws.update(cx, |ws, _| ws.active_view().clone());
            view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
            settle(cx);
            assert_eq!(layout(cx), before, "unsplit at {width} px wide");
        }
    }
}
