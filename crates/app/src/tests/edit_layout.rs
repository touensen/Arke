// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The layout editor on the real window (`workspace/edit_layout.rs`, R-1 D): it opens from the
//! pen, the pane bar's menu and the command palette over the window as it is drawn, which takes
//! no clicks or keys meanwhile; its handles sit over the window's own buttons and headings, and
//! it draws its own pane bar with every button; Done keeps what changed and Esc puts it all
//! back; a drag moves a button live, the others making room and a line marking where it lands;
//! the tab strip's place is chosen in the dock; the bin hides and refuses; everything works from
//! the keyboard, and screen readers hear what moved; a split tab shows both panes, the other
//! faded; and the tip shows the first time only.

use std::borrow::Cow;
use std::sync::Arc;

use gpui::{Bounds, Modifiers, MouseButton, Pixels, point, px, size};

use super::*;
use crate::layout::{EditLayout, Item};
use crate::settings::{
    NavPlace, Settings, SettingsStore, SidebarSection, TabLayout, TabStripPlace,
};

const HERE: &str = r"C:\w";

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    settle(cx);
}

fn current(cx: &mut VisualTestContext) -> Settings {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.clone())
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    let id: &'static str = selector.to_owned().leak();
    cx.debug_bounds(id).is_some()
}

fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let id: &'static str = selector.to_owned().leak();
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// Whether the editor's handle `piece` sits over the window's own `real` control.
fn over(cx: &mut VisualTestContext, piece: &str, real: &str) -> bool {
    bounds(cx, piece).contains(&bounds(cx, real).center())
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::none());
    settle(cx);
}

/// Whether a screen reader was told `text` (a status line read as it changes).
fn told(cx: &mut VisualTestContext, text: &str) -> bool {
    screen::connect(cx);
    settle(cx);
    screen::Screen::read(cx)
        .with_role("Status")
        .any(|n| n.label() == text)
}

/// What a screen reader reads as focused.
fn focused(cx: &mut VisualTestContext) -> Option<String> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .focused()
        .map(|n| n.label().to_owned())
}

/// Tab until a screen reader reads `label` as focused.
fn tab_to(cx: &mut VisualTestContext, label: &str) {
    for _ in 0..60 {
        if focused(cx).as_deref() == Some(label) {
            return;
        }
        cx.simulate_keystrokes("tab");
        settle(cx);
    }
    panic!("Tab never reached {label}: on {:?}", focused(cx));
}

/// Takes what is drawn at `from` and holds it over the middle of `to`, as the mouse does;
/// returns where it is held.
fn hold(cx: &mut VisualTestContext, from: &str, to: &str) -> gpui::Point<Pixels> {
    let (from, to) = (bounds(cx, from), bounds(cx, to));
    cx.simulate_mouse_down(from.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from.center() + point(px(8.), px(-2.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    settle(cx);
    cx.simulate_mouse_move(to.center(), Some(MouseButton::Left), Modifiers::none());
    settle(cx);
    to.center()
}

/// Drags what is drawn at `from` to the middle of `to` and lets it go there.
fn drag(cx: &mut VisualTestContext, from: &str, to: &str) {
    let at = hold(cx, from, to);
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
}

/// A wide window on [`HERE`], the editor's tip already seen.
fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        HERE,
        (0..3).map(|i| file(&format!("f{i}.txt"), 1)).collect(),
    );
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), HERE);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(HERE));
    cx.simulate_resize(size(px(1600.), px(900.)));
    change(cx, |st| st.layout_tip_seen = true);
    (ws, view, cx)
}

/// Selects the first file alone: Open, Cut, Copy, Rename and Delete show in the bar.
fn select_one(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    view.update(cx, |v, cx| {
        v.selection.clear();
        v.selection.select_name("f0.txt".into());
        cx.notify();
    });
    settle(cx);
}

/// The pen in the navigation group opens the editor.
fn edit(cx: &mut VisualTestContext) {
    click(cx, "edit-layout");
    assert!(drawn(cx, "layout-editor"), "the editor is open");
}

/// The pane bar's actions as stored.
fn actions(cx: &mut VisualTestContext) -> Vec<String> {
    current(cx).pane_bar_order.into_iter().take(8).collect()
}

/// What screen readers call a pane bar button on the editor's bar: with the state it shows in,
/// for one the bar draws only in some state.
fn read_as(key: &str, state: &str) -> String {
    t!("layout.moved", name = t!(key), position = t!(state)).into_owned()
}

