// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a window too narrow for the full sidebar (#480).

use super::favorites::change;
use super::*;
use crate::theme;

fn width(cx: &mut VisualTestContext) -> gpui::Pixels {
    cx.debug_bounds("sidebar-column").unwrap().size.width
}

fn resize(cx: &mut VisualTestContext, width: f32) {
    cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(480.)));
    cx.run_until_parked();
}

/// The sidebar turns to its column of icons in a narrow window and back in a wider one, without
/// touching the setting; one dragged narrow stays while the folder has room beside it.
#[gpui::test]
fn a_narrow_window_shows_the_sidebar_as_icons(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));

    resize(cx, 720.);
    assert_eq!(width(cx), theme::sidebar_full_width(), "as before");
    assert!(cx.debug_bounds("sidebar-edge").is_some());

    resize(cx, 500.);
    assert_eq!(width(cx), theme::rail_w());
    assert!(cx.debug_bounds("sidebar-rail").is_some());
    assert!(cx.debug_bounds("sidebar-edge").is_none(), "no room to drag");
    assert!(!settings(cx).sidebar_collapsed, "the setting stays");

    resize(cx, 1000.);
    assert_eq!(width(cx), theme::sidebar_full_width(), "back by itself");

    change(cx, |st| st.sidebar_width = 180.);
    resize(cx, 660.);
    assert_eq!(width(cx), theme::sidebar_full_width(), "there is room");
    change(cx, |st| st.sidebar_width = 420.);
    resize(cx, 720.);
    assert_eq!(width(cx), theme::sidebar_full_width(), "as before");
}

/// Ctrl+B in a narrow window opens the sidebar over the content with the keyboard in it, and
/// closes it again; so does the keyboard leaving it. A wider window doesn't keep it open.
#[gpui::test]
fn ctrl_b_opens_the_sidebar_over_a_narrow_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    resize(cx, 500.);
    let open = |cx: &mut VisualTestContext| cx.debug_bounds("sidebar-peek").is_some();
    let list = view.read_with(cx, gpui::Focusable::focus_handle);
    let keys = |cx: &mut VisualTestContext| !cx.update(|window, _| list.is_focused(window));

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(open(cx) && keys(cx));
    assert_eq!(width(cx), theme::rail_w(), "over the content");
    assert!(!settings(cx).sidebar_collapsed);

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(!open(cx) && !keys(cx));

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    cx.update(|window, cx| window.focus(&list, cx));
    cx.run_until_parked();
    assert!(!open(cx), "gone with the keyboard");

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    resize(cx, 1000.);
    assert!(!open(cx));
    resize(cx, 500.);
    assert!(!open(cx), "not open by itself");

    // The keyboard in the full sidebar goes to the folder when the window gets too narrow.
    resize(cx, 1000.);
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert!(keys(cx));
    resize(cx, 500.);
    assert!(!keys(cx));
}

/// In the smallest window the buttons at the bottom of the column of icons and the palette are
/// whole.
#[gpui::test]
fn everything_is_inside_the_smallest_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    change(cx, |st| {
        st.tab_layout = crate::settings::TabLayout::Vertical;
    });
    ws.update_in(cx, |ws, window, cx| {
        for at in 1..4 {
            ws.open_tab(PathBuf::from(r"C:\a"), at, true, window, cx);
        }
    });
    cx.update(|_, cx| {
        crate::saved_workspaces::WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(
                |w| {
                    for name in ["One", "Two", "Three"] {
                        let _ = w.save(name, vec![saved_tab(r"C:\a", false)], 0);
                    }
                },
                cx,
            );
        });
    });
    resize(cx, 500.);
    assert!(cx.debug_bounds("rail One").is_some());
    let settings = format!("rail {}", t!("settings.title"));
    let bottom = cx.debug_bounds(settings.leak()).unwrap().bottom();
    assert!(bottom <= gpui::px(480.), "{bottom:?}");

    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    let palette = cx.debug_bounds("location-palette").unwrap();
    assert!(palette.left() > gpui::px(0.) && palette.right() < gpui::px(500.));
    assert!(palette.bottom() <= gpui::px(480.), "{palette:?}");
}

/// Two windows of different widths each have their own sidebar.
#[gpui::test]
fn each_window_fits_its_own_sidebar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    resize(cx, 500.);
    // Another, wider window drew last.
    theme::set_sidebar_squeezed(false);
    assert!(ws.update(cx, |ws, _| ws.sidebar_is_rail()));
    resize(cx, 1000.);
    theme::set_sidebar_squeezed(true);
    assert!(!ws.update(cx, |ws, _| ws.sidebar_is_rail()));
}
