// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for What's new (`workspace/whats_new_page.rs`) and the update notice: when the page
//! opens by itself, what it lists, and the notice's buttons.

use gpui::Modifiers;

use super::*;
use crate::build_info::Channel;
use crate::settings::SettingsStore;
use crate::update::{Release, Stopped, UpdateState};

pub(super) fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut crate::settings::Settings)) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

/// Starts over as a release build of `version` (what a restart after an update does), with the
/// settings the previous version left.
pub(super) fn restart_as(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    version: &str,
    channel: Option<Channel>,
    first_run: bool,
) {
    // A restart starts the window over: what had the keyboard before (the setup guide of a first
    // run) is simply gone, which a real restart never shows.
    crate::workspace::allow_focus_loss();
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, _| s.set_first_run_for_test(first_run));
        Workspace::pretend_build_for_test(version, channel, cx);
    });
    ws.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

/// The versions What's new lists, in order, and whether each is open, as a screen reader reads
/// their headers ("0.3.0 · What's new, date"); `None` while the page isn't shown.
fn page_versions(cx: &mut VisualTestContext) -> Option<Vec<(String, bool)>> {
    if shown_page(cx)? != t!("whats_new.title") {
        return None;
    }
    let screen = screen::Screen::read(cx);
    let marker = format!(" · {}", t!("whats_new.title"));
    // The window's node: the one that is no other node's child. Its descendants are in order.
    let children: Vec<_> = screen
        .nodes()
        .flat_map(|n| n.children())
        .map(|n| n.id())
        .collect();
    let root = screen.nodes().find(|n| !children.contains(&n.id()))?;
    Some(
        root.descendants()
            .into_iter()
            .filter(|n| n.role() == "Button")
            .filter_map(|n| {
                let (version, _) = n.label().split_once(marker.as_str())?;
                Some((version.to_owned(), n.expanded() == Some(true)))
            })
            .collect(),
    )
}

/// Clicks what `id` names, in the window or in a menu's own window (a dropdown's list).
pub(super) fn click(cx: &mut VisualTestContext, id: &'static str) {
    if let Some(bounds) = cx.debug_bounds(id) {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        return;
    }
    for popup in cx.update(|_, cx| crate::popup::open_popups(cx)) {
        let mut popup = VisualTestContext::from_window(popup.into(), &cx.cx);
        if let Some(bounds) = popup.debug_bounds(id) {
            popup.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            return;
        }
    }
    panic!("{id} should be drawn");
}

/// A changelog for the tests: 0.4.0 and 0.3.0 have highlights (0.4.0's first with a picture,
/// `cards`), 0.3.1 and 0.2.0 don't.
pub(super) const HIGHLIGHTS: &str = "# Changelog

## 0.4.0 (2026-12-10)

### Highlights

- **Cards**: What's new leads with cards <!-- media: cards -->
- **Top layouts**: Choose how the top of the window looks
- **Marquee**: Select in the Recycle Bin by dragging

### Features

- What's new leads with cards
- Choose how the top of the window looks
- Select in the Recycle Bin by dragging
- Another feature

### Fixes

- Fix one
- Fix two

## 0.3.1 (2026-11-20)

### Fixes

- A fix

## 0.3.0 (2026-11-13)

### Highlights

- **Reordering**: Tabs can be reordered by dragging

### Features

- Tabs can be reordered by dragging

### Fixes

- An older fix

## 0.2.0 (2026-11-01)

### Fixes

- The oldest fix
";

/// Builds in [`HIGHLIGHTS`] as the changelog of every language.
pub(super) fn use_highlights() {
    crate::whats_new::set_changelog_for_test(Some(HIGHLIGHTS));
}

/// After an update to a version with highlights the page opens once, in a tab of its own after
/// the restored ones, leading with them; the next start doesn't open it again.
#[gpui::test]
fn opens_once_after_an_update(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None, "a dev build never opens it");
    change(cx, |s| s.whats_new_seen = Some("0.2.0".into()));

    restart_as(&ws, cx, "0.3.0", Some(Channel::Stable), false);
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    assert_eq!(tab_names(cx).len(), 2, "a tab of its own");
    assert!(
        cx.debug_bounds("whats-new-highlight-0").is_some(),
        "its card"
    );
    assert!(
        cx.debug_bounds("updated-notice").is_none(),
        "no notice beside it"
    );
    assert_eq!(settings(cx).whats_new_seen.as_deref(), Some("0.3.0"));

    // Esc closes it with its tab.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(shown_page(cx), None);
    assert_eq!(tab_names(cx).len(), 1);

    restart_as(&ws, cx, "0.3.0", Some(Channel::Stable), false);
    assert_eq!(shown_page(cx), None, "once per version");
}