/// Opened from a button's "Edit layout…", the editor lies over the window as it is: the panes,
/// the list and the bar stay drawn, its handles over the window's headings, its own bar over
/// the pane's. Shift+Alt moves a button there as outside it, the real bar drawing it in its new
/// place too, and Esc puts the arrangement back as it found it. Opened again from the pen, Done
/// keeps the move.
#[gpui::test]
fn done_keeps_the_changes_and_esc_puts_them_back(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx);
    select_one(cx, &view);
    side_menus::right_click(cx, "toggle-preview");
    side_menus::pick(cx, &t!("layout.edit_menu"));
    settle(cx);
    assert!(drawn(cx, "layout-editor"));
    assert!(
        drawn(cx, "pane-row") && drawn(cx, "row-0"),
        "the window stays"
    );
    assert!(
        over(cx, "layout-pane-bar", "sel-cut"),
        "its bar over the pane's"
    );
    assert!(over(cx, "layout-piece-network", "network-header"));
    let cut = read_as("sel.cut", "layout.tag_selection");
    tab_to(cx, &cut);
    cx.simulate_keystrokes("alt-shift-left");
    settle(cx);
    assert_eq!(
        actions(cx),
        [
            "paste",
            "new_folder",
            "peer",
            "cut",
            "open",
            "copy",
            "rename",
            "delete"
        ]
    );
    assert!(told(cx, &crate::layout::moved_text(Item::Cut, 3, 8)));
    assert_eq!(focused(cx), Some(cut.clone()), "the keyboard stays on it");
    assert!(
        bounds(cx, "sel-cut").left() < bounds(cx, "sel-open").left(),
        "the bar draws it where it went"
    );
    assert!(
        bounds(cx, "layout-piece-cut").left() < bounds(cx, "layout-piece-open").left(),
        "and the editor's bar"
    );

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!drawn(cx, "layout-editor"));
    assert!(current(cx).pane_bar_order.is_empty(), "put back");
    assert!(bounds(cx, "sel-open").left() < bounds(cx, "sel-cut").left());

    edit(cx);
    tab_to(cx, &cut);
    cx.simulate_keystrokes("alt-shift-left");
    settle(cx);
    click(cx, "layout-done");
    assert!(!drawn(cx, "layout-editor"));
    assert_eq!(actions(cx)[3], "cut", "kept");
}

/// The Shelf is a section of its own (#1028): picked up in the editor, it goes where it is let go.
/// It used to follow the pointer and then stay where it was (#1027).
#[gpui::test]
fn the_shelf_goes_where_it_is_let_go(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    edit(cx);
    assert!(drawn(cx, "layout-piece-shelf"), "the Shelf has its handle");
    hold(cx, "layout-piece-shelf", "layout-piece-this_pc");
    assert!(cx.update(|_, cx| cx.has_active_drag()), "it is picked up");
    let at = bounds(cx, "layout-piece-this_pc").center();
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
    click(cx, "layout-done");
    let order = crate::layout::sections(&current(cx));
    let place = |item: Item| order.iter().position(|i| *i == item);
    let (shelf, this_pc) = (place(Item::Shelf), place(Item::ThisPc));
    assert!(
        shelf.zip(this_pc).is_some_and(|(s, p)| s.abs_diff(p) == 1),
        "it went next to This PC: {order:?}"
    );
    assert_eq!(crate::layout::foot(&current(cx)), [Item::RecycleBin]);

    // Let go on the bottom row, it is back in it.
    edit(cx);
    hold(cx, "layout-piece-shelf", "layout-piece-recycle_bin");
    let at = bounds(cx, "layout-piece-recycle_bin").center();
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
    click(cx, "layout-done");
    assert_eq!(
        crate::layout::foot(&current(cx)),
        [Item::Shelf, Item::RecycleBin]
    );
}

