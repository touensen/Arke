// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for a window in two sides, each with tabs of its own (`workspace/sides.rs`): tabs
//! on top get a strip per side, tabs go from one side to the other, and a window too narrow for
//! two folders shows the side in use. With the tabs in the sidebar one tab holds both folders.

use gpui::{Modifiers, MouseButton, Pixels, Point, point, px, size};

use super::kit::{bounds, come_to_rest, p, settle};
use super::*;
use crate::settings::{SettingsStore, TabLayout, TabStripPlace};
use crate::workspace::{SameFolderInOtherPane, SwapPanes, ToggleSplit};

fn layout(cx: &mut VisualTestContext, layout: TabLayout) {
    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(move |st| st.tab_layout = layout, cx));
    });
    settle(cx);
}

/// `dirs`, each with the folders one, two and three.
fn folders(dirs: &[&str]) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    for dir in dirs {
        fs.insert_dir(
            *dir,
            vec![super::dir("one"), super::dir("two"), super::dir("three")],
        );
        for sub in ["one", "two", "three"] {
            fs.insert_dir(Path::new(dir).join(sub), vec![file("a.txt", 1)]);
        }
    }
    fs
}

/// A window `width` wide with tabs on top on each of `dirs`, the last one shown.
fn window<'a>(
    cx: &'a mut TestAppContext,
    dirs: &[&str],
    width: f32,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let (ws, cx) = setup_workspace(cx, folders(dirs), dirs[0]);
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "the first folder", loaded(dirs[0]));
    for path in &dirs[1..] {
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(p(path), at, true, window, cx);
        });
        wait_active(&ws, cx, path);
    }
    cx.simulate_resize(size(px(width), px(700.)));
    layout(cx, TabLayout::Horizontal);
    (ws, cx)
}

fn wait_active(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str) {
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, path, loaded(path));
    cx.run_until_parked();
}

/// The folders of the tabs on each side, and the ones shown; without a right side, the second
/// list is empty and one is shown.
#[derive(Debug, PartialEq)]
struct Sides {
    left: Vec<String>,
    right: Vec<String>,
    shown: Vec<String>,
}

fn sides(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Sides {
    ws.update(cx, |ws, cx| {
        let session = ws.session_snapshot(cx);
        let mut names: Vec<String> = session
            .tabs
            .iter()
            .map(|t| t.panes[0].display().to_string())
            .collect();
        let shown = session.split.as_ref().map_or_else(
            || vec![names[session.active].clone()],
            |s| s.shown.iter().map(|&ix| names[ix].clone()).collect(),
        );
        let right = session
            .split
            .map_or_else(Vec::new, |s| names.split_off(s.right_from));
        Sides {
            left: names,
            right,
            shown,
        }
    })
}

fn expect(left: &[&str], right: &[&str], shown: &[&str]) -> Sides {
    let owned = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect();
    Sides {
        left: owned(left),
        right: owned(right),
        shown: owned(shown),
    }
}

fn active_folder(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    ws.update(cx, |ws, cx| {
        let view = ws.active_view().read(cx);
        view.display_path()
            .map_or_default(|path| path.display().to_string())
    })
}

fn split_button(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    settle(cx);
}

fn activate(ws: &Entity<Workspace>, cx: &mut VisualTestContext, ix: usize) {
    ws.update_in(cx, |ws, window, cx| ws.activate(ix, window, cx));
    settle(cx);
}

fn go(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str) {
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |v, cx| v.navigate(p(path), NavKind::New, cx));
    wait_active(ws, cx, path);
}

fn move_to(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
    settle(cx);
}

fn start_drag(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    move_to(cx, at + point(px(12.), px(1.)));
    cx.update(|_, cx| assert!(cx.has_active_drag(), "the drag should have started"));
}

fn release(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
}

const ABC: &[&str] = &[r"C:\a", r"C:\b", r"C:\c"];

