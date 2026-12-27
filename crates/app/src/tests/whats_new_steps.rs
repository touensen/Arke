// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the highlights shown in steps in What's new's tab
//! (`workspace/highlights_page.rs`): when they open, the ways through and out of them, and the
//! row of pictures on the list that leads back to them.

use super::whats_new::{change, click, picture, restart_as};
use super::*;
use crate::build_info::Channel;

/// 0.5.0 has two highlights in steps, 0.5.1 none.
const STEPS: &str = "# Changelog

## 0.5.1 (2026-12-24)

### Fixes

- A fix

## 0.5.0 (2026-12-20)

### Highlights

- **Tags**: Files can have tags <!-- media: tags --> <!-- step: Drag one | Onto a file. --> <!-- step: Find it | With the search. -->
- **Your own menu**: Add commands <!-- media: own-menu --> <!-- step: Add | A program. --> <!-- step: Order | By dragging. --> <!-- step: Use | From the menu. -->

### Features

- Files can have tags
- Add commands
- Another feature
";

const PICTURES: [&str; 5] = ["tags-1", "tags-2", "own-menu-1", "own-menu-2", "own-menu-3"];

/// The highlights in their tab, as after an update.
pub(super) fn open_steps(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    crate::whats_new::set_changelog_for_test(Some(STEPS));
    for name in PICTURES {
        crate::whats_new::set_media_for_test(name, picture(), picture());
    }
    change(cx, |s| s.whats_new_seen = Some("0.4.0".into()));
    restart_as(ws, cx, "0.5.0", Some(Channel::Stable), false);
}

/// A workspace on `C:\o`, last run as 0.4.0, with [`STEPS`] and the pictures named.
fn before_update<'a>(
    cx: &'a mut TestAppContext,
    pictures: &[&str],
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    crate::whats_new::set_changelog_for_test(Some(STEPS));
    for name in pictures {
        crate::whats_new::set_media_for_test(name, picture(), picture());
    }
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\other", vec![]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(720.)));
    change(cx, |s| s.whats_new_seen = Some("0.4.0".into()));
    (ws, cx)
}

/// The highlight and the step chosen, as a screen reader is told; `None` while they aren't shown.
fn shown(cx: &mut VisualTestContext) -> Option<(usize, usize)> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let page = screen
        .with_role("Group")
        .find(|n| n.made_as("highlights-page"))?;
    let steps = page
        .descendants()
        .into_iter()
        .find(|n| n.made_as("highlights-steps"))
        .expect("its steps");
    let highlight = ["Tags", "Your own menu"].map(|name| steps.label() == name);
    Some((
        highlight.iter().position(|on| *on).expect("one of the two"),
        steps
            .children()
            .iter()
            .position(|step| step.selected() == Some(true))
            .expect("one of its steps is chosen"),
    ))
}

/// The step the keyboard is on, as a screen reader hears it.
fn focused(cx: &mut VisualTestContext) -> String {
    screen::connect(cx);
    screen::Screen::read(cx)
        .focused()
        .map_or_default(|n| n.label().to_owned())
}