/// #1262, #1258: the drives under This PC are arranged here too, by dragging or with Shift+Alt
/// and the arrows, and hidden or shown again; a folded This PC is open meanwhile. Cancel puts
/// them back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_drives_are_arranged_and_hidden(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(HERE, vec![file("f0.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell
        .extra_places
        .lock()
        .extend(["C", "D", "E"].map(|letter| crate::shell::Place {
            label: format!("Disk {letter}"),
            path: PathBuf::from(format!(r"{letter}:\")),
            kind: crate::shell::PlaceKind::Drive {
                remote: false,
                space: None,
            },
        }));
    let (ws, cx) = setup_workspace_with(cx, fs, shell, HERE);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(HERE)(v) && v.places.len() >= 3
    });
    cx.simulate_resize(size(px(1600.), px(900.)));
    change(cx, |st| {
        st.layout_tip_seen = true;
        st.toggle_collapsed(SidebarSection::ThisPc);
    });
    assert!(!drawn(cx, "sidebar Disk C"), "folded");
    let order = |cx: &mut VisualTestContext| {
        let mut rows: Vec<(Pixels, &str)> = Vec::new();
        for letter in ["C", "D", "E"] {
            let row = format!("sidebar Disk {letter}");
            if drawn(cx, &row) {
                rows.push((bounds(cx, &row).top(), letter));
            }
        }
        rows.sort_by(|a, b| f32::from(a.0).total_cmp(&f32::from(b.0)));
        rows.into_iter().map(|(_, l)| l).collect::<String>()
    };

    edit(cx);
    assert_eq!(order(cx), "CDE");
    drag(cx, r"layout-place-E:\", r"layout-place-C:\");
    assert_eq!(order(cx), "ECD");
    let said = t!(
        "layout.moved",
        name = "Disk E",
        position = crate::key_reorder::position_text(0, 3)
    );
    assert!(told(cx, &said), "{said}");

    tab_to(cx, "Disk C");
    cx.simulate_keystrokes("alt-shift-down");
    settle(cx);
    assert_eq!(order(cx), "EDC");
    assert_eq!(
        focused(cx).as_deref(),
        Some("Disk C"),
        "the keyboard stays on it"
    );
    // Hidden it keeps its place here, and is gone once the editor is done.
    cx.simulate_keystrokes("delete");
    settle(cx);
    assert_eq!(order(cx), "EDC");
    drag(cx, r"layout-place-D:\", "layout-tray");
    click(cx, r"layout-place-C:\");
    click(cx, "layout-done");
    change(cx, |st| st.toggle_collapsed(SidebarSection::ThisPc));
    assert_eq!(order(cx), "EC");

    edit(cx);
    drag(cx, r"layout-place-C:\", r"layout-place-E:\");
    click(cx, r"layout-place-D:\");
    assert_eq!(order(cx), "CED");
    click(cx, "layout-cancel");
    assert_eq!(order(cx), "EC", "Cancel puts them back");
}

/// While the editor is open the window under it shows but doesn't act: a click on a file
/// doesn't select it, and the list's keys don't move in it.
#[gpui::test]
fn the_window_under_the_editor_takes_no_clicks_or_keys(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx);
    edit(cx);
    click(cx, "row-0");
    cx.simulate_keystrokes("down ctrl-a");
    settle(cx);
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 0);
    assert!(drawn(cx, "layout-editor"), "still open");
}

/// Held over another button, a dragged one takes its place in the real bar at once (the others
/// make room) and a line marks where it lands; let go, it stays there and screen readers hear
/// where.
#[gpui::test]
fn a_drag_moves_a_real_button_live_with_an_insertion_line(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx);
    select_one(cx, &view);
    edit(cx);
    assert!(!drawn(cx, "layout-insertion"));
    let at = hold(cx, "layout-piece-delete", "layout-piece-open");
    let moved = [
        "paste",
        "new_folder",
        "peer",
        "delete",
        "open",
        "cut",
        "copy",
        "rename",
    ];
    assert_eq!(actions(cx), moved, "in its new place while held");
    assert!(drawn(cx, "layout-insertion"), "a line marks where it lands");
    assert!(
        bounds(cx, "sel-delete").left() < bounds(cx, "sel-open").left(),
        "the real bar made room"
    );
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
    assert!(!drawn(cx, "layout-insertion"));
    assert_eq!(actions(cx), moved);
    assert!(told(cx, &crate::layout::moved_text(Item::Delete, 3, 8)));
}

/// With nothing selected, the pane doesn't draw the selection's buttons nor the split view's:
/// the editor's bar draws them all the same, in their places, each read with the state it shows
/// in, and they drag into place like the rest. No list of their own is left under the bar.
#[gpui::test]
fn every_pane_bar_button_is_on_the_editors_bar(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    edit(cx);
    assert!(!drawn(cx, "layout-unshown"));
    let bar = bounds(cx, "layout-pane-bar");
    for piece in [
        "layout-piece-cut",
        "layout-piece-open",
        "layout-piece-sync",
        "layout-piece-new_folder",
        "layout-piece-sort",
    ] {
        assert!(
            bar.contains(&bounds(cx, piece).center()),
            "{piece} is on it"
        );
    }
    assert!(
        bounds(cx, "layout-piece-new_folder").left() < bounds(cx, "layout-piece-cut").left(),
        "in the order arranged"
    );
    screen::connect(cx);
    settle(cx);
    let cut = read_as("sel.cut", "layout.tag_selection");
    assert!(
        screen::Screen::read(cx)
            .with_role("Button")
            .any(|n| n.label() == cut),
        "read with the state it shows in"
    );
    drag(cx, "layout-piece-cut", "layout-piece-new_folder");
    assert_eq!(actions(cx)[..3], ["paste", "cut", "new_folder"]);
}

/// The dock offers the tabs' three places as pictures, with the tabs in the sidebar too (#388):
/// the title bar takes them from the sidebar at once, their own row takes them back, and the
/// sidebar again, from the mouse or the keyboard; screen readers hear where they went.
#[gpui::test]
fn the_tab_strip_goes_to_the_title_bar_and_back(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    edit(cx);
    assert_eq!(current(cx).tab_layout, TabLayout::Vertical);
    click(cx, "layout-strip-title");
    assert_eq!(
        current(cx).tab_layout,
        TabLayout::Horizontal,
        "moved on top"
    );
    assert_eq!(current(cx).tab_strip_place, TabStripPlace::TitleBar);
    assert!(
        drawn(cx, "title-drag"),
        "the window has the tabs in its title bar"
    );
    let tabs = t!("sidebar.tabs").into_owned();
    let said =
        |place: &str| t!("layout.moved", name = tabs.clone(), position = t!(place)).into_owned();
    assert!(told(cx, &said("layout.place_title_bar")));

    tab_to(cx, &t!("layout.place_own_row"));
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(current(cx).tab_strip_place, TabStripPlace::OwnRow);
    assert!(told(cx, &said("layout.place_own_row")));
    click(cx, "layout-done");
    // The panes' title row is "title-row" too; only the window's own (tabs in the title bar)
    // has the drag area.
    assert!(!drawn(cx, "title-drag"), "the tabs stay in their own row");
    assert!(drawn(cx, "tab-strip"));

    // And back to the sidebar, without leaving the editor for the sidebar's own button.
    edit(cx);
    click(cx, "layout-tabs-side");
    assert_eq!(current(cx).tab_layout, TabLayout::Vertical);
    assert!(told(cx, &said("settings.tabs_side")));
    click(cx, "layout-done");
    assert!(!drawn(cx, "tab-strip"), "the tabs are in the sidebar");
}

/// Dragged to the bin, a button or a section is hidden: the window stops drawing it, but in
/// the editor it keeps its place, faded; a click there shows it again. The tabs can't be hidden:
/// let go on the bin, they stay and it says why. Back can (#948). Done keeps what is still
/// hidden, and once closed the faded places are gone.
#[gpui::test]
fn the_bin_hides_and_a_click_shows(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    edit(cx);
    drag(cx, "layout-piece-sort", "layout-tray");
    assert_eq!(current(cx).pane_bar_hidden, ["sort"]);
    assert!(drawn(cx, "layout-piece-sort"), "kept in its place");
    assert!(told(cx, &crate::layout::hidden_text(Item::Sort, true)));
    drag(cx, "layout-piece-network", "layout-tray");
    assert_eq!(current(cx).hidden_sections, [SidebarSection::Network]);
    assert!(!drawn(cx, "network-header"));
    assert!(drawn(cx, "hidden-section-network"), "faded where it was");
    assert!(over(cx, "layout-piece-network", "hidden-section-network"));

    let refused = t!("layout.cant_hide", name = t!("sidebar.tabs")).into_owned();
    let at = hold(cx, "layout-piece-tabs", "layout-tray");
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
    assert_eq!(
        current(cx).hidden_sections,
        [SidebarSection::Network],
        "the tabs stay"
    );
    assert!(told(cx, &refused));
    drag(cx, "layout-piece-back", "layout-tray");
    assert_eq!(current(cx).nav_hidden, ["back"]);
    click(cx, "layout-piece-back");
    assert!(current(cx).nav_hidden.is_empty());

    click(cx, "layout-piece-sort");
    assert!(current(cx).pane_bar_hidden.is_empty());
    assert!(told(cx, &crate::layout::hidden_text(Item::Sort, false)));
    click(cx, "layout-done");
    assert_eq!(current(cx).hidden_sections, [SidebarSection::Network]);
    assert!(!drawn(cx, "hidden-section-network"));
}

/// A button dragged from the bar down to the bin passes the end of the file list: the list
/// stays where it is, unlike under a dragged file.
#[gpui::test]
fn a_dragged_button_does_not_scroll_the_files_under_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let files = (0..80).map(|i| file(&format!("f{i:02}.txt"), 1)).collect();
    fs.insert_dir(HERE, files);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), HERE);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(HERE));
    cx.simulate_resize(size(px(1600.), px(900.)));
    change(cx, |st| st.layout_tip_seen = true);
    edit(cx);
    let first = bounds(cx, "row-0");
    let tray = bounds(cx, "layout-tray");

    hold(cx, "layout-piece-sort", "row-0");
    let mut at = first.center();
    while at.y < tray.top() {
        at.y += px(6.);
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(20));
        cx.run_until_parked();
    }
    assert!(cx.update(|_, cx| cx.has_active_drag()), "still dragged");
    settle(cx);
    assert!(drawn(cx, "row-0"));
    assert_eq!(bounds(cx, "row-0").top(), first.top());
}

