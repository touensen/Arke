// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the favorites at the top of the sidebar (`workspace/sidebar.rs`): a tile dragged
//! like an app icon (lifted under the pointer, an empty slot the others slide around, settling
//! back when dropped), removal by dragging one out of the sidebar (with Undo), long names kept on
//! their tiles, names of their own (#259), and where the Recycle Bin goes
//! when it leaves the sidebar (#31).

use gpui::{Bounds, Modifiers, MouseButton, Pixels, Point, point, px};

use super::*;
use crate::settings::{Settings, SettingsStore};

/// Too long for a tile.
pub(super) const LONG: &str = "Quarterly reports for the board";

pub(super) fn p(name: &str) -> PathBuf {
    PathBuf::from(r"C:\w").join(name)
}

pub(super) fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

pub(super) fn current(cx: &mut VisualTestContext) -> Settings {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.clone())
}

pub(super) fn refresh(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

pub(super) fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    let id: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(id).is_some()
}

/// A window on `C:\w`, whose folders `a` to `d` and [`LONG`] can be favorites, and the shell that
/// would run any file operation.
pub(super) fn window_and_shell(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let names = ["a", "b", "c", "d", LONG];
    fs.insert_dir(r"C:\w", names.iter().map(|n| dir(n)).collect());
    for name in names {
        fs.insert_dir(p(name), Vec::new());
    }
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    refresh(cx);
    (ws, shell, cx)
}

/// A window on `C:\w`, whose folders `a` to `d` and [`LONG`] can be favorites.
pub(super) fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let (ws, _, cx) = window_and_shell(cx);
    (ws, cx)
}

/// Over the file list, outside the sidebar: its blank space below the folders, where nothing
/// takes a favorite.
fn over_the_content() -> Point<Pixels> {
    point(px(700.), px(600.))
}

pub(super) fn click(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
}

/// Drags what was picked up out over the content and lets go there: it shows it would be removed
/// first.
fn drop_outside(cx: &mut VisualTestContext) {
    assert!(
        !drawn(cx, "pin-remove-cue"),
        "over the sidebar: nothing yet"
    );
    let out = over_the_content();
    cx.simulate_mouse_move(out, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert!(drawn(cx, "pin-remove-cue"), "outside: it shows it would go");
    cx.simulate_mouse_up(out, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
}

pub(super) fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let id: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// The tiles show a favorite dragged from the list can go up there: the "Move to the tiles" slot
/// where it fits beside the last tiles, else their wash.
fn invited(cx: &mut VisualTestContext) -> bool {
    drawn(cx, "tile-add-favorite") || drawn(cx, "tiles-invite")
}

fn near(a: Pixels, b: Pixels) -> bool {
    (a - b).abs() <= px(1.)
}

/// Takes hold of the tile drawn at `cell` and starts dragging it: a first move starts the drag
/// (6, 4 from the center, where the tile is held), a second one has every tile report where it is.
pub(super) fn pick_up(cx: &mut VisualTestContext, cell: Bounds<Pixels>) {
    cx.simulate_mouse_down(cell.center(), MouseButton::Left, Modifiers::none());
    for nudge in [6., 8.] {
        cx.simulate_mouse_move(
            cell.center() + point(px(nudge), px(4.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        refresh(cx);
    }
    cx.update(|_, cx| assert!(cx.has_active_drag()));
}

/// Rests the mouse at `at` long enough for gpui to show the tooltip there.
fn hover_for_tooltip(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    refresh(cx);
}

/// Picks "Rename" in a favorite's menu, opened with a right click on what is drawn as `selector`
/// (its tile or list row).
fn rename_from_menu(cx: &mut VisualTestContext, selector: &str) {
    side_menus::right_click(cx, selector);
    side_menus::pick(cx, &t!("menu.rename"));
    refresh(cx);
}

/// Starts renaming the favorite at `path`, drawn as `selector`, from its menu, types `name` and
/// presses Enter.
fn rename(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    path: &Path,
    selector: &str,
    name: &str,
) {
    rename_from_menu(cx, selector);
    let input = ws
        .update(cx, |ws, cx| ws.sidebar().read(cx).favorite_rename_box(path))
        .expect("the box is open");
    input.update(cx, |input, cx| input.set_text(name.to_owned(), cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    refresh(cx);
}

/// Drags `name` from the file list to `to`, rests there and lets go. Returns whether the sidebar
/// showed it would go in the favorites.
pub(super) fn drag_to(cx: &mut VisualTestContext, name: &str, to: Point<Pixels>) -> bool {
    let at = bounds(cx, &format!("name:{name}")).center();
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    let near = to + point(px(1.), px(0.));
    for over in [at + point(px(30.), px(4.)), near, to] {
        cx.simulate_mouse_move(over, Some(MouseButton::Left), Modifiers::none());
        refresh(cx);
    }
    cx.update(|_, cx| assert!(cx.has_active_drag(), "{name} is dragged"));
    let adds = cx.update(|window, cx| {
        crate::explorer::hovered_at(window.mouse_position(), cx).is_some_and(|p| {
            p.decision.label == Some(crate::explorer::drop_policy::Label::AddFavorite)
        })
    });
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    adds
}

/// #1444: a program or a shortcut dragged to the edge of a favorite's row goes in the list there,
/// and runs from its row; let go on the tiles it goes to the end of the list, never beside a
/// tile. Another file still goes into the folder, at the row's edge too.
#[gpui::test]
fn a_program_is_dragged_into_the_favorites(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![
            dir("a"),
            dir("b"),
            dir("c"),
            file("notes.txt", 1),
            file("paint.lnk", 1),
            file("tool.exe", 1),
        ],
    );
    for name in ["a", "b", "c"] {
        fs.insert_dir(p(name), Vec::new());
    }
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("b"), p("c")];
    });
    refresh(cx);

    let row = bounds(cx, "pin-row-1");
    let top = point(row.center().x, row.top() + px(2.));
    assert!(drag_to(cx, "tool.exe", top), "between b and c");
    let now = current(cx);
    assert_eq!(now.pinned, [p("b"), p("tool.exe"), p("c")]);
    assert_eq!(now.favorite_files, [p("tool.exe")]);
    let row = bounds(cx, "pin-row-1").center();
    click(cx, row);
    wait_shell_in(cx, "the program", || !shell.opened.lock().is_empty());
    assert_eq!(*shell.opened.lock(), [p("tool.exe")]);

    // A tile's edge is part of it, so nothing says it would go in beside it.
    let tile = bounds(cx, "tile-slot-0");
    let edge = point(tile.left() + px(2.), tile.center().y);
    assert!(!drag_to(cx, "paint.lnk", edge), "into the tile's folder");
    let grid = bounds(cx, "pin-tiles");
    let after = point(grid.right() - px(4.), tile.center().y);
    assert!(drag_to(cx, "paint.lnk", after), "beside the tiles");
    let now = current(cx);
    assert_eq!(now.favorites, Some(vec![p("a")]));
    assert_eq!(now.pinned, [p("b"), p("tool.exe"), p("c"), p("paint.lnk")]);
    // A shortcut is called as in the list, without its extension.
    assert!(cx.debug_bounds("sidebar paint").is_some());
    assert!(cx.debug_bounds("sidebar tool.exe").is_some());

    let row = bounds(cx, "pin-row-0");
    let top = point(row.center().x, row.top() + px(2.));
    assert!(!drag_to(cx, "notes.txt", top), "into b");
    assert_eq!(current(cx).pinned, now.pinned);
}

/// Like an app dragged off the macOS Dock: a tile dragged out of the sidebar and let go there
/// leaves the favorites (its name with it), and nothing else happens to the folder. The toast's
/// Undo puts it back in its slot, name and all.
#[gpui::test]
fn a_tile_dropped_outside_the_sidebar_is_removed_until_undone(cx: &mut TestAppContext) {
    let (_ws, shell, cx) = window_and_shell(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b"), p("c"), p("d")]);
        st.favorite_names
            .insert(crate::place_names::key(&p("b")), "Bee".to_owned());
    });
    refresh(cx);
    let at = bounds(cx, "tile-slot-1");
    pick_up(cx, at);
    drop_outside(cx);
    let settings = current(cx);
    assert_eq!(settings.favorites, Some(vec![p("a"), p("c"), p("d")]));
    assert!(settings.favorite_names.is_empty());
    assert!(
        shell.ops().is_empty(),
        "nothing moved or copied into the list's folder"
    );
    assert!(drawn(cx, "toast-notice-action-0"), "a toast says so");

    let at = bounds(cx, "toast-notice-action-0").center();

    click(cx, at);
    let settings = current(cx);
    assert_eq!(
        settings.favorites,
        Some(vec![p("a"), p("b"), p("c"), p("d")]),
        "back in its slot"
    );
    assert_eq!(settings.favorite_name(&p("b")), Some("Bee"));
    assert!(!drawn(cx, "toast-notice-action-0"));
}

/// The same for an entry of the Favorites list.
#[gpui::test]
fn a_list_entry_dropped_outside_the_sidebar_is_removed_until_undone(cx: &mut TestAppContext) {
    let (_ws, shell, cx) = window_and_shell(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("c"), p("d")];
    });
    refresh(cx);
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        row.center() + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    cx.update(|_, cx| assert!(cx.has_active_drag()));
    drop_outside(cx);
    assert_eq!(current(cx).pinned, vec![p("d")]);
    assert!(shell.ops().is_empty(), "nothing moved or copied");
    let at = bounds(cx, "toast-notice-action-0").center();
    click(cx, at);
    assert_eq!(
        current(cx).pinned,
        vec![p("c"), p("d")],
        "back in its place"
    );
}