/// An update to a version with highlights in steps opens them in a tab, once, with the keyboard on
/// the first step; the arrows go through all of them, and Escape closes the tab and gives the
/// keyboard back to the list.
#[gpui::test]
fn an_update_opens_the_steps_in_a_tab(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    assert_eq!(shown(cx), Some((0, 0)));
    assert!(cx.debug_bounds("updated-notice").is_none());
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    assert_eq!(tab_names(cx).len(), 2, "the folder's tab stays");
    assert_eq!(settings(cx).whats_new_seen.as_deref(), Some("0.5.0"));

    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let title = t!("whats_new.in_version", version = "0.5").into_owned();
    let page = screen
        .with_role("Group")
        .find(|n| n.label() == title)
        .expect("named by the version");
    let steps: Vec<_> = page
        .descendants()
        .into_iter()
        .filter(|n| n.role() == "Tab")
        .map(|n| (n.label().to_owned(), n.description().to_owned()))
        .collect();
    assert_eq!(
        steps[..2],
        [
            ("Drag one".to_owned(), "Onto a file.".to_owned()),
            ("Find it".to_owned(), "With the search.".to_owned())
        ]
    );
    assert_eq!(steps.len(), 4, "and the two highlights by name: {steps:?}");
    assert_eq!(focused(cx), "Drag one");

    // On through the steps into the next highlight, no further than its last, and back.
    for (key, at) in [
        ("down", (0, 1)),
        ("right", (1, 0)),
        ("down", (1, 1)),
        ("down", (1, 2)),
        ("down", (1, 2)),
        ("up", (1, 1)),
        ("left", (1, 0)),
        ("up", (0, 1)),
    ] {
        cx.simulate_keystrokes(key);
        assert_eq!(shown(cx), Some(at), "{key}");
    }
    assert_eq!(focused(cx), "Find it");

    cx.simulate_keystrokes("escape");
    assert_eq!(shown(cx), None);
    assert_eq!(
        tab_names(cx).len(),
        1,
        "the folder is back, and no tab more"
    );
    let view = ws.read_with(cx, |ws, _| ws.active_view().clone());
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |e, _| selected_name(e)).is_some(),
        "the list has the keyboard"
    );

    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    assert_eq!(shown(cx), None, "once per version");
}

/// The mouse: a step, a highlight's name, Next to the last one, where it says Get started.
#[gpui::test]
fn the_buttons_lead_through_and_out(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.1", Some(Channel::Stable), false);
    assert_eq!(shown(cx), Some((0, 0)), "past the feature release");
    click(cx, "highlights-step-1");
    assert_eq!(shown(cx), Some((0, 1)));
    click(cx, "highlights-name-1");
    assert_eq!(shown(cx), Some((1, 0)));
    click(cx, "highlights-name-0");
    press_as(cx, "Button", &t!("whats_new.next"));
    assert_eq!(shown(cx), Some((1, 0)));
    press_as(cx, "Button", &t!("welcome.start"));
    assert_eq!(shown(cx), None);
}

/// Next from the keyboard: it is the same button when it becomes Get started, so the page stays.
#[gpui::test]
fn the_keyboard_stays_on_next(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    for _ in 0..12 {
        if focused(cx) == t!("whats_new.next") {
            break;
        }
        cx.simulate_keystrokes("tab");
        assert_eq!(shown(cx), Some((0, 0)), "Tab changes no step");
    }
    // GPUI presses a focused control on the release of Enter.
    let press = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("enter");
        dialog_keys::release(cx, "enter");
    };
    press(cx);
    assert_eq!(shown(cx), Some((1, 0)));
    assert_eq!(focused(cx), t!("welcome.start"));
    press(cx);
    assert_eq!(shown(cx), None);
}

/// Everything else is the list, in the same tab; its pictures lead back, each to its own
/// highlight, and so does "Watch again". Escape is one step back each time: to the list, then out.
#[gpui::test]
fn whats_new_leads_back_to_a_highlight(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    press_as(cx, "Button", &t!("whats_new.rest"));
    assert_eq!(shown(cx), None);
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    assert_eq!(tab_names(cx).len(), 2, "the same tab");
    assert!(cx.debug_bounds("whats-new-media-0").is_some());

    click(cx, "whats-new-highlight-1");
    assert_eq!(shown(cx), Some((1, 0)));
    assert_eq!(tab_names(cx).len(), 2);
    press_as(cx, "Button", &t!("layout.done"));
    assert_eq!(shown(cx), None);
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));

    press_as(cx, "Link", &t!("whats_new.watch_again"));
    assert_eq!(shown(cx), Some((0, 0)));
    cx.simulate_keystrokes("escape");
    assert_eq!(shown(cx), None);
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None);
    assert_eq!(tab_names(cx).len(), 1);
}