/// From the command palette's entry, without the mouse: Shift+Alt moves Back among the
/// buttons beside it and, past the end, on to the pane bar, alone; Tab goes on to Forward,
/// Delete on Refresh hides it (it stays where it is, faded), Enter shows it again; a screen
/// reader hears each, the keyboard staying where the item is. Esc puts it all back.
#[gpui::test]
fn the_editor_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    assert!(
        crate::commands::find("edit_layout").is_some(),
        "in the palette"
    );
    cx.dispatch_action(EditLayout);
    settle(cx);
    assert!(drawn(cx, "layout-editor"));
    let back = t!("layout.back").into_owned();
    let refresh = t!("layout.refresh").into_owned();
    assert_eq!(focused(cx), Some(back.clone()), "on the first item");
    let place =
        |cx: &mut VisualTestContext, item| crate::layout::nav_item_place(item, &current(cx));

    cx.simulate_keystrokes("alt-shift-end");
    settle(cx);
    assert_eq!(
        crate::layout::nav_order(NavPlace::SidebarTop, &current(cx)).last(),
        Some(&Item::Back)
    );
    cx.simulate_keystrokes("alt-shift-right");
    settle(cx);
    assert_eq!(place(cx, Item::Back), NavPlace::PaneBar);
    assert_eq!(place(cx, Item::Forward), NavPlace::SidebarTop, "alone");
    let moved = t!(
        "layout.moved",
        name = &back,
        position = t!("layout.place_pane_bar")
    )
    .into_owned();
    assert!(told(cx, &moved));
    assert_eq!(focused(cx), Some(back), "the keyboard stays on it");
    assert!(drawn(cx, "pane-nav"), "the real bar has it");
    assert!(over(cx, "layout-piece-back", "back"));

    tab_to(cx, &refresh);
    cx.simulate_keystrokes("delete");
    settle(cx);
    assert_eq!(current(cx).nav_hidden, ["refresh"]);
    assert!(told(cx, &crate::layout::hidden_text(Item::Refresh, true)));
    let hidden_refresh = t!(
        "layout.moved",
        name = refresh.clone(),
        position = t!("layout.hidden_tag")
    )
    .into_owned();
    assert_eq!(focused(cx), Some(hidden_refresh), "still on it, hidden");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(current(cx).nav_hidden.is_empty());
    assert!(told(cx, &crate::layout::hidden_text(Item::Refresh, false)));
    assert_eq!(focused(cx), Some(refresh));

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!drawn(cx, "layout-editor"));
    assert_eq!(place(cx, Item::Back), NavPlace::SidebarTop);
    assert!(!drawn(cx, "pane-nav"));
}