/// "Remove from favorites" in a tile's menu offers Undo too, as a drag off the sidebar does: a
/// favorite removed by mistake comes back in its slot (#1081).
#[gpui::test]
fn removing_a_favorite_from_its_menu_can_be_undone(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b"), p("c")]));
    refresh(cx);
    side_menus::right_click(cx, "tile-slot-1");
    side_menus::pick(cx, &t!("sidebar.remove_favorite"));
    refresh(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("c")]));
    let at = bounds(cx, "toast-notice-action-0").center();
    click(cx, at);
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("a"), p("b"), p("c")]),
        "back in its slot"
    );
}

/// Undo puts a favorite back exactly as it was, removed from its own menu in the sidebar: a file
/// is still a file, the place in the list or on the tiles is the old one, and tiles that were
/// Windows' default folders are still those, not a list of their own.
#[gpui::test]
fn a_favorite_undone_from_the_sidebar_is_as_it_was(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "places", |v| !v.places.is_empty());
    let cases = [
        (
            "a file in the list",
            Some(vec![p("a")]),
            vec![p("d"), p("f.txt"), p("c")],
            "pin-row-1",
        ),
        (
            "a folder in the list, under the default tiles",
            None,
            vec![p("c"), p("d")],
            "pin-row-0",
        ),
        ("a default tile", None, Vec::new(), "tile-slot-0"),
    ];
    for (what, tiles, list, selector) in cases {
        change(cx, move |st| {
            st.favorites = tiles;
            st.favorite_files = list.iter().filter(|f| **f == p("f.txt")).cloned().collect();
            st.pinned = list;
        });
        refresh(cx);
        let before = current(cx);
        side_menus::right_click(cx, selector);
        side_menus::pick(cx, &t!("sidebar.remove_favorite"));
        refresh(cx);
        let gone = current(cx);
        assert!(
            gone.pinned != before.pinned || gone.favorites != before.favorites,
            "{what} went"
        );
        let at = bounds(cx, "toast-notice-action-0").center();
        click(cx, at);
        let now = current(cx);
        assert_eq!(now.favorite_files, before.favorite_files, "{what}");
        assert_eq!(now.pinned, before.pinned, "{what}");
        assert_eq!(now.favorites, before.favorites, "{what}");
    }
}

/// "Remove from favorites" in the file list's menu offers the same Undo: a folder comes back in
/// its slot with its name, and a file is still opened as a file.
#[gpui::test]
fn removing_a_favorite_from_the_file_list_can_be_undone(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a"), dir("b"), file("f.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("f.txt"), p("d")];
        st.favorite_files = vec![p("f.txt")];
        st.favorite_names
            .insert(crate::place_names::key(&p("a")), "Work".into());
    });
    let before = current(cx);
    for (row, removed) in [(0, p("a")), (2, p("f.txt"))] {
        right_click(&view, cx, Some(row));
        run_command(&view, cx, MenuCommand::TogglePin);
        refresh(cx);
        assert!(!current(cx).is_pinned(&removed, &[]), "{removed:?} went");
        assert!(drawn(cx, "toast-notice-action-0"), "Undo for {removed:?}");
        let at = bounds(cx, "toast-notice-action-0").center();
        click(cx, at);
        let now = current(cx);
        assert_eq!(now.favorites, before.favorites);
        assert_eq!(now.pinned, before.pinned);
        assert_eq!(now.favorite_names, before.favorite_names);
        assert_eq!(now.favorite_files, before.favorite_files);
    }
}

/// The Favorites heading's "Add back default folders ›" lists Windows' own folders that aren't
/// favorites any more, where Windows has them, and adds one back; with all of them favorites the
/// row isn't there (#1081).
#[gpui::test]
fn a_default_folder_taken_off_comes_back_from_the_heading(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let desktop = PathBuf::from(r"C:\home\Desktop");
    let add_back = t!("sidebar.add_back_defaults").into_owned();
    // The default tiles are those folders: nothing to add back.
    side_menus::right_click(cx, "pin-list-label");
    let rows = side_menus::labels(cx).expect("the heading's menu");
    assert!(!rows.contains(&add_back), "{rows:?}");
    cx.simulate_keystrokes("escape");
    change(cx, |st| st.favorites = Some(vec![p("a")]));
    refresh(cx);
    side_menus::right_click(cx, "pin-list-label");
    side_menus::pick(cx, &add_back);
    assert_eq!(
        side_menus::labels(cx),
        Some(vec!["Desktop".to_owned()]),
        "in a submenu"
    );
    side_menus::pick(cx, "Desktop");
    refresh(cx);
    assert!(current(cx).is_pinned(&desktop, &[]), "a favorite again");
    side_menus::right_click(cx, "pin-list-label");
    let rows = side_menus::labels(cx).expect("the heading's menu");
    assert!(!rows.contains(&add_back), "nothing left to add: {rows:?}");
}

/// A favorite can be removed from its menu also with "Add to favorites" turned off in Settings,
/// which is the same entry (#2785, #2761); a folder that is none has no row for it then.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_favorite_can_be_removed_with_the_entry_turned_off(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.menu_hidden = vec!["pin".to_owned()];
    });
    refresh(cx);
    side_menus::right_click(cx, "tile-slot-0");
    side_menus::pick(cx, &t!("sidebar.remove_favorite"));
    refresh(cx);
    assert!(!current(cx).is_pinned(&p("a"), &[]), "removed");
}