/// The pictures on the list: side by side when there is room, one under the other when there
/// isn't, none wider than the page.
#[gpui::test]
fn the_pictures_wrap_with_the_width(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    press_as(cx, "Button", &t!("whats_new.rest"));
    let tiles = |cx: &mut VisualTestContext| {
        ["whats-new-highlight-0", "whats-new-highlight-1"]
            .map(|id| cx.debug_bounds(id).expect("drawn"))
    };
    let [first, second] = tiles(cx);
    assert_eq!(first.top(), second.top(), "side by side");
    assert_eq!(first.size.width, second.size.width);
    cx.simulate_resize(gpui::size(gpui::px(360.), gpui::px(900.)));
    cx.run_until_parked();
    let [first, second] = tiles(cx);
    assert!(
        second.top() >= first.bottom(),
        "one under the other: {first:?} {second:?}"
    );
    assert!(first.right() <= gpui::px(360.), "{first:?}");
}

/// Without every picture of the steps it is the tab, with the cards' text.
#[gpui::test]
fn a_build_without_the_pictures_opens_the_tab(cx: &mut TestAppContext) {
    // A release has the pictures of its own highlights built in, and none of these names.
    let (ws, cx) = before_update(cx, &["not-built-in-tags-1"]);
    let without = STEPS.replace("media: ", "media: not-built-in-");
    crate::whats_new::set_changelog_for_test(Some(&without));
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    assert_eq!(shown(cx), None);
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    assert!(cx.debug_bounds("whats-new-highlight-1").is_some());
}

/// It is a tab like any other: Ctrl+W closes it, another one leaves it where it was, and the
/// command palette goes over it.
#[gpui::test]
fn it_makes_way(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    cx.simulate_keystrokes("down");
    assert_eq!(shown(cx), Some((0, 1)));

    let target = arke_core::takeover::Target::Folder(r"C:\other".into());
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(target, Vec::new(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown(cx), None, "the folder asked for is in front");
    assert_eq!(tab_names(cx).len(), 3);
    press_as(cx, "Tab", &t!("whats_new.title"));
    assert_eq!(shown(cx), Some((0, 1)), "where it was");

    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    assert!(ws.read_with(cx, |ws, _| ws.palette.open.is_some()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(ws.read_with(cx, |ws, _| ws.palette.open.is_none()));
    assert_eq!(shown(cx), Some((0, 1)));

    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    assert_eq!(shown(cx), None);
    assert_eq!(tab_names(cx).len(), 2);
    assert!(!tab_names(cx).contains(&t!("whats_new.title").into_owned()));
}

/// Try it shows the thing itself, and the page stays in its tab.
#[gpui::test]
fn try_it_shows_the_thing(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    press_as(cx, "Button", &t!("whats_new.try"));
    assert_eq!(shown(cx), None);
    assert!(cx.debug_bounds("tag-list").is_some(), "the tags' list");
    assert_eq!(tab_names(cx).len(), 2, "over the folder there was");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    press_as(cx, "Tab", &t!("whats_new.title"));
    click(cx, "highlights-name-1");
    press_as(cx, "Button", &t!("whats_new.try"));
    assert_eq!(shown(cx), None);
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));
    assert!(tab_names(cx).contains(&t!("whats_new.title").into_owned()));
}

/// In a narrow window the picture goes under the text, all of it in the page's width, and the
/// keyboard stays on the page.
#[gpui::test]
fn a_narrow_window_has_the_picture_under_the_text(cx: &mut TestAppContext) {
    let (ws, cx) = before_update(cx, &PICTURES);
    restart_as(&ws, cx, "0.5.0", Some(Channel::Stable), false);
    let places = |cx: &mut VisualTestContext| {
        ["highlights-step-0", "highlights-stage"].map(|id| cx.debug_bounds(id).expect("drawn"))
    };
    let [step, stage] = places(cx);
    assert!(stage.left() >= step.right(), "beside it");
    assert!(stage.right() <= gpui::px(1200.) && stage.bottom() <= gpui::px(720.));

    cx.simulate_resize(gpui::size(gpui::px(560.), gpui::px(720.)));
    assert_eq!(shown(cx), Some((0, 0)));
    let [step, stage] = places(cx);
    assert!(stage.top() >= step.bottom(), "under it");
    assert!(stage.left() >= gpui::px(0.) && stage.right() <= gpui::px(560.));
    assert_eq!(focused(cx), "Drag one");
}