/// #1690: wherever the editor opens, the keyboard is on something it shows, at once and all the way
/// round: over Home, which has no pane bar to arrange and closes by the sidebar's Back, and with
/// the sidebar collapsed, which has neither Back nor headings. It used to start on Back, drawn or
/// not, and then nothing was read and no ring showed.
#[gpui::test]
fn the_keyboard_is_always_on_something_the_editor_shows(cx: &mut TestAppContext) {
    /// What is read as focused, which is an item or a button of the editor: the editor itself, a
    /// group, says nothing of where the keyboard is.
    fn on(cx: &mut VisualTestContext, when: &str) -> String {
        screen::connect(cx);
        let screen = screen::Screen::read(cx);
        let at = screen.focused().expect("something has the keyboard");
        assert_ne!(at.role(), "Group", "{when}: on no item: {}", at.label());
        at.label().to_owned()
    }
    let (_ws, _view, cx) = open(cx);
    let walk = |cx: &mut VisualTestContext, place: &str| {
        cx.dispatch_action(EditLayout);
        settle(cx);
        assert!(drawn(cx, "layout-editor"), "{place}");
        let mut walked = vec![on(cx, place)];
        loop {
            cx.simulate_keystrokes("tab");
            settle(cx);
            let at = on(cx, &format!("{place}, after {walked:?}"));
            if at == walked[0] {
                break;
            }
            walked.push(at);
            assert!(walked.len() < 60, "{place}: never round: {walked:?}");
        }
        cx.simulate_keystrokes("escape");
        settle(cx);
        walked
    };
    let sidebar = t!("sidebar.network").into_owned();
    let bar = t!("layout.split").into_owned();
    let buttons = [t!("confirm.cancel"), t!("layout.done")].map(Cow::into_owned);
    let has = |walked: &[String], name: &str| walked.iter().any(|w| w == name);

    let walked = walk(cx, "a folder");
    assert!(has(&walked, &sidebar) && has(&walked, &bar), "{walked:?}");

    change(cx, |st| st.sidebar_collapsed = true);
    let walked = walk(cx, "the sidebar collapsed");
    assert!(!has(&walked, &sidebar) && has(&walked, &bar), "{walked:?}");
    assert!(buttons.iter().all(|b| has(&walked, b)), "{walked:?}");
    change(cx, |st| st.sidebar_collapsed = false);

    open_home(cx, true);
    settle(cx);
    let walked = walk(cx, "Home");
    assert_eq!(walked[0], t!("layout.back"), "Back, as over a folder");
    assert!(has(&walked, &sidebar) && !has(&walked, &bar), "{walked:?}");
    assert!(buttons.iter().all(|b| has(&walked, b)), "{walked:?}");
}