/// Dragged out and back over the sidebar, a favorite stops showing it would go and stays.
#[gpui::test]
fn a_favorite_dragged_out_and_back_stays(cx: &mut TestAppContext) {
    let (_ws, shell, cx) = window_and_shell(cx);
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b"), p("c")]));
    refresh(cx);
    let first = bounds(cx, "tile-slot-0");
    pick_up(cx, first);
    cx.simulate_mouse_move(
        over_the_content(),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    assert!(drawn(cx, "pin-remove-cue"));
    // Back over its own (empty) slot.
    let back = first.center() + point(px(8.), px(4.));
    cx.simulate_mouse_move(back, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert!(!drawn(cx, "pin-remove-cue"), "back over the sidebar");
    cx.simulate_mouse_up(back, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("b"), p("c")]));
    assert!(!drawn(cx, "toast-notice-action-0"), "nothing was removed");
    assert!(shell.ops().is_empty());
}

/// With the tabs on top, a favorite let go over the tab strip is not dragged off the sidebar: the
/// strip takes no favorite, so it goes back where it was and nothing says it was removed (#548).
/// Let go over the file list, it is still removed.
#[gpui::test]
fn a_favorite_let_go_over_the_tab_strip_goes_back(cx: &mut TestAppContext) {
    let (_ws, shell, cx) = window_and_shell(cx);
    change(cx, |st| {
        st.tab_layout = crate::settings::TabLayout::Horizontal;
        st.favorites = Some(vec![p("a"), p("b"), p("c")]);
    });
    refresh(cx);
    let strip = bounds(cx, "tab-strip");
    let sidebar = bounds(cx, "tile-slot-0");
    assert!(
        strip.center().x > sidebar.right(),
        "the strip is outside the sidebar's columns"
    );
    pick_up(cx, sidebar);
    cx.simulate_mouse_move(strip.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert!(
        !drawn(cx, "pin-remove-cue"),
        "over the strip it doesn't show it would go"
    );
    cx.simulate_mouse_up(strip.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("b"), p("c")]));
    assert!(!drawn(cx, "toast-notice-action-0"), "nothing was removed");

    // Over the file list it is removed as before.
    let first = bounds(cx, "tile-slot-0");
    pick_up(cx, first);
    drop_outside(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("b"), p("c")]));
    assert!(drawn(cx, "toast-notice-action-0"), "a toast says so");
    assert!(shell.ops().is_empty());
}

/// A favorite let go on a folder of the file list stays (#16): the folder looks like it takes the
/// drop, so removing the favorite there would be a surprise. Nothing goes into the folder either.
#[gpui::test]
fn a_favorite_let_go_on_a_folder_stays(cx: &mut TestAppContext) {
    let (_ws, shell, cx) = window_and_shell(cx);
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b"), p("c")]));
    refresh(cx);
    let folder = bounds(cx, "row-3").center();
    let tile = bounds(cx, "tile-slot-1");
    pick_up(cx, tile);
    cx.simulate_mouse_move(folder, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert!(
        !drawn(cx, "pin-remove-cue"),
        "over a folder it doesn't show it would go"
    );
    cx.simulate_mouse_up(folder, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("b"), p("c")]));
    assert!(!drawn(cx, "toast-notice-action-0"), "nothing was removed");
    assert!(shell.ops().is_empty(), "nothing moved into the folder");

    // Past the folders, over the list's blank space, it is removed.
    let tile = bounds(cx, "tile-slot-1");
    pick_up(cx, tile);
    drop_outside(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("c")]));
}

/// A dragged tile is lifted under the pointer, a little bigger, held where it was taken; its slot
/// is left empty and moves with it, the other tiles sliding around it (across rows too). Let go,
/// it keeps that slot and glides in from where its lifted copy was.
#[gpui::test]
fn a_dragged_tile_leaves_a_gap_and_settles_into_it(cx: &mut TestAppContext) {
    crate::motion::force_for_test(true);
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b"), p("c"), p("d")]);
    });
    refresh(cx);
    let cells: Vec<Bounds<Pixels>> = (0..4)
        .map(|ix| bounds(cx, &format!("tile-slot-{ix}")))
        .collect();
    assert!(
        cells[3].top() > cells[0].bottom(),
        "three a row: d is on the next"
    );
    let lift = Workspace::tile_lift_for_test();

    pick_up(cx, cells[0]);
    let gap = bounds(cx, "tile-gap");
    assert!(near(gap.left(), cells[0].left()) && near(gap.top(), cells[0].top()));
    let lifted = bounds(cx, "tile-lifted");
    let ratio = f32::from(lifted.size.width) / f32::from(cells[0].size.width);
    assert!(
        (ratio - lift).abs() < 0.02,
        "the tile itself, a little bigger: {ratio}"
    );
    assert!(
        lifted.contains(&(cells[0].center() + point(px(8.), px(4.)))),
        "under the pointer"
    );

    // Over d, on the next row: a takes its slot, the gap with it, and the rest slide over.
    cx.simulate_mouse_move(
        cells[3].center(),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("b"), p("c"), p("d"), p("a")])
    );
    assert_eq!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).tiles_sliding()),
        vec![p("a"), p("b"), p("c"), p("d")],
        "every tile that moved slides, d up to the first row too"
    );
    let gap = bounds(cx, "tile-gap");
    assert!(near(gap.left(), cells[3].left()) && near(gap.top(), cells[3].top()));

    cx.simulate_mouse_up(cells[3].center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("b"), p("c"), p("d"), p("a")]),
        "the order is kept"
    );
    // Held 6, 4 right of and below its center, the lifted copy's center was that much (lifted)
    // up and left of the pointer: the tile glides in from there, from the next time it is drawn.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let (dx, dy) = ws
        .update(cx, |ws, cx| ws.sidebar().read(cx).tile_slide_from(&p("a")))
        .expect("it settles into its slot");
    assert!(
        (dx + 6. * lift).abs() < 0.5 && (dy + 4. * lift).abs() < 0.5,
        "{dx} {dy}"
    );
    refresh(cx);
    assert!(!drawn(cx, "tile-gap"));
    assert!(!drawn(cx, "tile-lifted"));
    crate::motion::force_for_test(false);
}

/// A tile being renamed shows no tooltip: the full path would cover the box.
#[gpui::test]
fn a_tile_being_renamed_has_no_tooltip(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b")]));
    refresh(cx);
    let tile = bounds(cx, "tile-slot-0");
    // Over the icon, clear of the name and its box.
    let at = point(tile.center().x, tile.top() + px(6.));
    hover_for_tooltip(cx, at);
    assert!(drawn(cx, "tooltip-card"), "the path, on hover");
    cx.simulate_mouse_move(point(px(900.), px(600.)), None, Modifiers::none());
    refresh(cx);

    rename_from_menu(cx, "tile-slot-0");
    assert!(drawn(cx, "place-rename-box"));
    hover_for_tooltip(cx, at);
    assert!(!drawn(cx, "tooltip-card"), "not over the box");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
}

/// A favorite with a name too long for its tile is still a tile (cut off, its tooltip has the
/// path): where a folder goes, the tiles or the list, is the user's. Up to 0.8 it was drawn as a
/// row (#174), which looked like the list but wasn't: dragging it to the tiles did nothing.
#[gpui::test]
fn a_long_name_stays_on_its_tile(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| st.favorites = Some(vec![p("a"), p(LONG), p("b")]));
    refresh(cx);
    for slot in ["tile-slot-0", "tile-slot-1", "tile-slot-2"] {
        assert!(drawn(cx, slot), "{slot} is a tile");
    }
    assert!(!drawn(cx, "favorite-row-1"), "not a row");
}