/// Skipped versions are all listed, newest first: the newest as cards, the ones before folded
/// until clicked, as lists without cards.
#[gpui::test]
fn lists_every_version_since_the_last_one_run(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    change(cx, |s| s.whats_new_seen = Some("0.2.0".into()));
    restart_as(&ws, cx, "0.4.0", Some(Channel::Stable), false);
    assert_eq!(
        page_versions(cx),
        Some(vec![
            ("0.3.1".to_string(), false),
            ("0.3.0".to_string(), false)
        ]),
        "0.4.0 is its cards; 0.2.0 was the last one run"
    );
    click(cx, "whats-new-section-2");
    assert_eq!(
        page_versions(cx),
        Some(vec![
            ("0.3.1".to_string(), false),
            ("0.3.0".to_string(), true)
        ])
    );
    // An older version's highlights aren't cards: its list is as it was written.
    assert!(
        cx.debug_bounds("whats-new-highlight-1").is_some(),
        "0.4.0's second card"
    );
    assert!(cx.debug_bounds("whats-new-highlight-3").is_none());
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let lines: Vec<&str> = screen.with_role("Label").map(|n| n.value()).collect();
    assert!(
        lines.contains(&"Tabs can be reordered by dragging"),
        "{lines:?}"
    );
    assert!(lines.contains(&"An older fix"), "{lines:?}");
    assert!(
        !screen
            .with_role("Heading")
            .any(|n| n.label() == "Reordering"),
        "no card for 0.3.0"
    );
}

/// Four highlights: the first large, the other three in one row under it on a wide page; on a
/// narrow one the row wraps rather than squeezing them below a readable width.
#[gpui::test]
fn four_cards_fit_and_wrap_when_narrow(cx: &mut TestAppContext) {
    crate::whats_new::set_changelog_for_test(Some(
        "# Changelog\n\n## 0.5.0 (2026-12-10)\n\n### Highlights\n\n- **One**: First\n- **Two**: Second\n- **Three**: Third\n- **Four**: Fourth\n\n### Features\n\n- First\n- Second\n- Third\n- Fourth\n",
    ));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    cx.run_until_parked();
    let cards = |cx: &mut VisualTestContext| {
        [
            "whats-new-highlight-0",
            "whats-new-highlight-1",
            "whats-new-highlight-2",
            "whats-new-highlight-3",
        ]
        .map(|card| {
            cx.debug_bounds(card)
                .unwrap_or_else(|| panic!("{card} is drawn"))
        })
    };
    let [large, second, third, fourth] = cards(cx);
    assert!(second.origin.y > large.origin.y, "under the large one");
    assert_eq!(second.origin.y, third.origin.y, "one row");
    assert_eq!(third.origin.y, fourth.origin.y, "one row");
    assert!(fourth.origin.x > third.origin.x && third.origin.x > second.origin.x);
    assert!(
        large.size.width > second.size.width * 2.5,
        "{large:?} {second:?}"
    );

    cx.simulate_resize(gpui::size(gpui::px(720.), gpui::px(3000.)));
    cx.run_until_parked();
    let [_, second, _, fourth] = cards(cx);
    assert!(
        fourth.origin.y > second.origin.y,
        "the row wraps when narrow"
    );
    assert!(second.size.width >= gpui::px(200.), "{second:?}");
    crate::whats_new::set_changelog_for_test(None);
}

/// The newest version's highlights lead as cards (the first large, the next two side by side,
/// each a group with its title as a heading); the rest of its changes are folded under them,
/// how many of each kind in the header, without what the cards already say.
#[gpui::test]
fn cards_lead_and_the_other_changes_are_folded(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    cx.run_until_parked();

    let card = |cx: &mut VisualTestContext, i: usize| {
        cx.debug_bounds(match i {
            0 => "whats-new-highlight-0",
            1 => "whats-new-highlight-1",
            _ => "whats-new-highlight-2",
        })
        .unwrap_or_else(|| panic!("card {i} is drawn"))
    };
    let (large, second, third) = (card(cx, 0), card(cx, 1), card(cx, 2));
    assert!(
        large.size.width > second.size.width * 1.8,
        "{large:?} {second:?}"
    );
    assert_eq!(second.origin.y, third.origin.y, "side by side");
    assert!(second.origin.y > large.origin.y, "under the large one");
    assert!(third.origin.x > second.origin.x);
    // A build without the pictures (this one isn't 0.4.0): no picture, no player.
    assert!(cx.debug_bounds("whats-new-media-0").is_none());

    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    for title in ["Cards", "Top layouts", "Marquee"] {
        assert!(
            screen.with_role("Heading").any(|n| n.label() == title),
            "{title} is a heading"
        );
        let group = screen
            .with_role("Group")
            .find(|n| n.label() == title)
            .unwrap_or_else(|| panic!("{title} is a group"));
        assert!(!group.description().is_empty());
    }
    let others = format!(
        "{}, {} · {}",
        t!("whats_new.others"),
        t!("whats_new.group_count", heading = "Features", count = "1"),
        t!("whats_new.group_count", heading = "Fixes", count = "2"),
    );
    let header = screen.named(&others);
    assert_eq!(header.role(), "Button");
    assert_eq!(header.expanded(), Some(false), "folded");
    assert!(cx.debug_bounds("whats-new-notes-0").is_none());

    click(cx, "whats-new-section-0");
    let screen = screen::Screen::read(cx);
    assert_eq!(screen.named(&others).expanded(), Some(true));
    let notes = screen
        .nodes()
        .find(|n| n.element() == "NamedInteger(\"whats-new-notes\", 0)")
        .expect("the other changes are shown");
    let lines: Vec<String> = notes
        .descendants()
        .into_iter()
        .filter(|n| n.role() == "Label")
        .map(|n| n.value().to_owned())
        .collect();
    assert_eq!(lines, ["Another feature", "Fix one", "Fix two"]);
}