/// With the tabs on top the split button opens a second side with a strip of its own; new tabs
/// and Ctrl+Tab stay on the side in use, and the other one keeps what it shows.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn each_side_has_its_own_tabs(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    assert!(cx.debug_bounds("tab-strip-right").is_none());
    split_button(&ws, cx);
    assert_eq!(sides(&ws, cx), expect(ABC, &[r"C:\c"], &[r"C:\c", r"C:\c"]));
    let left = bounds(cx, "tab-strip");
    let right = bounds(cx, "tab-strip-right");
    assert!(left.right() <= right.left(), "{left:?} then {right:?}");
    assert_eq!(left.top(), right.top());

    // The right side is in use: its tabs change, the left one's don't.
    go(&ws, cx, r"C:\c\one");
    ws.update_in(cx, |ws, window, cx| {
        ws.open_child_tab(3, p(r"C:\c\two"), true, window, cx);
    });
    wait_active(&ws, cx, r"C:\c\two");
    assert_eq!(
        sides(&ws, cx),
        expect(ABC, &[r"C:\c\one", r"C:\c\two"], &[r"C:\c", r"C:\c\two"])
    );
    cx.simulate_keystrokes("ctrl-tab");
    settle(cx);
    assert_eq!(active_folder(&ws, cx), r"C:\c\one", "round its own side");

    // Another tab of the left side: that one shows it, the right one stays as it is.
    activate(&ws, cx, 0);
    // Other programs are told which tab is beside the active one.
    let told = ws.update(cx, |ws, cx| ws.api_state_for_test(cx));
    let beside: Vec<bool> = told.tabs.iter().map(|t| t.beside).collect();
    assert_eq!(
        (told.active_tab, beside),
        (0, vec![false, false, false, true, false])
    );
    assert_eq!(
        sides(&ws, cx).shown,
        [r"C:\a".to_owned(), r"C:\c\one".to_owned()]
    );
    cx.simulate_keystrokes("ctrl-shift-tab");
    settle(cx);
    assert_eq!(active_folder(&ws, cx), r"C:\c", "the left side's last");
}

/// Unsplitting puts both sides' tabs in one row. The tab the split button opened closes when
/// nothing was done in it; used, it stays (#796, #1511).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn unsplitting_keeps_the_tabs_that_were_used(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    split_button(&ws, cx);
    split_button(&ws, cx);
    assert_eq!(sides(&ws, cx), expect(ABC, &[], &[r"C:\c"]));

    split_button(&ws, cx);
    go(&ws, cx, r"C:\c\one");
    split_button(&ws, cx);
    assert_eq!(
        sides(&ws, cx),
        expect(
            &[r"C:\a", r"C:\b", r"C:\c", r"C:\c\one"],
            &[],
            &[r"C:\c\one"]
        )
    );
}

/// Closing a side's last tab leaves one side, as Ctrl+W on a split tab does.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn closing_a_sides_last_tab_leaves_one_side(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    split_button(&ws, cx);
    go(&ws, cx, r"C:\c\one");
    cx.simulate_keystrokes("ctrl-w");
    settle(cx);
    assert_eq!(sides(&ws, cx), expect(ABC, &[], &[r"C:\c"]));
    assert!(cx.debug_bounds("tab-strip-right").is_none());

    // It comes back as a tab of the one row.
    cx.simulate_keystrokes("ctrl-shift-t");
    settle(cx);
    let back = sides(&ws, cx);
    assert_eq!(back.right, Vec::<String>::new());
    assert!(back.left.contains(&r"C:\c\one".to_owned()), "{back:?}");
}

/// The tab menu opens a second side with a tab, sends one to the other side, and opens a tab's
/// folder there as well (#2089, #2278).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tab_menu_puts_tabs_on_the_other_side(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    let beside = t!("sidebar.tab_beside").into_owned();
    let other = t!("sidebar.tab_side").into_owned();
    let too = t!("sidebar.tab_copy_side").into_owned();

    // c is shown: a goes beside it.
    side_menus::run_tab_menu(cx, 0, &beside);
    settle(cx);
    assert_eq!(
        sides(&ws, cx),
        expect(&[r"C:\b", r"C:\c"], &[r"C:\a"], &[r"C:\c", r"C:\a"])
    );
    // The right side's only tab has nowhere to go, but its folder opens on the left too.
    let labels = side_menus::tab_menu_labels(cx, 2);
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!labels.contains(&other), "{labels:?}");
    side_menus::run_tab_menu(cx, 2, &too);
    settle(cx);
    assert_eq!(
        sides(&ws, cx),
        expect(
            &[r"C:\b", r"C:\c", r"C:\a"],
            &[r"C:\a"],
            &[r"C:\a", r"C:\a"]
        )
    );
    side_menus::run_tab_menu(cx, 0, &other);
    settle(cx);
    assert_eq!(
        sides(&ws, cx),
        expect(
            &[r"C:\c", r"C:\a"],
            &[r"C:\a", r"C:\b"],
            &[r"C:\a", r"C:\b"]
        )
    );
}