/// #1672: a name of the sidebar's list that is cut off has its whole name on hover, as a tile has
/// its path; a name that fits has no tooltip.
#[gpui::test]
fn a_cut_off_name_in_the_sidebar_shows_whole_on_hover(cx: &mut TestAppContext) {
    const LONG_ROW: &str = "Quarterly reports for the board of directors and its committees 2026";
    let (_ws, cx) = window(cx);
    change(cx, |st| st.pinned = vec![p(LONG_ROW), p("a")]);
    refresh(cx);
    let cut = bounds(cx, &format!("sidebar {LONG_ROW}"));
    hover_for_tooltip(cx, cut.center());
    assert!(drawn(cx, "tooltip-card"), "the whole name, on hover");
    cx.simulate_mouse_move(point(px(900.), px(600.)), None, Modifiers::none());
    refresh(cx);
    assert!(!drawn(cx, "tooltip-card"), "gone with the pointer");
    let fits = bounds(cx, "sidebar a");
    hover_for_tooltip(cx, fits.center());
    assert!(!drawn(cx, "tooltip-card"), "a name that fits has none");
}

/// #1045: F2 right after clicking a favorite renames the favorite, as File Explorer renames the
/// navigation pane's item just clicked; with a file selected in the list, F2 renames the file.
#[gpui::test]
fn f2_after_clicking_a_favorite_renames_it(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| st.favorites = Some(vec![p("a"), p("b")]));
    refresh(cx);
    let tile = cx.debug_bounds("tile-slot-0").expect("the tile");
    cx.simulate_click(tile.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    // F2 renames the favorite of the folder shown: the click has to have been followed by the
    // folder's load, until then the one shown is still the old one.
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    // As the favorite's path is made (`p`), which joins with `/` off Windows.
    let folder = p("a").to_string_lossy().into_owned();
    wait_until(cx, &view, "the favorite's folder", loaded(&folder));
    refresh(cx);
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    assert!(
        ws.update(cx, |ws, cx| ws
            .sidebar()
            .read(cx)
            .favorite_rename_box(&p("a")))
            .is_some(),
        "the favorite's name is edited"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // An item selected in the list: F2 renames it, not the favorite.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\w"), NavKind::New, cx);
    });
    wait_until(cx, &view, "the folder", loaded(r"C:\w"));
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.renaming.is_some()),
        "the file is renamed"
    );
    assert!(
        ws.update(cx, |ws, cx| ws
            .sidebar()
            .read(cx)
            .favorite_rename_box(&p("a")))
            .is_none()
    );
}

/// #259: "Rename" in a favorite's menu gives it a name of its own on its tile or row; the folder
/// keeps its name everywhere else, an empty name brings the folder's back, and removing the
/// favorite forgets it.
#[gpui::test]
fn a_favorite_is_renamed_where_it_shows(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    // A tile, then a list row.
    for (path, drawn_as) in [(p("a"), "tile-slot-0"), (p("c"), "pin-row-0")] {
        side_menus::right_click(cx, drawn_as);
        let labels = side_menus::labels(cx).expect("its menu opens");
        assert!(
            labels.contains(&t!("menu.rename").into_owned()),
            "{path:?}: {labels:?}"
        );
        assert!(
            labels.contains(&t!("sidebar.remove_favorite").into_owned()),
            "{path:?}: {labels:?}"
        );
    }

    // The box takes the tile's name, which it starts with.
    rename_from_menu(cx, "tile-slot-0");
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).favorite_rename_box(&p("a"))
        })
        .expect("the box is open");
    assert_eq!(input.read_with(cx, |i, _| i.text().to_owned()), "a");
    assert!(drawn(cx, "place-rename-box"), "in the tile");
    input.update(cx, |input, cx| input.set_text("Alpha", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    refresh(cx);
    let settings = current(cx);
    // Keyed by the folder's path key: lowercase on Windows, as written elsewhere.
    let key = if cfg!(windows) {
        r"c:\w\a".to_owned()
    } else {
        p("a").to_string_lossy().into_owned()
    };
    assert_eq!(
        settings.favorite_names.into_iter().collect::<Vec<_>>(),
        vec![(key, "Alpha".to_owned())]
    );
    assert!(
        settings.place_names.is_empty(),
        "tab titles and the path bar keep the folder's name"
    );
    assert!(drawn(cx, "tile Alpha"));
    assert!(!drawn(cx, "place-rename-box"));

    // The folder's own tab still says `a`.
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |v, cx| v.navigate(p("a"), NavKind::New, cx));
    wait_until(cx, &view, "a", loaded(&p("a").to_string_lossy()));
    assert_eq!(view.read_with(cx, |v, _| v.tab_title().to_string()), "a");

    // A list entry too.
    rename(&ws, cx, &p("c"), "pin-row-0", "Gamma");
    assert!(drawn(cx, "sidebar Gamma"));
    assert!(!drawn(cx, "sidebar c"));

    // Empty brings the folder's name back.
    rename(&ws, cx, &p("a"), "tile-slot-0", "");
    assert!(drawn(cx, "tile a"));
    assert_eq!(current(cx).favorite_names.len(), 1);

    // Taken off the favorites, it forgets its name.
    change(cx, |st| st.unpin(&p("c"), &[]));
    assert!(current(cx).favorite_names.is_empty());
}

/// #1045: a press in the sidebar's empty space, which takes no keyboard, ends a rename and keeps
/// what was typed; and the tile's icon doesn't move for the box.
#[gpui::test]
fn a_press_in_the_sidebars_empty_space_keeps_the_new_name(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| st.favorites = Some(vec![p("a")]));
    refresh(cx);
    let before = bounds(cx, "tile-slot-0");
    rename_from_menu(cx, "tile-slot-0");
    assert_eq!(bounds(cx, "tile-slot-0"), before);
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).favorite_rename_box(&p("a"))
        })
        .expect("the box is open");
    input.update(cx, |input, cx| input.set_text("Alpha", cx));
    let empty = gpui::point(before.center().x, gpui::px(700.));
    cx.simulate_click(empty, gpui::Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert!(drawn(cx, "tile Alpha") && !drawn(cx, "place-rename-box"));
}

/// Escape leaves a favorite's name as it was.
#[gpui::test]
fn escape_keeps_the_favorites_name(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| st.favorites = Some(vec![p("a")]));
    refresh(cx);
    rename_from_menu(cx, "tile-slot-0");
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).favorite_rename_box(&p("a"))
        })
        .unwrap();
    input.update(cx, |input, cx| input.set_text("Nope", cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(current(cx).favorite_names.is_empty());
    assert!(ws.update(cx, |ws, cx| {
        ws.sidebar().read(cx).favorite_rename_box(&p("a")).is_none()
    }));
    refresh(cx);
    assert!(drawn(cx, "tile a"));
}

/// #31: taking the Recycle Bin off the sidebar says where it is now.
#[gpui::test]
fn unpinning_the_recycle_bin_says_it_is_on_home(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    assert!(current(cx).recycle_pinned);
    side_menus::right_click(cx, "open-recycle");
    // A section of its own (#1026): hidden as the others are.
    side_menus::pick(cx, &t!("layout.hide_item", name = t!("recycle.title")));
    assert!(!current(cx).recycle_pinned);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_eq!(
        view.read_with(cx, |v, _| v.notice.text.clone()),
        Some(t!("sidebar.recycle_on_home").into_owned())
    );
}

/// A pinned list entry dragged up over the tiles becomes a tile on the way, its cell left empty
/// under the pointer as a dragged tile's, and let go it stays there.
#[gpui::test]
fn a_list_entry_dragged_over_the_tiles_becomes_one(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    let row = bounds(cx, "pin-row-0");
    let first = bounds(cx, "tile-slot-0");
    cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        row.center() + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    let over = first.center() + point(px(2.), px(2.));
    cx.simulate_mouse_move(over, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("c"), p("a"), p("b")]));
    assert!(current(cx).pinned.is_empty(), "out of the list");
    assert!(
        drawn(cx, "tile-gap"),
        "its cell is the gap under the pointer"
    );
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("c"), p("a"), p("b")]),
        "stays where it was let go"
    );
}