/// A changelog as versions since 0.15 have it: 0.16.0 with highlights, its areas folded on the
/// release page, 0.15.1 without, and 0.14.0 in the older form.
const BY_AREA: &str = "# Changelog

## 0.16.0 (2027-01-10)

### Highlights

- **Tags**: Tag files <!-- media: tags -->

### What works differently now

- `Changed` Swipes select <!-- issues: 2409, 2452 -->

### Find the problem you had

Open a part below, or press Ctrl+F and search for a word.

<details><summary><b>Context menu</b> 1 fixed</summary>

- `Fixed` Keys stay in the menu <!-- issues: 2428 -->

</details>

<details><summary><b>Views, icons and appearance</b> 2 new</summary>

- `New` Tag files <!-- issues: 312 -->
- `New` Pure black <!-- issues: 2402 -->

</details>

## 0.15.1 (2026-12-30)

### Context menu

- `New` Paste shortcut
- `Fixed` No more stops <!-- issues: 2436 -->

### Search

- `Fixed` Finds everything

## 0.14.0 (2026-12-20)

### Fixes

- An old fix (#1, #2)
";

/// Every line of text on the page, as a screen reader reads it.
fn lines(cx: &mut VisualTestContext) -> Vec<String> {
    screen::Screen::read(cx)
        .with_role("Label")
        .map(|n| n.value().to_owned())
        .collect()
}

/// A feature release by area: its cards, what works differently now in view, then its areas, each
/// closed with its counts and opened on its own, what is new before what was fixed; no issue
/// numbers and no comments.
#[gpui::test]
fn a_feature_releases_areas_start_closed(cx: &mut TestAppContext) {
    crate::whats_new::set_changelog_for_test(Some(BY_AREA));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    cx.run_until_parked();
    screen::connect(cx);
    assert!(cx.debug_bounds("whats-new-highlight-0").is_some(), "cards");
    assert!(cx.debug_bounds("whats-new-behavior-0").is_some());
    let count = |heading: &str, count: &str| {
        t!("whats_new.group_count", heading = heading, count = count).into_owned()
    };
    let menu = format!("Context menu, {}", count("Fixed", "1"));
    // The tag's line is on its card already.
    let views = format!("Views, icons and appearance, {}", count("New", "1"));
    let screen = screen::Screen::read(cx);
    for area in [&menu, &views] {
        let header = screen.named(area);
        assert_eq!(header.role(), "Button");
        assert_eq!(header.expanded(), Some(false), "{area} starts closed");
    }
    let shown = lines(cx);
    assert!(shown.contains(&"Swipes select".to_owned()), "{shown:?}");
    assert!(!shown.iter().any(|l| l.contains("Pure black")), "{shown:?}");

    click(cx, "whats-new-area-0-1");
    let screen = screen::Screen::read(cx);
    assert_eq!(screen.named(&views).expanded(), Some(true));
    assert_eq!(screen.named(&menu).expanded(), Some(false), "on its own");
    let shown = lines(cx);
    assert!(shown.contains(&"Pure black".to_owned()), "{shown:?}");
    let screen = screen::Screen::read(cx);
    let heading = |text: &str| screen.with_role("Heading").any(|n| n.label() == text);
    assert!(heading("New") && !heading("Fixed"), "what it has only");
    assert!(
        !shown.iter().any(|l| l.contains('#')
            || l.contains("<!--")
            || l.contains("2402")
            || l.contains("Ctrl+F")),
        "{shown:?}"
    );
    click(cx, "whats-new-area-0-1");
    assert!(cx.debug_bounds("whats-new-area-notes-0-1").is_none());
    crate::whats_new::set_changelog_for_test(None);
}

/// A fix release by area is open, its areas too, each of which can be closed; a version in the
/// older form keeps its one list, without the issue numbers.
#[gpui::test]
fn a_fix_releases_areas_start_open(cx: &mut TestAppContext) {
    let (_, fixes) = BY_AREA.split_once("## 0.15.1").expect("0.15.1");
    crate::whats_new::set_changelog_for_test(Some(&format!("# Changelog\n\n## 0.15.1{fixes}")));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    cx.run_until_parked();
    screen::connect(cx);
    assert_eq!(
        page_versions(cx),
        Some(vec![
            ("0.15.1".to_owned(), true),
            ("0.14.0".to_owned(), false)
        ])
    );
    for notes in ["whats-new-area-notes-0-0", "whats-new-area-notes-0-1"] {
        assert!(cx.debug_bounds(notes).is_some(), "{notes} is open");
    }
    let shown = lines(cx);
    for line in ["Paste shortcut", "No more stops", "Finds everything"] {
        assert!(shown.contains(&line.to_owned()), "{line}: {shown:?}");
    }
    click(cx, "whats-new-area-0-0");
    assert!(cx.debug_bounds("whats-new-area-notes-0-0").is_none());
    assert!(cx.debug_bounds("whats-new-area-notes-0-1").is_some());

    click(cx, "whats-new-section-1");
    let shown = lines(cx);
    assert!(shown.contains(&"An old fix".to_owned()), "{shown:?}");
    crate::whats_new::set_changelog_for_test(None);
}

/// An update to a version without highlights (a fix release) opens nothing: a notice in the
/// corner says so, and its button opens the page.
#[gpui::test]
fn a_fix_release_only_shows_a_notice(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    change(cx, |s| s.whats_new_seen = Some("0.3.0".into()));
    restart_as(&ws, cx, "0.3.1", Some(Channel::Stable), false);
    assert_eq!(shown_page(cx), None, "no tab");
    assert_eq!(tab_names(cx).len(), 1);
    assert!(cx.debug_bounds("updated-notice").is_some());
    screen::connect(cx);
    screen::Screen::read(cx).named(&t!("whats_new.notice_title", version = "0.3.1"));
    assert_eq!(settings(cx).whats_new_seen.as_deref(), Some("0.3.1"));

    click(cx, "updated-notice-open");
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    assert_eq!(
        page_versions(cx),
        Some(vec![("0.3.1".to_string(), false)]),
        "what changed since 0.3.0, folded"
    );
    assert!(
        cx.debug_bounds("whats-new-highlight-0").is_none(),
        "no cards"
    );
    // How many changes it has is in its header.
    let fixes = t!("whats_new.group_count", heading = "Fixes", count = "1").into_owned();
    let header = screen::Screen::read(cx)
        .with_role("Button")
        .map(|n| n.label().to_owned())
        .find(|l| l.starts_with("0.3.1 · "))
        .expect("0.3.1's header");
    assert!(header.ends_with(&format!(", {fixes}")), "{header}");
    assert!(cx.debug_bounds("updated-notice").is_none(), "done");

    restart_as(&ws, cx, "0.3.1", Some(Channel::Stable), false);
    assert!(
        cx.debug_bounds("updated-notice").is_none(),
        "once per version"
    );
}

/// An update past a feature release to a fix release (0.2.0 to 0.3.1, past 0.3.0) still opens
/// the page, led by the feature release's cards; every version's list is there, whole.
#[gpui::test]
fn an_update_past_a_feature_release_shows_its_cards(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    change(cx, |s| s.whats_new_seen = Some("0.2.0".into()));
    restart_as(&ws, cx, "0.3.1", Some(Channel::Stable), false);
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    assert!(cx.debug_bounds("updated-notice").is_none());
    let card = cx
        .debug_bounds("whats-new-highlight-0")
        .expect("0.3.0's card");
    let first = cx
        .debug_bounds("whats-new-section-0")
        .expect("0.3.1's header");
    assert!(card.origin.y < first.origin.y, "the card leads the page");
    assert_eq!(
        page_versions(cx),
        Some(vec![
            ("0.3.1".to_string(), false),
            ("0.3.0".to_string(), false)
        ])
    );
    screen::connect(cx);
    assert!(
        screen::Screen::read(cx)
            .with_role("Heading")
            .any(|n| n.label() == "Reordering"),
        "0.3.0's card"
    );

    click(cx, "whats-new-section-1");
    let screen = screen::Screen::read(cx);
    let notes = screen
        .nodes()
        .find(|n| n.element() == "NamedInteger(\"whats-new-notes\", 1)")
        .expect("0.3.0's list");
    let lines: Vec<String> = notes
        .descendants()
        .into_iter()
        .filter(|n| n.role() == "Label")
        .map(|n| n.value().to_owned())
        .collect();
    assert_eq!(
        lines,
        ["Tabs can be reordered by dragging", "An older fix"],
        "its whole list, the carded change too"
    );
}

/// The notice's × closes it without opening anything.
#[gpui::test]
fn the_notice_can_be_closed(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    change(cx, |s| s.whats_new_seen = Some("0.3.0".into()));
    restart_as(&ws, cx, "0.3.1", Some(Channel::Stable), false);
    click(cx, "updated-notice-close");
    assert!(cx.debug_bounds("updated-notice").is_none());
    assert_eq!(shown_page(cx), None);
}

/// The page of an update read before installing it (from its notice) isn't opened again after
/// restarting into it: only the notice says it was updated.
#[gpui::test]
fn a_page_read_before_the_update_only_shows_the_notice(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    change(cx, |s| s.whats_new_seen = Some("0.3.1".into()));
    cx.update(|_, cx| Workspace::pretend_build_for_test("0.3.1", Some(Channel::Stable), cx));
    cx.run_until_parked();
    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::Available(release("0.4.0"))));
    cx.run_until_parked();
    click(cx, "update-notice-notes");
    assert_eq!(settings(cx).whats_new_previewed.as_deref(), Some("0.4.0"));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::UpToDate));

    restart_as(&ws, cx, "0.4.0", Some(Channel::Stable), false);
    assert_eq!(shown_page(cx), None, "already read");
    assert!(cx.debug_bounds("updated-notice").is_some());
}