/// With the tabs in the sidebar, "Show beside the current tab" makes one tab of the two.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn in_the_sidebar_two_tabs_become_one(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    layout(cx, TabLayout::Vertical);
    let beside = t!("sidebar.tab_beside").into_owned();
    side_menus::run_tab_menu(cx, 0, &beside);
    settle(cx);
    let tabs: Vec<Vec<PathBuf>> = ws.update(cx, |ws, cx| {
        let session = ws.session_snapshot(cx);
        session.tabs.into_iter().map(|t| t.panes).collect()
    });
    assert_eq!(
        tabs,
        [vec![p(r"C:\b")], vec![p(r"C:\c"), p(r"C:\a")]],
        "one tab with both folders"
    );
}

/// A tab dragged over the other side's strip goes there, and Esc puts it back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_tab_is_dragged_to_the_other_side(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    split_button(&ws, cx);
    go(&ws, cx, r"C:\c\one");
    let before = sides(&ws, cx);
    let to = bounds(cx, "tab-strip-right").center();

    let from = bounds(cx, "tab-0").center();
    start_drag(cx, from);
    move_to(cx, to);
    cx.simulate_keystrokes("escape");
    settle(cx);
    release(cx, to);
    assert_eq!(sides(&ws, cx).left, before.left, "Esc puts it back");
    assert_eq!(sides(&ws, cx).right, before.right);

    let from = bounds(cx, "tab-0").center();
    start_drag(cx, from);
    move_to(cx, to);
    release(cx, to);
    let after = sides(&ws, cx);
    assert_eq!(after.left, [r"C:\b", r"C:\c"]);
    assert_eq!(after.right.len(), 2, "{after:?}");
    assert!(after.right.contains(&r"C:\a".to_owned()), "{after:?}");
    assert_eq!(active_folder(&ws, cx), r"C:\a", "shown where it went");
}

/// #3097: the place offered while a tab is dragged is the paper it goes to, with the preview shown
/// beside the panes or not: it lay over the preview, and into the other side.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_place_offered_is_the_paper_the_tab_goes_to(cx: &mut TestAppContext) {
    const WIDTH: f32 = 1600.;
    let (ws, cx) = window(cx, ABC, WIDTH);
    let over = point(px(WIDTH / 2.), px(400.));
    // What is offered while tab `ix` is dragged.
    let offered = |cx: &mut VisualTestContext, ix: usize| {
        let tab: &'static str = Box::leak(format!("tab-{ix}").into_boxed_str());
        let from = bounds(cx, tab).center();
        start_drag(cx, from);
        move_to(cx, over);
        let zone = bounds(cx, "split-drop-zone");
        cx.simulate_keystrokes("escape");
        settle(cx);
        release(cx, from);
        zone
    };
    let same = |zone: gpui::Bounds<Pixels>, paper: gpui::Bounds<Pixels>, what: &str| {
        let off = [
            zone.left() - paper.left(),
            zone.right() - paper.right(),
            zone.top() - paper.top(),
            zone.bottom() - paper.bottom(),
        ];
        assert!(
            off.iter().all(|by| by.abs() < px(1.)),
            "{what}: offered {zone:?}, the paper is {paper:?}"
        );
    };
    let places = [
        (TabLayout::Horizontal, TabStripPlace::OwnRow),
        (TabLayout::Horizontal, TabStripPlace::TitleBar),
        (TabLayout::Vertical, TabStripPlace::OwnRow),
    ];
    for (tabs, place) in places {
        for preview in [false, true] {
            let what = format!("{tabs:?}, {place:?}, preview {preview}");
            super::kit::change(cx, |st| {
                st.tab_layout = tabs;
                st.tab_strip_place = place;
                st.preview_pane = preview;
            });
            settle(cx);
            activate(&ws, cx, 2);

            // One side: where the tab is once it was dropped.
            let from = bounds(cx, "tab-0").center();
            start_drag(cx, from);
            move_to(cx, over);
            let zone = bounds(cx, "split-drop-zone");
            let inside = point(zone.right() - px(40.), zone.center().y);
            move_to(cx, inside);
            release(cx, inside);
            come_to_rest(cx);
            assert_eq!(
                cx.debug_bounds("shared-preview").is_some(),
                preview,
                "{what}"
            );
            let right = bounds(cx, "paper");
            same(zone, right, &format!("one side, {what}"));

            if tabs == TabLayout::Horizontal {
                // Two sides: from the left one to the right one's paper, and back to the left's,
                // which ends a gap before the right one's.
                same(offered(cx, 0), right, &format!("to the right, {what}"));
                let last = ws.update(cx, |ws, _| ws.tab_views().count() - 1);
                let mut left = right;
                left.origin.x = crate::theme::sidebar_width();
                left.size.width = right.left() - crate::theme::paper_gap() - left.origin.x;
                same(offered(cx, last), left, &format!("to the left, {what}"));
            }
            split_button(&ws, cx);
        }
    }
}