/// Dragging a pinned list entry, the tiles show from the start that it can go up there: the
/// "Add to favorites" slot and its wash, before the pointer gets to them.
#[gpui::test]
fn the_tiles_invite_a_list_entry_being_dragged(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    assert!(!drawn(cx, "tile-add-favorite"));
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        row.center() + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    assert!(invited(cx), "shown while it is still over the list");
    cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert!(!invited(cx), "gone with the drag");
}

/// A tile dragged down: the list shows a block where it can go; over a list row it becomes a list
/// entry at once (its row the gap, no insertion line), and back over the tiles a tile again, the
/// tiles inviting it once more whenever it is a list entry.
#[gpui::test]
fn a_favorite_takes_the_shape_of_where_it_is(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b"), p("c")]);
        st.pinned = vec![p("d")];
    });
    refresh(cx);
    let first = bounds(cx, "tile-slot-0");
    pick_up(cx, first);
    assert!(drawn(cx, "pin-list-drop"), "the list shows it can go there");
    assert!(
        !drawn(cx, "tile-add-favorite"),
        "a tile needs no invitation to the tiles"
    );

    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_move(row.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(current(cx).pinned, vec![p("a"), p("d")], "a list entry now");
    assert_eq!(current(cx).favorites, Some(vec![p("b"), p("c")]));
    assert!(drawn(cx, "pin-row-gap"), "its row is the gap");
    assert!(!drawn(cx, "pin-insertion-mark"), "no line");
    assert!(!drawn(cx, "pin-list-drop"), "the block made way for it");
    assert!(
        !drawn(cx, "tile-add-favorite"),
        "the tiles it left just close its gap"
    );

    let tile = bounds(cx, "tile-slot-0");
    cx.simulate_mouse_move(tile.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("b"), p("c")]));
    assert_eq!(current(cx).pinned, vec![p("d")]);
    assert!(!drawn(cx, "tile-add-favorite"));
    assert!(drawn(cx, "pin-list-drop"), "and the list invites it again");

    cx.simulate_mouse_up(tile.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert!(!drawn(cx, "pin-list-drop"), "nothing left behind");
    assert!(!drawn(cx, "tile-add-favorite"));

    // The other way: a list entry shows the tiles take it, and once a tile, the list it left
    // shows nothing.
    let row = bounds(cx, "pin-row-0");
    pick_up(cx, row);
    assert!(invited(cx), "the tiles show it can go there");
    let tile = bounds(cx, "tile-slot-0");
    cx.simulate_mouse_move(tile.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert!(
        !drawn(cx, "pin-list-drop"),
        "the list it left just closes its gap"
    );
    cx.simulate_mouse_up(tile.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// Rows of the list make room for a favorite dragged over them as the tiles do: they slide to
/// their new places, a row at a time, and close up sliding when it leaves for the tiles.
#[gpui::test]
fn list_rows_slide_to_make_room(cx: &mut TestAppContext) {
    crate::motion::force_for_test(true);
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("b"), p("c"), p("d")];
    });
    refresh(cx);
    let rows: Vec<Bounds<Pixels>> = (0..3)
        .map(|ix| bounds(cx, &format!("pin-row-{ix}")))
        .collect();
    let pitch = f32::from(rows[1].top() - rows[0].top());
    let from = |ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: Option<&str>| {
        ws.update(cx, |ws, cx| {
            ws.sidebar()
                .read(cx)
                .list_row_slide_from(path.map(p).as_deref())
        })
    };
    let close = |got: Option<f32>, want: f32| got.is_some_and(|got| (got - want).abs() < 1.);

    pick_up(cx, rows[0]);
    assert!(
        near(bounds(cx, "pin-row-1").top(), rows[1].top()),
        "its gap is a row high: the rows under it stay put"
    );
    cx.simulate_mouse_move(
        rows[2].center() + point(px(0.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    assert_eq!(current(cx).pinned, vec![p("c"), p("d"), p("b")]);
    assert!(
        close(from(&ws, cx, Some("c")), pitch),
        "c slides up from a row down"
    );
    assert!(close(from(&ws, cx, Some("d")), pitch), "d too");
    assert!(
        close(from(&ws, cx, Some("b")), -2. * pitch),
        "its gap from where it was"
    );
    assert_eq!(from(&ws, cx, None), None, "the Recycle Bin stays put");

    // Up onto the tiles: the rows under its gap close up, sliding.
    let tile = bounds(cx, "tile-slot-0");
    cx.simulate_mouse_move(tile.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(current(cx).pinned, vec![p("c"), p("d")]);
    assert!(
        close(from(&ws, cx, None), pitch),
        "the Recycle Bin closes up"
    );
    cx.simulate_mouse_up(tile.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    crate::motion::force_for_test(false);
}

/// A list row picked up with the tiles scrolled away above: the tiles open a row for it up there,
/// and the rows in view stay where they are, the one picked up under the pointer.
#[gpui::test]
fn a_row_picked_up_under_tiles_scrolled_away_stays_put(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent};
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b"), p("c")]);
        st.pinned = vec![p("d"), p(LONG)];
    });
    cx.simulate_resize(gpui::size(px(1200.), px(360.)));
    refresh(cx);
    let grid = bounds(cx, "pin-tiles");
    let places = bounds(cx, "sidebar-places-frame");
    let over = places.center();
    // The Favorites heading is above the tiles (#648): past it as well.
    cx.simulate_event(ScrollEvent {
        position: over,
        delta: ScrollDelta::Pixels(point(px(0.), -(grid.bottom() - places.top() + px(12.)))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    refresh(cx);
    let frame = bounds(cx, "sidebar-places-frame");
    assert!(
        bounds(cx, "pin-tiles").bottom() <= frame.top(),
        "the tiles are out of sight"
    );
    let row = bounds(cx, "pin-row-0");
    pick_up(cx, row);
    assert!(invited(cx), "the tiles show they take it");
    assert!(
        near(bounds(cx, "pin-row-gap").top(), row.top()),
        "the row stays under the pointer"
    );
    let at = bounds(cx, "pin-row-gap").center();
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert!(
        near(bounds(cx, "pin-row-0").top(), row.top()),
        "and once let go, the row closing up above leaves it there"
    );
}

/// A list entry dragged over the next row takes its place only once past the row's middle: a
/// pointer resting near the line between two rows doesn't make them trade places back and forth.
#[gpui::test]
fn list_rows_swap_past_the_middle_only(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("b"), p("c"), p("d")];
    });
    refresh(cx);
    let rows: Vec<Bounds<Pixels>> = (0..3)
        .map(|ix| bounds(cx, &format!("pin-row-{ix}")))
        .collect();
    pick_up(cx, rows[0]);
    let at = |cx: &mut VisualTestContext, y: Pixels| {
        cx.simulate_mouse_move(
            point(rows[1].center().x, y),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        refresh(cx);
        current(cx).pinned
    };
    // Into the next row but short of its middle: nothing moves.
    assert_eq!(at(cx, rows[1].top() + px(3.)), vec![p("b"), p("c"), p("d")]);
    // Past it: they trade places once.
    assert_eq!(
        at(cx, rows[1].center().y + px(3.)),
        vec![p("c"), p("b"), p("d")]
    );
    // Wobbling around that line now stays put.
    for y in [
        rows[1].top() + px(2.),
        rows[1].center().y - px(2.),
        rows[1].top() - px(1.),
    ] {
        assert_eq!(at(cx, y), vec![p("c"), p("b"), p("d")], "at {y:?}");
    }
    let end = rows[1].center();
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// A tile dragged down into the list and back up over the tiles' empty space (where it was)
/// becomes a tile again, the last one, instead of staying a list entry over the tiles.
#[gpui::test]
fn a_tile_back_over_the_empty_cell_is_a_tile_again(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b"), p("c"), p("d")]);
        st.pinned = vec![p(LONG)];
    });
    refresh(cx);
    let cells: Vec<Bounds<Pixels>> = (0..4)
        .map(|ix| bounds(cx, &format!("tile-slot-{ix}")))
        .collect();
    let last = cells[3];
    pick_up(cx, last);
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_move(row.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("b"), p("c")]));
    assert!(current(cx).pinned.contains(&p("d")), "a list entry now");
    // Back where it was: that cell is empty now (no tile there to take it).
    cx.simulate_mouse_move(last.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("a"), p("b"), p("c"), p("d")]),
        "a tile again, in its place"
    );
    assert_eq!(current(cx).pinned, vec![p(LONG)]);
    assert!(
        drawn(cx, "tile-gap"),
        "its cell is the gap under the pointer"
    );
    cx.simulate_mouse_up(last.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("a"), p("b"), p("c"), p("d")])
    );
}