/// "Show what's new after updating" off: neither the page nor the notice.
#[gpui::test]
fn turned_off_shows_neither_the_page_nor_the_notice(cx: &mut TestAppContext) {
    use_highlights();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    change(cx, |s| {
        s.whats_new_seen = Some("0.3.0".into());
        s.whats_new_auto = false;
    });
    restart_as(&ws, cx, "0.3.1", Some(Channel::Stable), false);
    assert!(cx.debug_bounds("updated-notice").is_none());
    restart_as(&ws, cx, "0.4.0", Some(Channel::Stable), false);
    assert_eq!(shown_page(cx), None);
    assert!(cx.debug_bounds("updated-notice").is_none());
    assert_eq!(settings(cx).whats_new_seen.as_deref(), Some("0.4.0"));
}

/// A small WebP for a card, all one color.
pub(super) fn picture() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(32, 18, image::Rgba([40, 80, 120, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::WebP).unwrap();
    out.into_inner()
}

/// Four cards with pictures on a wide page: the first across it, the second tall beside the third
/// and fourth, each picture the whole card. Narrower, the first stays so and the others are a row
/// with their text under the picture; narrow, the first's text goes under its picture too. The
/// layout editor's card opens it.
#[gpui::test]
fn cards_with_pictures_follow_the_width(cx: &mut TestAppContext) {
    crate::whats_new::set_changelog_for_test(Some(
        "# Changelog\n\n## 0.5.0 (2026-12-10)\n\n### Highlights\n\n- **One**: First (#1) <!-- media: layout-editor -->\n- **Two**: Second <!-- media: two -->\n- **Three**: Third <!-- media: three -->\n- **Four**: Fourth <!-- media: four -->\n\n### Features\n\n- First (#1)\n- Second\n- Third\n- Fourth\n",
    ));
    for name in ["layout-editor", "two", "three", "four"] {
        crate::whats_new::set_media_for_test(name, picture(), picture());
    }
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    cx.run_until_parked();
    let drawn = |cx: &mut VisualTestContext, ids: [&'static str; 4]| {
        ids.map(|id| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} is drawn"))
        })
    };
    let cards = [
        "whats-new-highlight-0",
        "whats-new-highlight-1",
        "whats-new-highlight-2",
        "whats-new-highlight-3",
    ];
    let pictures = [
        "whats-new-media-0",
        "whats-new-media-1",
        "whats-new-media-2",
        "whats-new-media-3",
    ];
    let near = |a: gpui::Pixels, b: gpui::Pixels| (a - b).abs() <= gpui::px(3.);
    let [one, two, three, four] = drawn(cx, cards);
    assert!(two.top() > one.bottom() && near(two.top(), three.top()));
    assert!(three.left() > two.right() && near(four.left(), three.left()));
    assert!(four.top() > three.bottom() && near(four.bottom(), two.bottom()));
    for (card, picture) in [one, two, three, four].into_iter().zip(drawn(cx, pictures)) {
        assert!(
            near(card.size.height, picture.size.height),
            "{card:?} {picture:?}"
        );
    }
    screen::connect(cx);
    let group = screen::Screen::read(cx)
        .with_role("Group")
        .find(|n| n.label() == "One")
        .map(|n| n.description().to_owned());
    assert_eq!(group.as_deref(), Some("First"), "no issue numbers");

    cx.simulate_resize(gpui::size(gpui::px(1080.), gpui::px(3000.)));
    cx.run_until_parked();
    let [one, two, three, four] = drawn(cx, cards);
    assert!(near(two.top(), three.top()) && near(three.top(), four.top()));
    let [first, second, ..] = drawn(cx, pictures);
    assert!(near(one.size.height, first.size.height), "{one:?}");
    assert!(two.size.height > second.size.height + gpui::px(20.));

    cx.simulate_resize(gpui::size(gpui::px(720.), gpui::px(3000.)));
    cx.run_until_parked();
    let [one, two, _, four] = drawn(cx, cards);
    let [first, ..] = drawn(cx, pictures);
    assert!(one.size.height > first.size.height + gpui::px(20.));
    assert!(
        four.top() > two.bottom() && near(four.size.width, two.size.width),
        "{four:?}"
    );

    press_as(cx, "Button", &t!("layout.edit"));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("layout-editor").is_some(),
        "the layout editor is open"
    );
    assert_eq!(shown_page(cx), None, "over the folder, with its pane bar");
    assert_eq!(tab_names(cx).len(), 2, "What's new stays open");
    crate::whats_new::set_changelog_for_test(None);
}