/// Nothing is drawn beside Settings, so dragging its tab, or another over it, offers no split,
/// and neither does the tab's menu (#2659).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn no_split_is_offered_with_settings(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    let offered = |cx: &mut VisualTestContext, tab: &'static str| {
        let from = bounds(cx, tab).center();
        start_drag(cx, from);
        move_to(cx, point(px(700.), px(400.)));
        let zone = cx.debug_bounds("split-drop-zone").is_some();
        cx.simulate_keystrokes("escape");
        settle(cx);
        release(cx, from);
        zone
    };
    assert!(offered(cx, "tab-2"), "a folder's tab");

    cx.simulate_keystrokes("ctrl-,");
    settle(cx);
    let settings = ws.update(cx, |ws, _| ws.active);
    assert_eq!(settings, 3, "Settings has a tab of its own");
    assert!(!offered(cx, "tab-3"), "the tab of Settings");
    let labels = side_menus::tab_menu_labels(cx, 3);
    cx.simulate_keystrokes("escape");
    settle(cx);
    let other = t!("sidebar.tab_side").into_owned();
    assert!(!labels.contains(&other), "{labels:?}");
}

/// A window too narrow for two folders shows the side in use over its whole width. Both sides'
/// tabs are on one strip, a click on one of the other's shows that side, and wide again the two
/// are as they were.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_narrow_window_shows_the_side_in_use(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    split_button(&ws, cx);
    go(&ws, cx, r"C:\c\one");
    let before = sides(&ws, cx);

    // Half a 1920 px screen still has both.
    cx.simulate_resize(size(px(960.), px(700.)));
    settle(cx);
    assert!(cx.debug_bounds("tab-strip-right").is_some());

    cx.simulate_resize(size(px(720.), px(700.)));
    settle(cx);
    assert!(cx.debug_bounds("tab-strip-right").is_none());
    assert!(cx.debug_bounds("strip-sides-line").is_some());
    assert_eq!(sides(&ws, cx), before, "hidden, not closed");
    let right = ws.update(cx, |ws, _| ws.active_view().clone());
    let width = right.update(cx, |v, _| v.list_bounds_for_test().size.width);
    assert!(width > px(380.), "the side in use has the room: {width:?}");

    // The left side's tab shows the left side; the right one keeps its folder.
    // The strip is scrolled to that one: a step back has the tab before it whole.
    let strip = bounds(cx, "tab-strip");
    cx.simulate_click(
        point(strip.left() + px(8.), strip.center().y),
        Modifiers::none(),
    );
    settle(cx);
    let at = bounds(cx, "tab-2").center();
    cx.simulate_click(at, Modifiers::none());
    settle(cx);
    assert_eq!(active_folder(&ws, cx), r"C:\c");
    cx.simulate_resize(size(px(1400.), px(700.)));
    settle(cx);
    assert!(cx.debug_bounds("tab-strip-right").is_some());
    assert_eq!(sides(&ws, cx), before);
}

/// The commands: split and back, the sides exchanged, and this folder on the other side.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn commands_split_swap_and_mirror(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    cx.dispatch_action(ToggleSplit);
    settle(cx);
    go(&ws, cx, r"C:\c\one");
    cx.dispatch_action(SwapPanes);
    settle(cx);
    assert_eq!(
        sides(&ws, cx),
        expect(&[r"C:\c\one"], ABC, &[r"C:\c\one", r"C:\c"])
    );
    assert_eq!(active_folder(&ws, cx), r"C:\c\one", "still in use");

    cx.dispatch_action(SameFolderInOtherPane);
    settle(cx);
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    wait_until(cx, &right, "the same folder", loaded(r"C:\c\one"));
    assert_eq!(sides(&ws, cx).shown, [r"C:\c\one", r"C:\c\one"]);
    assert_eq!(ws.update(cx, |ws, _| ws.active_pane()), 0);

    cx.dispatch_action(ToggleSplit);
    settle(cx);
    assert_eq!(sides(&ws, cx).right, Vec::<String>::new());

    // Both work on a split tab in the sidebar as well.
    layout(cx, TabLayout::Vertical);
    cx.dispatch_action(ToggleSplit);
    settle(cx);
    go(&ws, cx, r"C:\b");
    cx.dispatch_action(SwapPanes);
    settle(cx);
    let panes = ws.update(cx, |ws, cx| {
        let session = ws.session_snapshot(cx);
        session.tabs[session.active].panes.clone()
    });
    assert_eq!(panes, [p(r"C:\b"), p(r"C:\c\one")]);
}