/// A press on the line above the tabs that doesn't move keeps the room shared by itself: only a
/// drag sets the places' height.
#[gpui::test]
fn a_click_on_the_line_above_the_tabs_changes_nothing(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.pinned = vec![p("a"), p("b"), p("c"), p("d")];
    });
    cx.simulate_resize(gpui::size(px(1200.), px(700.)));
    refresh(cx);
    let line = bounds(cx, "sidebar-split").center();
    cx.simulate_mouse_down(line, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(line, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(current(cx).sidebar_split, 0.);
}

/// The line between the places and the tabs: dragged down, the places take that much more room
/// (saved, at 100% scale); double-clicked, the room is shared by itself again.
#[gpui::test]
fn the_line_above_the_tabs_sets_the_places_height(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.pinned = vec![p("a"), p("b"), p("c"), p("d")];
    });
    cx.simulate_resize(gpui::size(px(1200.), px(700.)));
    refresh(cx);
    let before = bounds(cx, "sidebar-places-frame");
    let line = bounds(cx, "sidebar-split");
    cx.simulate_mouse_down(line.center(), MouseButton::Left, Modifiers::none());
    let down = line.center() + point(px(0.), px(-60.));
    cx.simulate_mouse_move(down, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    let during = bounds(cx, "sidebar-places-frame");
    assert!(
        near(during.size.height, before.size.height - px(60.)),
        "{before:?} -> {during:?}"
    );
    cx.simulate_mouse_up(down, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    let saved = current(cx).sidebar_split;
    assert!(
        (saved - f32::from(during.size.height)).abs() < 1.,
        "saved {saved}"
    );
    assert!(near(
        bounds(cx, "sidebar-places-frame").size.height,
        during.size.height
    ));
    // Double-click: shared by itself again.
    let line = bounds(cx, "sidebar-split").center();
    cx.simulate_mouse_down(line, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(line, MouseButton::Left, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: line,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_mouse_up(line, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert_eq!(current(cx).sidebar_split, 0.);
    assert!(near(
        bounds(cx, "sidebar-places-frame").size.height,
        before.size.height
    ));
}

/// Let go over the sidebar where nothing takes it (This PC), a list entry stays where the drag
/// left it and nothing the drag showed stays behind.
#[gpui::test]
fn a_pin_drag_let_go_elsewhere_in_the_sidebar_leaves_nothing_behind(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        row.center() + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    assert!(invited(cx));
    let below = row.center() + point(px(0.), px(200.));
    cx.simulate_mouse_move(below, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    cx.simulate_mouse_up(below, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert!(
        !drawn(cx, "tile-add-favorite"),
        "the invitation went with the drag"
    );
    assert_eq!(current(cx).pinned, vec![p("c")]);
    // A new drag starts clean and is invited again.
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        row.center() + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    refresh(cx);
    assert!(drawn(cx, "tile-add-favorite"));
    cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// A tile that turned into a list entry on its way out of the sidebar is put back on the tiles by
/// Undo, where the drag started; one let go where nothing takes it goes back there too.
#[gpui::test]
fn a_favorite_goes_back_where_its_drag_started(cx: &mut TestAppContext) {
    let (_ws, _shell, cx) = window_and_shell(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    let tile = bounds(cx, "tile-slot-0");
    pick_up(cx, tile);
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_move(row.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(
        current(cx).pinned,
        vec![p("a"), p("c")],
        "a list entry on the way"
    );
    drop_outside(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("b")]));
    assert_eq!(current(cx).pinned, vec![p("c")]);
    let at = bounds(cx, "toast-notice-action-0").center();
    click(cx, at);
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("a"), p("b")]),
        "back on the tiles"
    );
    assert_eq!(current(cx).pinned, vec![p("c")]);

    // Over the list, then let go below it (This PC): back on the tiles.
    refresh(cx);
    let tile = bounds(cx, "tile-slot-0");
    pick_up(cx, tile);
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_move(row.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    let below = row.center() + point(px(0.), px(240.));
    cx.simulate_mouse_move(below, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    cx.simulate_mouse_up(below, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("b")]));
    assert_eq!(current(cx).pinned, vec![p("c")]);
}

/// Esc during a favorite drag (no drop at all): the favorites go back the way they were,
/// including where the drag moved them on the way.
#[gpui::test]
fn esc_puts_dragged_favorites_back(cx: &mut TestAppContext) {
    let (_ws, _shell, cx) = window_and_shell(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    let tile = bounds(cx, "tile-slot-0");
    pick_up(cx, tile);
    let row = bounds(cx, "pin-row-0");
    cx.simulate_mouse_move(row.center(), Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
    assert_eq!(current(cx).pinned, vec![p("a"), p("c")], "moved on the way");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    refresh(cx);
    assert_eq!(current(cx).favorites, Some(vec![p("a"), p("b")]));
    assert_eq!(current(cx).pinned, vec![p("c")]);
    cx.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        current(cx).favorites,
        Some(vec![p("a"), p("b")]),
        "nothing on release"
    );
    assert_eq!(current(cx).pinned, vec![p("c")]);
}

/// A folder's menu as drawn, from translation keys: `key` for a row, `key|shortcut` for a row
/// with its key on the right (`shortcut` a translation key too), `-` for a line between groups.
fn drawn_rows(keys: &[&str]) -> Vec<String> {
    keys.iter()
        .map(|k| match k.split_once('|') {
            _ if *k == "-" => "-".to_owned(),
            Some((label, key)) => format!("{} [{}]", t!(label), t!(key)),
            None => t!(*k).into_owned(),
        })
        .collect()
}

/// The folder actions after the favorites' rows, the same for every folder on this PC; the last
/// is the Windows menu, which a folder of the tree and a favorite have as a drive does. The file
/// manager row names the system's own (`explorer::open_in_file_manager_label`).
const FOLDER_TAIL: [&str; 7] = [
    "-",
    "menu.open_terminal",
    if cfg!(target_os = "linux") {
        "menu.open_in_file_manager"
    } else {
        "menu.open_in_explorer"
    },
    "menu.copy",
    "menu.copy_path",
    "menu.properties",
    "menu.more_options",
];

/// A favorite has the same menu wherever it is, in the same order: a tile and a list row differ
/// only in where "Move" sends it, Home words that row for its own page, a folder that is no
/// favorite has the same rows without it, and Ctrl+click shows on "Open in new tab".
#[gpui::test]
fn folder_menus_match_wherever_the_folder_is(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c"), PathBuf::from(r"C:\w")];
    });
    refresh(cx);
    // `C:\w` opened in the list, so its folder `d` has a row in the tree. Before any menu is
    // open, which would take the click.
    click_drawn(cx, r"fchev-0-C:\w");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !drawn(cx, "sidebar d") {
        assert!(std::time::Instant::now() < deadline, "w never listed d");
        std::thread::sleep(std::time::Duration::from_millis(5));
        refresh(cx);
    }
    // The menu a right click on what is drawn as `selector` opens, as drawn.
    let menu = |cx: &mut VisualTestContext, selector: &str| {
        side_menus::right_click(cx, selector);
        // A menu still open from before may take the press to close.
        if side_menus::labels(cx).is_none() {
            side_menus::right_click(cx, selector);
        }
        side_menus::drawn(cx).expect("a menu opens")
    };
    let open = [
        "sidebar.open_in_new_tab|menu.ctrl_click",
        "menu.open_new_window",
        "menu.open_in_split",
        "-",
    ];
    let with = |rows: &[&str]| {
        let all: Vec<&str> = open
            .iter()
            .chain(rows)
            .chain(FOLDER_TAIL.iter())
            .copied()
            .collect();
        drawn_rows(&all)
    };
    let tile = with(&[
        "sidebar.remove_favorite",
        "sidebar.move_to_list",
        "sidebar.move_to_group",
        "menu.rename",
        "sidebar.change_icon",
    ]);
    assert_eq!(menu(cx, "tile-slot-0"), tile, "a tile");
    assert_eq!(
        menu(cx, "pin-row-0"),
        with(&[
            "sidebar.remove_favorite",
            "sidebar.move_to_tiles",
            "sidebar.move_to_group",
            "menu.rename",
            "sidebar.change_icon",
        ]),
        "a list row"
    );
    // A folder in the tree: under the favorite `C:\w` (see above). It is the folder itself, not a
    // link to it, so it has the list's row of buttons, Copy among them: nearest the pointer, so last
    // here, where the menu opens upward.
    let copy = t!("menu.copy").into_owned();
    let mut in_tree = with(&["sidebar.add_favorite"]);
    in_tree.retain(|row| *row != copy);
    in_tree.extend(drawn_rows(&[
        "-",
        "menu.cut",
        "menu.copy",
        "menu.rename",
        "menu.delete",
    ]));
    assert_eq!(menu(cx, "sidebar d"), in_tree, "a folder in the tree");
    open_home(cx, false);
    refresh(cx);
    assert_eq!(
        menu(cx, "home-favorite a"),
        with(&[
            "sidebar.remove_favorite",
            "home.move_to_sidebar_list",
            "menu.rename",
            "sidebar.change_icon",
        ]),
        "a card on Home, which has no list below"
    );

    // A right click on the tile opens that menu (built then, not when the tile is drawn).
    // The last menu closes first, as a click elsewhere closes it.
    click(cx, over_the_content());
    assert_eq!(side_menus::labels(cx), None);
    let at = bounds(cx, "tile-slot-0").center();
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(side_menus::drawn(cx), Some(tile));
}

/// A favorite whose folder is gone still has "Remove from favorites" in its menu, wherever it is
/// shown: a tile, a list row, a card on Home and a button of the collapsed sidebar, whether or not
/// the pane has tried to open it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_favorite_with_its_folder_gone_can_be_removed_everywhere(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    // Neither folder is in the fake file system.
    change(cx, |st| {
        st.favorites = Some(vec![p("gone1")]);
        st.pinned = vec![p("gone2")];
    });
    refresh(cx);
    let remove = t!("sidebar.remove_favorite").into_owned();
    let has_remove = |cx: &mut VisualTestContext, selector: &str| {
        // The last menu closes first, as a click elsewhere closes it.
        click(cx, over_the_content());
        side_menus::right_click(cx, selector);
        if side_menus::labels(cx).is_none() {
            side_menus::right_click(cx, selector);
        }
        let labels = side_menus::labels(cx).unwrap_or_else(|| panic!("{selector}: no menu"));
        labels.contains(&remove)
    };
    assert!(has_remove(cx, "tile-slot-0"), "a tile");
    assert!(has_remove(cx, "pin-row-0"), "a list row");

    // The pane failed to open the folder (its error page is up): the same.
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |v, cx| {
        v.navigate(p("gone1"), NavKind::New, cx);
    });
    // With a folder already shown the failure is a notice; with none, the error page.
    wait_until(cx, &view, "the failure", |v| {
        v.failed.is_some() || v.error.is_some()
    });
    refresh(cx);
    assert!(has_remove(cx, "tile-slot-0"), "a tile, after it failed");
    assert!(has_remove(cx, "pin-row-0"), "a list row, after it failed");

    open_home(cx, false);
    refresh(cx);
    assert!(has_remove(cx, "home-favorite gone1"), "a card on Home");

    change(cx, |st| st.sidebar_collapsed = true);
    refresh(cx);
    assert!(
        has_remove(cx, "rail gone1"),
        "a button of the collapsed sidebar"
    );
    assert!(has_remove(cx, "rail gone2"), "a list button of it");
}

/// On Home, a favorite's menu has the items of "More options" in it as well when Settings ›
/// Context menu says so (#885): Arke's rows first, then Windows'.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_home_favorites_menu_has_the_windows_items_in_it(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.expand_more_options = true;
        st.pin_hint_seen = true;
    });
    open_home(cx, false);
    refresh(cx);
    side_menus::right_click(cx, "home-favorite a");
    let zip = "Compress with 7-Zip";
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let rows = loop {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(500));
        refresh(cx);
        let rows = side_menus::drawn(cx).expect("a menu opens");
        if rows.iter().any(|r| r == zip) {
            break rows;
        }
        assert!(std::time::Instant::now() < deadline, "never read: {rows:?}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let at = |label: &str| rows.iter().position(|r| r == label);
    assert_eq!(at(&t!("menu.more_options")), None, "{rows:?}");
    let props = at(&t!("menu.properties")).expect("its own rows");
    assert!(props < at(zip).unwrap_or_default(), "{rows:?}");
    // With its click on the right, as in the window's own menu.
    let first = format!(
        "{} [{}]",
        t!("sidebar.open_in_new_tab"),
        t!("menu.ctrl_click")
    );
    assert_eq!(rows.first(), Some(&first), "{rows:?}");
}