/// Not on a first install, not for nightly builds, and not when turned off; the version is
/// remembered all the same, so turning it back on doesn't show old news.
#[gpui::test]
fn stays_closed_for_a_new_install_nightly_or_when_off(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");

    restart_as(&ws, cx, "0.3.0", Some(Channel::Stable), true);
    assert_eq!(shown_page(cx), None, "first install");
    assert_eq!(settings(cx).whats_new_seen.as_deref(), Some("0.3.0"));

    restart_as(
        &ws,
        cx,
        "0.4.0-nightly.20261120",
        Some(Channel::Nightly),
        false,
    );
    assert_eq!(shown_page(cx), None, "nightly");

    change(cx, |s| {
        s.whats_new_seen = Some("0.2.0".into());
        s.whats_new_auto = false;
    });
    restart_as(&ws, cx, "0.3.0", Some(Channel::Stable), false);
    assert_eq!(shown_page(cx), None, "turned off");
    assert_eq!(settings(cx).whats_new_seen.as_deref(), Some("0.3.0"));
}

/// Settings › About: "Show" opens every version, folded, but for the newest: its cards are on top
/// when it has highlights, and a fix release's areas are open. The switch turns the automatic page off.
#[gpui::test]
fn settings_about_shows_it_and_turns_it_off(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();

    assert!(settings(cx).whats_new_auto, "on by default");
    click(cx, "whats-new-auto");
    assert!(!settings(cx).whats_new_auto);

    click(cx, "whats-new-show");
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    let versions = page_versions(cx).unwrap();
    let names: Vec<&str> = versions.iter().map(|(v, _)| v.as_str()).collect();
    // Every released version, newest first: what the changelog has, down to the first release
    // (not a fixed list, so a release doesn't break this test).
    let releases = crate::whats_new::releases("en");
    let on_top = usize::from(releases.first().is_some_and(crate::whats_new::highlighted));
    // A newest version by area without highlights is open: a fix release.
    let open = releases.first().is_some_and(|r| {
        !crate::whats_new::highlighted(r) && crate::whats_new::by_area(&r.blocks).is_some()
    });
    let listed: Vec<String> = releases
        .into_iter()
        .skip(on_top)
        .map(|r| r.version)
        .collect();
    assert_eq!(names, listed);
    assert_eq!(names.last(), Some(&"0.1.0"));
    assert!(names.len() >= 4, "{names:?}");
    assert!(
        versions.iter().skip(usize::from(open)).all(|(_, o)| !o),
        "all others folded: {versions:?}"
    );
}