/// The arrows go from one to the next as Tab does, Home and End to the first and the last (#1690).
#[gpui::test]
fn the_arrows_walk_the_editor_too(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    cx.dispatch_action(EditLayout);
    settle(cx);
    for (keys, name) in [
        ("right", "layout.forward"),
        ("down", "layout.refresh"),
        ("left", "layout.forward"),
        ("up", "layout.back"),
        ("end", "layout.done"),
        ("home", "layout.back"),
    ] {
        cx.simulate_keystrokes(keys);
        settle(cx);
        assert_eq!(focused(cx), Some(t!(name).into_owned()), "{keys}");
    }
    assert!(
        crate::layout::is_all_builtin(&current(cx)),
        "the arrows alone move nothing"
    );
}

/// Closed, the editor gives the keyboard back to where it was: the sidebar, or the pane row's
/// button, not always the list (#1690).
#[gpui::test]
fn the_keyboard_goes_back_where_it_was(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    for area in ["sidebar", "toolbar"] {
        for _ in 0..6 {
            if sidebar_keys::keyboard_region(cx) == area {
                break;
            }
            cx.simulate_keystrokes("f6");
            settle(cx);
        }
        let before = sidebar_keys::keyboard_stop(cx);
        assert!(before.starts_with(area), "{before}");
        cx.dispatch_action(EditLayout);
        settle(cx);
        assert!(drawn(cx, "layout-editor"));
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert_eq!(sidebar_keys::keyboard_stop(cx), before);
    }
}