/// The tab menu shows its keys on the right, as the file list's menu does, instead of in the
/// label: Ctrl+W on the active tab only, where it works.
#[gpui::test]
fn the_tab_menu_shows_its_keys_on_the_right(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    // Home in a tab of its own, the active one.
    open_home(cx, true);
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);
    let close = t!("sidebar.close_tab").into_owned();
    let active = side_menus::tab_menu_drawn(cx, 1);
    assert!(active.contains(&format!("{close} [Ctrl+W]")), "{active:?}");
    let other = side_menus::tab_menu_drawn(cx, 0);
    assert!(other.contains(&close), "{other:?}");
    assert!(!other.iter().any(|row| row.contains("(Ctrl")), "{other:?}");
}

/// The dragged height is an upper limit (#453): when the places get shorter than it (Favorites
/// collapsed), the line moves up under them; expanded again, it goes back down to the dragged
/// height. The saved height stays what the drag set.
#[gpui::test]
fn the_dragged_places_height_is_only_an_upper_limit(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b"), p("c"), p("d")]);
        st.pinned = vec![p("a"), p("b"), p("c"), p("d")];
    });
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    refresh(cx);
    let full = bounds(cx, "sidebar-places-frame").size.height;
    let line = bounds(cx, "sidebar-split");
    cx.simulate_mouse_down(line.center(), MouseButton::Left, Modifiers::none());
    let up = line.center() + point(px(0.), px(-30.));
    cx.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(up, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    let dragged = bounds(cx, "sidebar-places-frame").size.height;
    assert!(near(dragged, full - px(30.)), "{full:?} -> {dragged:?}");
    let saved = current(cx).sidebar_split;
    assert!((saved - f32::from(dragged)).abs() < 1., "saved {saved}");

    change(cx, |st| {
        st.collapsed_sections
            .push(crate::settings::SidebarSection::Favorites);
    });
    refresh(cx);
    let short = bounds(cx, "sidebar-places-frame").size.height;
    assert!(short < dragged - px(5.), "{dragged:?} -> {short:?}");
    assert_eq!(current(cx).sidebar_split, saved, "the drag's height stays");

    change(cx, |st| st.collapsed_sections.clear());
    refresh(cx);
    let back = bounds(cx, "sidebar-places-frame").size.height;
    assert!(near(back, dragged), "{dragged:?} -> {back:?}");
    assert_eq!(current(cx).sidebar_split, saved);
}