/// Settings › About: "What's new in this version" and its switch sit right under the update card.
#[gpui::test]
fn about_has_whats_new_under_the_update_card(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();

    let update = cx.debug_bounds("update").expect("update card");
    let link = cx.debug_bounds("whats-new-show").expect("link");
    let auto = cx.debug_bounds("whats-new-auto").expect("switch");
    assert!(link.origin.y > update.origin.y, "under the update card");
    assert!(auto.origin.y > link.origin.y, "then its switch");
}

/// What `update_page::open_url` was asked to open (tests open no browser).
fn opened_urls(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| crate::workspace::update_page::opened_urls_for_test(cx))
}

/// Settings › About › "Star Arke on GitHub" only opens the repository in the browser, once:
/// nothing is written to the settings.
#[gpui::test]
fn the_about_star_button_only_opens_github(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    let before = settings(cx);
    assert_eq!(opened_urls(cx), Vec::<String>::new());

    click(cx, "about-star");
    assert_eq!(opened_urls(cx), [crate::build_info::SOURCE_URL]);
    assert_eq!(settings(cx), before, "no setting changes");
}

/// The line at the bottom of What's new only opens the repository in the browser, once:
/// nothing is written to the settings.
#[gpui::test]
fn the_whats_new_star_line_only_opens_github(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    // The folder landing remembers it as the last one: let that happen before settings are read.
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_whats_new(crate::workspace::whats_new_page::Mode::Browse, window, cx);
    });
    cx.run_until_parked();
    let before = settings(cx);
    assert_eq!(opened_urls(cx), Vec::<String>::new());

    // The notes can be longer than the window: the line is pressed as a screen reader does,
    // wherever it is.
    press_as(cx, "Link", &t!("whats_new.star"));
    assert_eq!(opened_urls(cx), [crate::build_info::SOURCE_URL]);
    assert_eq!(settings(cx), before, "no setting changes");
}

fn release(version: &str) -> Release {
    Release {
        version: version.into(),
        exe_url: format!("https://example.test/arke-{version}.exe"),
        exe_name: format!("arke-{version}.exe"),
        size: 1,
        sha_url: None,
        sig_url: String::new(),
        notes: "### Features\n\n- Something new\n\nVirusTotal scans of this release:\n[arke.exe](https://www.virustotal.com/gui/file/x)".into(),
        page: format!("https://example.test/v{version}"),
    }
}