/// The preview shows the editor's bar as the pane draws it in one state: with files selected,
/// the selection's buttons and not Paste or New folder; back to every button.
#[gpui::test]
fn the_preview_shows_the_bar_of_one_state(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    edit(cx);
    assert!(drawn(cx, "layout-piece-paste") && drawn(cx, "layout-piece-cut"));
    click(cx, "layout-scene-selected");
    assert!(drawn(cx, "layout-piece-cut") && !drawn(cx, "layout-piece-paste"));
    assert!(!drawn(cx, "layout-piece-sync"));
    click(cx, "layout-scene-all");
    assert!(drawn(cx, "layout-piece-paste") && drawn(cx, "layout-piece-sync"));
}

/// With the tabs on top and every section hidden, the sidebar has nothing to show: its column
/// goes, the panes take the window's width, its top row's buttons go to the pane bar and the
/// title row starts with the mark and Settings. While the layout editor is open the column comes
/// back with the hidden sections faded, so one can be shown again; shown, the column stays.
#[gpui::test]
fn an_empty_sidebar_goes_and_comes_back_to_edit(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    change(cx, |st| {
        st.tab_layout = TabLayout::Horizontal;
        for section in [
            SidebarSection::Home,
            SidebarSection::Favorites,
            SidebarSection::RecycleBin,
            SidebarSection::Shelf,
            SidebarSection::ThisPc,
            SidebarSection::Network,
        ] {
            st.set_hidden(section, true);
        }
    });
    assert!(!drawn(cx, "sidebar-column"), "nothing to show");
    assert!(drawn(cx, "window-lead") && drawn(cx, "title-settings"));
    assert!(drawn(cx, "pane-nav"), "Back and Forward in the pane bar");
    let nav = bounds(cx, "pane-nav");
    assert!(nav.left() < px(60.), "the panes take the width: {nav:?}");

    click(cx, "edit-layout");
    assert!(drawn(cx, "sidebar-column"), "back while editing");
    assert!(drawn(cx, "hidden-section-network"));
    click(cx, "layout-piece-network");
    assert!(
        current(cx)
            .hidden_sections
            .iter()
            .all(|s| *s != SidebarSection::Network)
    );
    click(cx, "layout-done");
    assert!(drawn(cx, "sidebar-column") && drawn(cx, "network-header"));
    assert!(!drawn(cx, "window-lead"));
}

/// A split tab shows both panes while the editor is open: it arranges the active one's bar,
/// and draws the same bar over the other's, following.
#[gpui::test]
fn a_split_tab_shows_both_panes_while_editing(cx: &mut TestAppContext) {
    let (ws, view, cx) = open(cx);
    view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    settle(cx);
    assert_eq!(ws.update(cx, |ws, _| ws.pane_views().len()), 2);
    edit(cx);
    assert!(drawn(cx, "pane-gutter"), "both panes");
    let bar = bounds(cx, "layout-pane-bar");
    let other = bounds(cx, "layout-pane-bar-other");
    let gutter = bounds(cx, "pane-gutter").center().x;
    assert!(
        (bar.right() <= gutter) != (other.right() <= gutter),
        "one on each side: {bar:?} {other:?} {gutter:?}"
    );
    drag(cx, "layout-piece-sort", "layout-tray");
    assert_eq!(current(cx).pane_bar_hidden, ["sort"], "for both");
    click(cx, "layout-done");
    assert_eq!(ws.update(cx, |ws, _| ws.pane_views().len()), 2);
}

/// The first time the editor opens, a tip says how it works, recorded as shown at once; closed,
/// the editor stays open, and it doesn't show again (Esc doesn't bring it back).
#[gpui::test]
fn the_tip_shows_the_first_time_only(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    change(cx, |st| st.layout_tip_seen = false);
    edit(cx);
    assert!(drawn(cx, "layout-tip") && drawn(cx, "layout-dock"));
    assert!(
        !drawn(cx, "layout-hint"),
        "the tip stands in for the plain hint"
    );
    assert!(current(cx).layout_tip_seen, "recorded as shown");
    click(cx, "layout-tip-close");
    assert!(!drawn(cx, "layout-tip") && drawn(cx, "layout-editor"));
    assert!(drawn(cx, "layout-hint"), "the plain hint stays");
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(current(cx).layout_tip_seen);
    edit(cx);
    assert!(!drawn(cx, "layout-tip") && drawn(cx, "layout-hint"));
}