/// #761: a favorite's custom icon is asked for at the window's scale whatever page is shown. The
/// active view only learns the scale while it draws a list, so on a page of a view that never
/// drew one (Home or Settings in a new tab) it was 1 and the icon came small and stretched.
#[gpui::test]
fn favorite_icons_are_asked_for_at_the_window_scale_on_a_page(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let scale = cx.update(|window, _| window.scale_factor());
    assert!(scale > 1., "the test window is scaled");
    let size = px(32.);
    let wanted = crate::media::icon_source_px(32., scale);
    assert!(wanted > crate::media::icon_source_px(32., 1.));
    let asked = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).favorite_icon_px(size))
    };
    assert_eq!(asked(cx), wanted, "on a folder");
    for selector in ["open-home", "open-settings"] {
        // Ctrl+middle click: the page opens in a new tab, which is shown.
        cx.run_until_parked();
        let at = bounds(cx, selector).center();
        cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::control());
        cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::control());
        cx.run_until_parked();
        assert_eq!(asked(cx), wanted, "on the page of {selector}");
    }
}

/// #1205: "Change icon…" of a favorite puts the picture chosen in the file dialog on it, tile, row
/// or file alike, and nothing on its folder; a file that is no picture changes nothing and is
/// said; "Restore default icon" is there once there is one to take off. Taken off the favorites
/// and put back with Undo, it has its icon again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_favorite_can_have_an_icon_of_its_own(cx: &mut TestAppContext) {
    let (ws, shell, cx) = window_and_shell(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a")]);
        st.pinned = vec![p("c"), p("tool.exe")];
        st.favorite_files = vec![p("tool.exe")];
    });
    refresh(cx);
    let (change_icon, reset_icon) = (t!("sidebar.change_icon"), t!("sidebar.reset_icon"));
    let choose = |cx: &mut VisualTestContext, at: &str, file: &str| {
        shell.picks.lock().push(Some(p(file)));
        side_menus::right_click(cx, at);
        let labels = side_menus::labels(cx).expect("its menu opens");
        let reset = labels.contains(&reset_icon.clone().into_owned());
        side_menus::pick(cx, &change_icon);
        wait_shell_in(cx, "the file dialog", || shell.picks.lock().is_empty());
        reset
    };
    let asked = |file: &str| {
        let file = p(file);
        let all = shell.resource_icons.lock();
        all.iter().filter(|(path, ..)| *path == file).count()
    };
    for (at, path) in [
        ("tile-slot-0", "a"),
        ("pin-row-0", "c"),
        ("pin-row-1", "tool.exe"),
    ] {
        let ico = format!("{path}.ico");
        assert!(!choose(cx, at, &ico), "nothing to restore on {path}");
        wait_screen(cx, "the icon is kept and drawn", |cx| {
            // Once to see that it can be drawn, then for the sidebar.
            current(cx).favorite_icon(&p(path)) == Some(&*p(&ico)) && asked(&ico) >= 2
        });
    }
    assert!(shell.pick_requests.lock()[0].patterns.contains("*.ico"));

    // The shell draws only icon files here: a library gives none.
    assert!(choose(cx, "tile-slot-0", "none.dll"), "one to restore");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let unusable = t!("sidebar.icon_unusable").into_owned();
    wait_until(cx, &view, "it is said", |v| {
        v.notice.text.as_deref() == Some(&*unusable)
    });
    assert_eq!(current(cx).favorite_icon(&p("a")), Some(&*p("a.ico")));

    side_menus::right_click(cx, "tile-slot-0");
    side_menus::pick(cx, &t!("sidebar.remove_favorite"));
    refresh(cx);
    assert_eq!(current(cx).favorite_icon(&p("a")), None, "gone with it");
    let undo = bounds(cx, "toast-notice-action-0").center();
    click(cx, undo);
    assert_eq!(current(cx).favorite_icon(&p("a")), Some(&*p("a.ico")));

    refresh(cx);
    side_menus::right_click(cx, "tile-slot-0");
    side_menus::pick(cx, &reset_icon);
    assert_eq!(current(cx).favorite_icon(&p("a")), None);
}

/// #1400: the collapsed sidebar draws a pinned Downloads, Documents, Pictures, Music or Videos
/// with the icon the list gives it, not a plain folder; any other pinned folder keeps the folder.
#[gpui::test]
fn the_collapsed_sidebar_keeps_the_icons_of_pinned_known_folders(cx: &mut TestAppContext) {
    let known = [
        ("Downloads", KnownFolder::Downloads, "KfDownload"),
        ("Documents", KnownFolder::Documents, "KfDocuments"),
        ("Pictures", KnownFolder::Pictures, "KfPictures"),
        ("Music", KnownFolder::Music, "KfMusic"),
        ("Videos", KnownFolder::Videos, "KfVideos"),
    ];
    let home = PathBuf::from(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("plain")]);
    fs.insert_dir(p("plain"), Vec::new());
    fs.insert_dir(&home, known.iter().map(|(name, ..)| dir(name)).collect());
    let shell = Arc::new(FakeShell::default());
    for (name, kind, _) in known {
        fs.insert_dir(home.join(name), Vec::new());
        shell.extra_places.lock().push(Place {
            label: name.into(),
            path: home.join(name),
            kind: PlaceKind::Folder(kind),
        });
    }
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    wait_until(cx, &view, "places", |v| v.places.len() > 5);
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    let mut pinned: Vec<PathBuf> = known.iter().map(|(name, ..)| home.join(name)).collect();
    pinned.push(p("plain"));
    change(cx, |st| {
        st.pinned = pinned;
        st.sidebar_collapsed = true;
    });
    refresh(cx);
    for (name, _, icon) in known {
        assert!(
            drawn(cx, &format!("rail-pin-icon {name} Some({icon})")),
            "{name} keeps its icon"
        );
    }
    assert!(drawn(cx, "rail-pin-icon plain Some(Folder)"));
}

/// #807: a space typed in a favorite's rename box is part of the name; it doesn't open the row,
/// as Space does in the sidebar otherwise.
#[gpui::test]
fn a_favorite_name_can_have_a_space(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("a"), p("b")]);
        st.pinned = vec![p("c")];
    });
    refresh(cx);
    for (path, drawn_as) in [(p("a"), "tile-slot-0"), (p("c"), "pin-row-0")] {
        rename_from_menu(cx, drawn_as);
        ws.update(cx, |ws, cx| {
            ws.sidebar().read(cx).favorite_rename_box(&path)
        })
        .expect("the box is open");
        cx.simulate_keystrokes("ctrl-a x space y enter");
        cx.run_until_parked();
        refresh(cx);
        let names = current(cx).favorite_names;
        assert_eq!(
            names
                .get(&crate::place_names::key(&path))
                .map(String::as_str),
            Some("x y"),
            "{path:?}: {names:?}"
        );
    }
}