/// Moving the tabs to the sidebar keeps what the window shows: its two folders become one split
/// tab, and moved back on top that tab is the two sides again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn changing_where_the_tabs_are_keeps_both_folders(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, ABC, 1400.);
    split_button(&ws, cx);
    go(&ws, cx, r"C:\c\one");
    let before = sides(&ws, cx);
    layout(cx, TabLayout::Vertical);
    let tabs: Vec<Vec<PathBuf>> = ws.update(cx, |ws, cx| {
        let session = ws.session_snapshot(cx);
        assert!(session.split.is_none());
        session.tabs.into_iter().map(|t| t.panes).collect()
    });
    assert_eq!(
        tabs,
        [
            vec![p(r"C:\a")],
            vec![p(r"C:\b")],
            vec![p(r"C:\c"), p(r"C:\c\one")]
        ]
    );
    layout(cx, TabLayout::Horizontal);
    assert_eq!(sides(&ws, cx), before);
}

/// A folder let go on the split button opens beside the pane, two open side by side (#2405);
/// nothing is moved.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folders_dropped_on_the_split_button_open_side_by_side(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, &[r"C:\a"], 1400.);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let button = bounds(cx, "toggle-split").center();
    tab_drag::start_row_drag(cx, &view, 0);
    move_to(cx, button);
    release(cx, button);
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    let first = view.update(cx, |v, _| view_names(v)[0].clone());
    let folder = Path::new(r"C:\a").join(&first);
    wait_until(
        cx,
        &right,
        "the folder beside",
        loaded(folder.to_str().unwrap()),
    );
    assert_eq!(
        sides(&ws, cx).shown,
        [r"C:\a".to_owned(), folder.display().to_string()]
    );

    // Back to one pane, then two of its folders.
    split_button(&ws, cx);
    ws.update_in(cx, |ws, window, cx| ws.close_tab(1, window, cx));
    settle(cx);
    cx.simulate_keystrokes("home shift-down");
    settle(cx);
    let names = view.update(cx, |v, _| selected_names(v));
    assert_eq!(names.len(), 2);
    let button = bounds(cx, "toggle-split").center();
    tab_drag::start_row_drag(cx, &view, 0);
    move_to(cx, button);
    release(cx, button);
    let both: Vec<String> = names
        .iter()
        .map(|n| Path::new(r"C:\a").join(n).display().to_string())
        .collect();
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    wait_until(cx, &view, "the first here", loaded(&both[0]));
    wait_until(cx, &right, "the second beside", loaded(&both[1]));
    assert_eq!(sides(&ws, cx).shown, both);
}

/// A new window opens in two sides when the one used last had them, both on its folder; back to
/// one, the side nothing was done in goes (#1090).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_new_window_opens_split_as_the_last_one_was(cx: &mut TestAppContext) {
    let (ws, vcx) = window(cx, ABC, 1400.);
    let services = Services {
        fs: folders(ABC) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let cx = &mut vcx.cx;
    let open = |cx: &mut TestAppContext| {
        let asked = crate::app_windows::Asked {
            target: arke_core::takeover::Target::Folder(p(r"C:\b")),
            select: Vec::new(),
        };
        let now = std::time::Instant::now();
        let handle = cx
            .update(|cx| {
                crate::app_windows::open_explorer_window(
                    cx,
                    &services,
                    Some(asked),
                    None,
                    now,
                    None,
                )
            })
            .expect("a window");
        cx.run_until_parked();
        handle
    };
    let first = cx.windows()[0];
    let split = |cx: &mut TestAppContext, on: bool| {
        cx.update(|cx| crate::session::activated(first, cx));
        ws.update(cx, |ws, _| assert_eq!(ws.shows_two(), on));
    };
    split(cx, false);
    let one = open(cx);
    cx.update(|cx| assert_eq!(one.read(cx).unwrap().pane_views().len(), 1));

    let mut in_first = VisualTestContext::from_window(first, cx);
    split_button(&ws, &mut in_first);
    split(cx, true);
    let two = open(cx);
    let two_ws = two.root(cx).unwrap();
    let mut cx = VisualTestContext::from_window(two.into(), cx);
    settle(&mut cx);
    assert_eq!(
        sides(&two_ws, &mut cx),
        expect(&[r"C:\b"], &[r"C:\b"], &[r"C:\b", r"C:\b"])
    );
    assert_eq!(
        two_ws.update(&mut cx, |ws, _| ws.active_pane()),
        0,
        "the folder asked for is in use"
    );
    split_button(&two_ws, &mut cx);
    assert_eq!(sides(&two_ws, &mut cx), expect(&[r"C:\b"], &[], &[r"C:\b"]));
}