/// The dock lies under the window's content, which it pushes up: it covers neither the file
/// list nor its status row, and it holds what the bar doesn't draw now and the tray. The
/// content the editor doesn't arrange is dimmed down to the dock, the regions carry their
/// names, and the pen's tooltip doesn't stay up through the mode. In a narrow, short window the
/// dock stays inside the window.
#[gpui::test]
fn the_dock_pushes_the_content_up_and_the_rest_is_dimmed(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    // The pointer rests on the pen, as when it is clicked: its tooltip may show.
    let pen = bounds(cx, "edit-layout").center();
    cx.simulate_mouse_move(pen, None, Modifiers::none());
    settle(cx);
    edit(cx);
    assert!(!drawn(cx, "tooltip-card"), "no tooltip while editing");
    let dock = bounds(cx, "layout-dock");
    assert!(
        bounds(cx, "status-row").bottom() <= dock.top() + px(0.5),
        "the status row is above the dock"
    );
    for part in ["layout-scene-all", "layout-tray", "layout-reset"] {
        assert!(
            dock.contains(&bounds(cx, part).center()),
            "{part} is in the dock"
        );
    }
    assert!(drawn(cx, "layout-scrim"), "the file list is dimmed");
    assert!(
        drawn(cx, "layout-edge"),
        "the window says it is being edited"
    );
    assert!(bounds(cx, "layout-scrim").bottom() <= dock.top() + px(0.5));
    for region in [
        "layout-region-sidebar",
        "layout-region-actions",
        "layout-region-nav",
        "layout-pane-bar",
    ] {
        assert!(drawn(cx, region), "{region} is outlined");
    }

    cx.simulate_resize(size(px(720.), px(480.)));
    settle(cx);
    let dock = bounds(cx, "layout-dock");
    let window = cx.update(|window, _| window.viewport_size());
    assert!(dock.right() <= window.width + px(0.5) && dock.bottom() <= window.height + px(0.5));
    assert!(
        dock.contains(&bounds(cx, "layout-done").center()),
        "Done stays reachable"
    );
}

/// The regions' and places' names never overlap one another and stay in the window, with the
/// tabs at the side or on top and in a short window; the sidebar's outline reaches its rows
/// under the last heading and stays in the window.
#[gpui::test]
fn the_region_names_stay_apart_and_in_the_window(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx);
    let tags = [
        "layout-region-nav-tag",
        "layout-region-nav-pane-tag",
        "layout-region-sidebar-tag",
        "layout-region-foot-tag",
        "layout-region-pane-bar-tag",
        "layout-place-pane-bar-tag",
        "layout-place-sidebar-top-tag",
    ];
    let check = |cx: &mut VisualTestContext, case: &str| {
        let window = cx.update(|window, _| window.viewport_size());
        let shown: Vec<(&str, Bounds<Pixels>)> = tags
            .iter()
            .filter_map(|tag| cx.debug_bounds(tag).map(|at| (*tag, at)))
            .collect();
        assert!(shown.len() >= 3, "{case}: the regions are named");
        for (ix, (name, one)) in shown.iter().enumerate() {
            assert!(
                one.top() >= px(-0.5) && one.bottom() <= window.height + px(0.5),
                "{case}: {name} is in the window: {one:?}"
            );
            for (other_name, other) in &shown[ix + 1..] {
                assert!(
                    !one.intersects(other),
                    "{case}: {name} {one:?} overlaps {other_name} {other:?}"
                );
            }
        }
        // #2881: none lies over the icon of Settings, in the sidebar's bottom row.
        let settings = bounds(cx, "open-settings");
        let side = crate::theme::icon();
        let icon = Bounds::centered_at(settings.center(), size(side, side));
        for (name, tag) in &shown {
            assert!(
                !tag.intersects(&icon),
                "{case}: {name} {tag:?} covers Settings {icon:?}"
            );
        }
        let sidebar = bounds(cx, "layout-region-sidebar");
        assert!(
            sidebar.bottom() <= window.height,
            "{case}: the sidebar's outline is in"
        );
        let rows = bounds(cx, "sidebar-places-frame");
        assert!(
            sidebar.bottom() + px(0.5) >= rows.bottom().min(window.height - px(1.)),
            "{case}: the sidebar's outline reaches its rows"
        );
    };
    edit(cx);
    check(cx, "tabs at the side");
    click(cx, "layout-done");
    change(cx, |st| st.tab_layout = TabLayout::Horizontal);
    edit(cx);
    check(cx, "tabs on top");
    cx.simulate_resize(size(px(720.), px(480.)));
    settle(cx);
    check(cx, "short window");
}