/// A found update shows a corner notice; What's new opens its notes in Arke (the update first,
/// then this version), and closing the notice hides it until a newer version comes.
#[gpui::test]
fn update_notice_shows_the_notes_and_can_be_closed(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.update(|_, cx| Workspace::pretend_build_for_test("0.3.0", Some(Channel::Stable), cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("update-notice").is_none(),
        "nothing found yet"
    );

    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::Available(release("0.4.0"))));
    cx.run_until_parked();
    assert!(cx.debug_bounds("update-notice").is_some());

    click(cx, "update-notice-notes");
    assert_eq!(shown_page(cx), Some(t!("whats_new.title").into_owned()));
    assert_eq!(
        page_versions(cx),
        Some(vec![
            ("0.4.0".to_string(), true),
            ("0.3.0".to_string(), false)
        ])
    );
    let page = ws.update(cx, |ws, _| ws.whats_new_for_test()).unwrap();
    assert!(
        cx.debug_bounds("whats-new-install").is_some(),
        "the page offers the download too"
    );
    drop(page);

    click(cx, "update-notice-close");
    assert!(cx.debug_bounds("update-notice").is_none(), "closed");
    assert_eq!(settings(cx).update_dismissed.as_deref(), Some("0.4.0"));

    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::Available(release("0.5.0"))));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("update-notice").is_some(),
        "a newer version shows it again"
    );

    // Where the update card says the same, it makes way.
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    assert!(cx.debug_bounds("update-notice").is_some());
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    assert!(cx.debug_bounds("update-notice").is_none());
}

/// The lines of the first notes the page shows, as a screen reader reads them: `(role, text)`,
/// a heading or a line of text.
fn first_notes(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    let screen = screen::Screen::read(cx);
    let Some(notes) = screen
        .nodes()
        .find(|n| n.element() == "NamedInteger(\"whats-new-notes\", 0)")
    else {
        return Vec::new();
    };
    notes
        .descendants()
        .into_iter()
        .filter(|n| matches!(n.role(), "Heading" | "Label"))
        .map(|n| {
            // A label's text is in its value (see `A11yExt::a11y_text`).
            let text = if n.value().is_empty() {
                n.label()
            } else {
                n.value()
            };
            (n.role().to_owned(), text.to_owned())
        })
        .collect()
}

/// The notes the page shows first for an update to 0.4.0 in a Traditional Chinese UI, when the
/// changelog fetch gives `fetched`, as [`first_notes`] reads them.
fn update_notes_with(cx: &mut TestAppContext, fetched: Option<&str>) -> Vec<(String, String)> {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.update(|_, cx| Workspace::pretend_build_for_test("0.3.0", Some(Channel::Stable), cx));
    rust_i18n::set_locale("zh-TW");
    crate::whats_new::set_localized_changelog_for_test(fetched);
    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::Available(release("0.4.0"))));
    cx.run_until_parked();
    screen::connect(cx);
    click(cx, "update-notice-notes");
    // The fetch runs on its own thread: give it time to answer. Without a translation nothing
    // changes, so that case just waits the same while.
    let english = first_notes(cx);
    assert!(!english.is_empty(), "the page shows the notes");
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut notes = english.clone();
    while std::time::Instant::now() < deadline && (fetched.is_none() || notes == english) {
        notes = first_notes(cx);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    rust_i18n::set_locale("en");
    notes
}

fn line(role: &str, text: &str) -> (String, String) {
    (role.to_owned(), text.to_owned())
}

/// The GitHub release body is English; with a translated UI the page swaps in that language's
/// changelog section once it is fetched.
#[gpui::test]
fn an_update_shows_its_notes_in_the_ui_language(cx: &mut TestAppContext) {
    let zh = "# 變更記錄

## 0.4.0 (2026-11-20)\n\n### 修正\n\n- 修好圖示\n";
    assert_eq!(
        update_notes_with(cx, Some(zh)),
        [line("Heading", "修正"), line("Label", "修好圖示")]
    );
}

/// A failed fetch (or a changelog without the version) leaves the English release notes.
#[gpui::test]
fn the_english_notes_stay_when_the_translation_cant_be_fetched(cx: &mut TestAppContext) {
    assert_eq!(
        update_notes_with(cx, None),
        [line("Heading", "Features"), line("Label", "Something new")]
    );
}

/// The corner cards stay in the bottom right while they slide in: the slide sets `left` and `top`,
/// which on the placed box itself pinned it to the top left, as tall as the window.
#[gpui::test]
fn corner_cards_stay_in_the_corner_with_motion_on(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    crate::motion::force_for_test(true);
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
    let in_corner = |cx: &mut VisualTestContext, id: &'static str| {
        for wait in [0, 50, 400] {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(wait));
            cx.run_until_parked();
            let b = cx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} should be drawn"));
            assert!(
                b.origin.x > gpui::px(1000.)
                    && b.origin.y > gpui::px(100.)
                    && b.size.height < gpui::px(900.),
                "{id} after {wait} ms: {b:?}"
            );
        }
    };
    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::Available(release("0.4.0"))));
    in_corner(cx, "update-notice");
    crate::motion::force_for_test(false);
}

/// Picking another channel in Settings drops the old channel's answer right away; before, the
/// page kept saying "up to date" until the next check, so switching seemed to do nothing.
/// (Test builds have no releases repo, so this takes the no-check path.)
#[gpui::test]
fn switching_the_channel_drops_the_old_answer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    change(cx, |st| st.update_channel_choice = Some(Channel::Stable));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    click(cx, "update");
    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::UpToDate));
    cx.run_until_parked();

    click(cx, "update-channel");
    click(cx, "update-channel-0");
    assert!(
        matches!(
            cx.update(|_, cx| UpdateState::get(cx)),
            UpdateState::UpToDate
        ),
        "picking the same channel keeps the answer"
    );

    click(cx, "update-channel");
    click(cx, "update-channel-1");
    assert_eq!(settings(cx).update_channel(), Channel::Rc);
    assert!(matches!(
        cx.update(|_, cx| UpdateState::get(cx)),
        UpdateState::Idle
    ));

    // A download in progress isn't thrown away by a change of mind.
    cx.update(|_, cx| {
        UpdateState::set_for_test(cx, UpdateState::Downloading(release("0.4.0"), 1, 2));
    });
    click(cx, "update-channel");
    click(cx, "update-channel-0");
    assert!(matches!(
        cx.update(|_, cx| UpdateState::get(cx)),
        UpdateState::Downloading(..)
    ));
}

/// A screen reader hears the update state (#322): the Updates card says it with its name, and
/// the state line under it is a status that is read when it changes and that Tab reaches.
/// (Test builds have no releases repo, so the line says there is nothing to check.)
#[gpui::test]
fn a_screen_reader_hears_the_update_state(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    click(cx, "update");
    cx.update(|_, cx| UpdateState::set_for_test(cx, UpdateState::UpToDate));
    cx.run_until_parked();

    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let up_to_date = t!("update.up_to_date").into_owned();
    let card = screen.named(&t!("update.title"));
    assert!(
        card.description().starts_with(&up_to_date),
        "{:?}",
        card.description()
    );
    let status = screen
        .with_role("Status")
        .find(|n| n.label() == t!("update.no_source"))
        .expect("the state line is a status");
    assert!(
        status.actions().contains(&"Focus"),
        "{:?}",
        status.actions()
    );
}

/// An installer that exits before installing (Windows' approval prompt declined, for an all-users
/// install) leaves Arke open and saying the update didn't happen, instead of Arke being gone.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "the Windows installer and its exit codes")]
fn an_installer_that_stops_early_leaves_arke_open(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let child = std::process::Command::new("cmd")
        .args(["/c", "exit 1223"])
        .spawn()
        .unwrap();
    cx.update(|_, cx| crate::update::watch_setup(child, None, cx));
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        cx.update(|_, cx| UpdateState::get(cx)),
        UpdateState::Failed(_)
    ) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the installer to exit"
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    match cx.update(|_, cx| UpdateState::get(cx)) {
        UpdateState::Failed(message) => assert!(message.contains("installer"), "{message}"),
        other => panic!("{other:?}"),
    }
}

/// Declining the approval prompt for a downloaded installer keeps the corner notice up with the
/// reason and Try again, and the sidebar badge; the installer is kept for the retry.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "the Windows installer and its exit codes")]
fn a_declined_installer_keeps_the_notice_with_a_retry(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.update(|_, cx| Workspace::pretend_build_for_test("0.3.0", Some(Channel::Stable), cx));
    let installer = PathBuf::from(r"C:\t\arke-0.4.0-setup.exe");
    cx.update(|_, cx| {
        UpdateState::set_for_test(cx, UpdateState::Ready(release("0.4.0"), installer.clone()));
    });
    // 1223: what an Inno Setup installer returns when its approval prompt is declined.
    let child = std::process::Command::new("cmd")
        .args(["/c", "exit 1223"])
        .spawn()
        .unwrap();
    cx.update(|_, cx| crate::update::watch_setup(child, None, cx));
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        cx.update(|_, cx| UpdateState::get(cx)),
        UpdateState::Canceled(..)
    ) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the installer"
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    match cx.update(|_, cx| UpdateState::get(cx)) {
        UpdateState::Canceled(r, exe, why) => {
            assert_eq!((r.version.as_str(), exe), ("0.4.0", installer));
            assert_eq!(why, Stopped::Declined, "the code of a declined prompt");
        }
        other => panic!("{other:?}"),
    }
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("update-notice").is_some(),
        "the notice stays"
    );
    assert!(cx.debug_bounds("update-notice-retry").is_some());
    assert!(
        cx.update(|_, cx| UpdateState::has_news(cx)),
        "and the badge"
    );
}

/// "Restart now" when the new exe can't start (here: not a program at all; on real PCs often
/// antivirus): the previous exe goes back in place, so Arke keeps working after it quits, and
/// the page says why.
#[gpui::test]
fn a_new_version_that_cant_start_is_rolled_back(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let tmp_dir = tempfile::tempdir().unwrap();
    let dir = tmp_dir.path().to_path_buf();
    let exe = dir.join("arke.exe");
    std::fs::write(&exe, b"not a program").unwrap();
    std::fs::write(dir.join("arke.exe.old"), b"the version that runs").unwrap();
    cx.update(|_, cx| crate::update::restart(&exe, cx));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&exe).unwrap(), b"the version that runs");
    assert!(!dir.join("arke.exe.old").exists());
    match cx.update(|_, cx| UpdateState::get(cx)) {
        UpdateState::Failed(message) => {
            assert!(message.contains("arke.exe"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}
