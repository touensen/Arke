// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the groups of favorites in the sidebar (`workspace/sidebar/groups.rs`, #1272,
//! #1026): made and changed from the menus, by dragging and with the keyboard.

use gpui::{Bounds, Modifiers, MouseButton, Pixels, Point, point, px};

use super::favorites::{
    LONG, bounds, change, click, current, drag_to, drawn, p, pick_up, refresh, window,
    window_and_shell,
};
use super::*;
use crate::a11y::item_label;
use crate::settings::{FavoriteGroup, Settings};

fn paths(names: &str) -> Vec<PathBuf> {
    names.split_whitespace().map(p).collect()
}

/// No tiles; `a b` in the list, `c d` in "Work" and `e` in "Home".
fn grouped(st: &mut Settings) {
    let group = |name: &str, items| FavoriteGroup {
        name: name.to_owned(),
        items: paths(items),
        ..FavoriteGroup::default()
    };
    st.favorites = Some(Vec::new());
    st.pinned = paths("a b c d e");
    st.favorite_groups = vec![group("Work", "c d"), group("Home", "e")];
}

/// The groups, each with its favorites: `Work: c d`.
fn groups(cx: &mut VisualTestContext) -> Vec<String> {
    let name = |path: &PathBuf| {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    current(cx)
        .favorite_groups
        .iter()
        .map(|g| {
            let items: Vec<String> = g.items.iter().map(name).collect();
            format!("{}: {}", g.name, items.join(" "))
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// Moves what is dragged to `at`.
fn over(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
    refresh(cx);
}

fn let_go(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    refresh(cx);
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
}

/// In the lower half of `row`.
fn low(row: Bounds<Pixels>) -> Point<Pixels> {
    point(row.center().x, row.bottom() - px(4.))
}

/// Opens "Move to group ›" of the favorite drawn as `selector`: the rows of its submenu.
fn move_menu(cx: &mut VisualTestContext, selector: &str) -> Vec<String> {
    side_menus::right_click(cx, selector);
    side_menus::pick(cx, &t!("sidebar.move_to_group"));
    side_menus::labels(cx).expect("the submenu opens")
}

fn pick(cx: &mut VisualTestContext, label: &str) {
    side_menus::pick(cx, label);
    refresh(cx);
}

fn undo(cx: &mut VisualTestContext) {
    let at = bounds(cx, "toast-notice-action-0").center();
    click(cx, at);
}

/// Without groups there is nothing of them, and once the last one is gone the rows are where they
/// were.
#[gpui::test]
fn without_groups_the_list_is_as_it_was(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("d")]);
        st.pinned = paths("a b c");
    });
    refresh(cx);
    let rows = |cx: &mut VisualTestContext| -> Vec<Bounds<Pixels>> {
        (0..3)
            .map(|ix| bounds(cx, &format!("pin-row-{ix}")))
            .collect()
    };
    let before = rows(cx);
    assert!(!drawn(cx, "fav-group-0"));
    change(cx, |st| {
        st.add_favorite_group("Work", &p("c"), &[]);
    });
    refresh(cx);
    assert!(drawn(cx, "fav-group-0"));
    let with = rows(cx);
    assert_eq!(with[..2], before[..2], "the others stay where they are");
    assert!(with[2].top() > before[2].top(), "under its title");
    assert!(
        (with[2].left() - before[2].left()).abs() < px(8.),
        "not indented for the group"
    );
    change(cx, |st| {
        st.remove_favorite_group("Work");
    });
    refresh(cx);
    assert_eq!(rows(cx), before);
}

/// "Move to group ›" makes a group, named in its title at once, and moves a favorite between the
/// groups and out of them, a tile too.
#[gpui::test]
fn the_menu_makes_groups_and_moves_favorites(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![p("d")]);
        st.pinned = paths("a b c");
    });
    refresh(cx);
    let (new, none) = (t!("sidebar.new_group"), t!("sidebar.no_group"));
    assert_eq!(move_menu(cx, "pin-row-1"), [&*new]);
    pick(cx, &new);
    let default = t!("sidebar.new_group_name");
    assert_eq!(groups(cx), [format!("{default}: b")]);
    assert_eq!(current(cx).pinned, paths("a c b"));
    // The title is the box, all of the name selected.
    cx.simulate_input("Work");
    cx.simulate_keystrokes("enter");
    refresh(cx);
    assert_eq!(groups(cx), ["Work: b"]);

    assert_eq!(move_menu(cx, "tile-slot-0"), ["Work", &*new]);
    pick(cx, "Work");
    assert_eq!(groups(cx), ["Work: b d"]);
    assert_eq!(current(cx).favorites, Some(Vec::new()), "off the tiles");

    // In a group: that one is checked, and it can leave.
    assert_eq!(move_menu(cx, "pin-row-3"), ["Work", &*none, &*new]);
    pick(cx, "Work");
    assert_eq!(groups(cx), ["Work: b d"], "it is there already");
    move_menu(cx, "pin-row-2");
    pick(cx, &none);
    assert_eq!(groups(cx), ["Work: d"]);
    assert_eq!(current(cx).pinned, paths("a c b d"));
}

/// The box a new group is named in keeps the default name when nothing is typed or Esc closes it,
/// and a name that is taken gets a number.
#[gpui::test]
fn a_group_always_has_a_name_of_its_own(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.favorites = Some(Vec::new());
        st.pinned = paths("a b c");
    });
    refresh(cx);
    let new = t!("sidebar.new_group");
    let default = t!("sidebar.new_group_name");
    move_menu(cx, "pin-row-0");
    pick(cx, &new);
    cx.simulate_keystrokes("backspace enter");
    refresh(cx);
    assert_eq!(groups(cx), [format!("{default}: a")]);
    move_menu(cx, "pin-row-0");
    pick(cx, &new);
    cx.simulate_input("x");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert_eq!(
        groups(cx),
        [format!("{default}: a"), format!("{default} 2: b")]
    );
    // Rename in the title's menu.
    side_menus::right_click(cx, "fav-group-title-1");
    pick(cx, &t!("menu.rename"));
    cx.simulate_input(&default.to_uppercase());
    cx.simulate_keystrokes("enter");
    refresh(cx);
    let taken = format!("{} 2: b", default.to_uppercase());
    assert_eq!(groups(cx)[1], taken, "the same name in any case");
}

/// A click on the title folds the group to it, with how many it holds, and opens it again; the
/// settings keep it. An empty group says so while it is open.
#[gpui::test]
fn a_click_on_the_title_folds_the_group(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        grouped(st);
        st.unpin(&p("e"), &[]);
    });
    refresh(cx);
    assert!(drawn(cx, "pin-row-3") && !drawn(cx, "fav-group-count-0"));
    let title = bounds(cx, "fav-group-title-0").center();
    click(cx, title);
    assert!(current(cx).favorite_groups[0].collapsed);
    assert!(!drawn(cx, "pin-row-2") && !drawn(cx, "pin-row-3"));
    assert!(drawn(cx, "fav-group-count-0"));
    assert!(drawn(cx, "pin-row-1"), "the ungrouped ones stay");
    click(cx, title);
    assert!(!current(cx).favorite_groups[0].collapsed);
    assert!(drawn(cx, "pin-row-3"));

    assert!(drawn(cx, "fav-group-hint-1"), "nothing in it");
    let title = bounds(cx, "fav-group-title-1").center();
    click(cx, title);
    assert!(!drawn(cx, "fav-group-hint-1"), "only the title");
}

/// "Delete group" only takes the group apart, and Undo on the toast puts it back as it was.
/// Removing a favorite of a group and undoing that puts it back in it.
#[gpui::test]
fn a_deleted_group_leaves_its_favorites_and_can_be_undone(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, grouped);
    refresh(cx);
    side_menus::right_click(cx, "fav-group-title-0");
    let delete = t!("sidebar.delete_group");
    let rename = t!("menu.rename");
    assert_eq!(
        side_menus::labels(cx),
        Some(vec![rename.into_owned(), delete.to_string()])
    );
    pick(cx, &delete);
    assert_eq!(groups(cx), ["Home: e"]);
    assert_eq!(current(cx).pinned, paths("a b c d e"));
    undo(cx);
    assert_eq!(groups(cx), ["Work: c d", "Home: e"]);

    side_menus::right_click(cx, "pin-row-2");
    pick(cx, &t!("sidebar.remove_favorite"));
    assert_eq!(groups(cx), ["Work: d", "Home: e"]);
    undo(cx);
    assert_eq!(groups(cx), ["Work: c d", "Home: e"]);
}

/// A favorite dragged over a group goes in it at once: beside the row it is over, first over the
/// title, the block lit. Dragged out, it leaves the group.
#[gpui::test]
fn a_favorite_is_dragged_into_a_group_and_out(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, grouped);
    refresh(cx);
    let row = bounds(cx, "pin-row-0");
    pick_up(cx, row);
    assert!(!drawn(cx, "fav-group-lit-0"));
    let at = low(bounds(cx, "pin-row-2"));
    over(cx, at);
    assert_eq!(groups(cx), ["Work: c a d", "Home: e"], "behind c");
    assert_eq!(current(cx).pinned, paths("b c a d e"));
    assert!(drawn(cx, "pin-row-gap") && drawn(cx, "fav-group-lit-0"));
    assert!(!drawn(cx, "fav-group-lit-1"));
    // In the group it takes a row's place past its middle.
    let at = low(bounds(cx, "pin-row-3"));
    over(cx, at);
    assert_eq!(groups(cx)[0], "Work: c d a");
    let title = bounds(cx, "fav-group-title-0").center();
    over(cx, title);
    assert_eq!(groups(cx)[0], "Work: a c d");
    let_go(cx, title);
    assert_eq!(groups(cx), ["Work: a c d", "Home: e"]);
    assert!(!drawn(cx, "fav-group-lit-0") && !drawn(cx, "pin-row-gap"));

    let row = bounds(cx, "pin-row-2");
    pick_up(cx, row);
    let first = bounds(cx, "pin-row-0");
    let at = point(first.center().x, first.top() + px(4.));
    over(cx, at);
    let_go(cx, at);
    assert_eq!(groups(cx), ["Work: a d", "Home: e"]);
    assert_eq!(current(cx).pinned, paths("c b a d e"));
}

/// Esc in the middle of a drag puts the favorite back in its group.
#[gpui::test]
fn esc_puts_a_dragged_favorite_back_in_its_group(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, grouped);
    refresh(cx);
    let row = bounds(cx, "pin-row-3");
    pick_up(cx, row);
    let at = bounds(cx, "pin-row-0").center();
    over(cx, at);
    assert_eq!(groups(cx)[0], "Work: c", "out of it on the way");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert_eq!(groups(cx), ["Work: c d", "Home: e"]);
    assert_eq!(current(cx).pinned, paths("a b c d e"));
    let_go(cx, at);
    assert_eq!(groups(cx), ["Work: c d", "Home: e"]);
}

/// A folded group only lights up under a dragged favorite, and takes it when it is let go there.
#[gpui::test]
fn a_folded_group_takes_what_is_dropped_on_it(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        grouped(st);
        st.toggle_favorite_group("Work");
    });
    refresh(cx);
    let row = bounds(cx, "pin-row-0");
    pick_up(cx, row);
    let title = bounds(cx, "fav-group-title-0").center();
    over(cx, title);
    assert!(drawn(cx, "fav-group-lit-0"));
    assert!(
        !drawn(cx, "pin-row-gap"),
        "one place shows that it takes it"
    );
    assert_eq!(groups(cx)[0], "Work: c d", "not before it is let go");
    // Away from it again, it isn't the place any more.
    let other = low(bounds(cx, "pin-row-1"));
    over(cx, other);
    assert!(!drawn(cx, "fav-group-lit-0"));
    assert!(drawn(cx, "pin-row-gap"));
    let title = bounds(cx, "fav-group-title-0").center();
    over(cx, title);
    let_go(cx, title);
    assert_eq!(groups(cx), ["Work: c d a", "Home: e"]);
    assert!(current(cx).favorite_groups[0].collapsed, "still folded");
}

/// A folder of the file list and a tab's folder go into the group they are let go on: first on an
/// open one's title, last on a folded one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folders_and_tabs_are_dropped_on_groups(cx: &mut TestAppContext) {
    let (_ws, shell, cx) = window_and_shell(cx);
    change(cx, |st| {
        grouped(st);
        st.toggle_favorite_group("Home");
    });
    refresh(cx);
    let title = bounds(cx, "fav-group-title-0").center();
    assert!(drag_to(cx, LONG, title), "it says it would be added");
    let here = PathBuf::from(r"C:\w");
    assert_eq!(
        current(cx).favorite_groups[0].items,
        [p(LONG), p("c"), p("d")]
    );
    assert!(shell.ops().is_empty(), "nothing moved or copied");

    let tab = bounds(cx, "tab-0");
    pick_up(cx, tab);
    let title = bounds(cx, "fav-group-title-1").center();
    over(cx, title);
    over(cx, title + point(px(1.), px(0.)));
    assert!(drawn(cx, "fav-group-lit-1"));
    let_go(cx, title + point(px(1.), px(0.)));
    assert_eq!(current(cx).favorite_groups[1].items, [p("e"), here]);
}

/// A title drags its group among the others, which make room at once; Esc puts them back.
#[gpui::test]
fn groups_are_reordered_by_their_titles(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, grouped);
    refresh(cx);
    let title = bounds(cx, "fav-group-title-0");
    pick_up(cx, title);
    assert!(drawn(cx, "fav-group-lifted"));
    let at = low(bounds(cx, "fav-group-1"));
    over(cx, at);
    assert_eq!(groups(cx), ["Home: e", "Work: c d"]);
    assert_eq!(current(cx).pinned, paths("a b e c d"));
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert_eq!(groups(cx), ["Work: c d", "Home: e"]);
    assert_eq!(current(cx).pinned, paths("a b c d e"));
    let_go(cx, at);

    let title = bounds(cx, "fav-group-title-0");
    pick_up(cx, title);
    over(cx, at);
    let_go(cx, at);
    assert_eq!(groups(cx), ["Home: e", "Work: c d"], "let go, it stays");
    assert!(!drawn(cx, "toast-notice-action-0"), "nothing was removed");
}

fn cursor(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    ws.update(cx, |ws, cx| ws.sidebar().read(cx).cursor())
}

fn key(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    refresh(cx);
}

/// Walks down to the row `row` of the sidebar, where the keyboard is.
fn walk_to(ws: &Entity<Workspace>, cx: &mut VisualTestContext, row: &str) {
    key(cx, "home");
    let mut last = None;
    while cursor(ws, cx).as_deref() != Some(row) {
        let at = cursor(ws, cx);
        assert_ne!(at, last, "{row} isn't walked to");
        last = at;
        key(cx, "down");
    }
}

/// Whether a screen reader was told `text`.
fn told(cx: &mut VisualTestContext, text: &str) -> bool {
    screen::connect(cx);
    screen::Screen::read(cx)
        .with_role("Status")
        .any(|n| n.label() == text)
}

fn place(position: usize, count: usize) -> String {
    t!("a11y.position", position = position, count = count).into_owned()
}

/// A title is a row of the sidebar for the keyboard: Left, Right and Enter fold and open the
/// group, Shift+Alt with the arrows moves it, F2 renames it and Shift+F10 opens its menu.
#[gpui::test]
fn the_keyboard_does_all_of_it_on_a_title(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, grouped);
    refresh(cx);
    let folded = |cx: &mut VisualTestContext| {
        let groups = current(cx).favorite_groups;
        let group = groups.iter().find(|g| g.name == "Work");
        group.expect("the group").collapsed
    };
    key(cx, "f6");
    walk_to(&ws, cx, "fav-group:Work");
    key(cx, "left");
    assert!(folded(cx));
    key(cx, "right");
    assert!(!folded(cx));
    key(cx, "enter");
    assert!(folded(cx));
    key(cx, "enter");
    assert!(!folded(cx));

    key(cx, "alt-shift-down");
    assert_eq!(groups(cx), ["Home: e", "Work: c d"]);
    assert_eq!(cursor(&ws, cx).as_deref(), Some("fav-group:Work"));
    assert!(told(cx, &item_label("Work", &[place(2, 2)])));
    key(cx, "alt-shift-down");
    assert_eq!(groups(cx), ["Home: e", "Work: c d"], "already last");
    key(cx, "alt-shift-up");
    assert_eq!(groups(cx), ["Work: c d", "Home: e"]);

    key(cx, "f2");
    cx.simulate_input("Jobs");
    key(cx, "enter");
    assert_eq!(groups(cx), ["Jobs: c d", "Home: e"]);
    assert_eq!(
        cursor(&ws, cx).as_deref(),
        Some("fav-group:Jobs"),
        "the keyboard is back on the title"
    );
    assert_eq!(super::sidebar_keys::keyboard_stop(cx), "sidebar");

    key(cx, "shift-f10");
    let rows = [t!("menu.rename"), t!("sidebar.delete_group")];
    assert_eq!(
        side_menus::labels(cx),
        Some(rows.map(std::borrow::Cow::into_owned).to_vec())
    );
}

/// Shift+Alt with the arrows takes a favorite on into the open group beside its own place and back
/// out, and says which group it is in when that changes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_keyboard_moves_a_favorite_through_the_groups(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, grouped);
    refresh(cx);
    key(cx, "f6");
    let row = r"ftree-0-C:\w\b";
    walk_to(&ws, cx, row);
    key(cx, "alt-shift-down");
    assert_eq!(groups(cx)[0], "Work: b c d");
    assert_eq!(cursor(&ws, cx).as_deref(), Some(row));
    assert!(told(cx, &item_label("Work", &[place(1, 3)])));
    key(cx, "alt-shift-down");
    assert_eq!(groups(cx)[0], "Work: c b d");
    assert!(told(cx, &place(2, 3)));
    key(cx, "alt-shift-end");
    key(cx, "alt-shift-down");
    assert_eq!(groups(cx), ["Work: c d", "Home: b e"]);
    assert!(told(cx, &item_label("Home", &[place(1, 2)])));
    key(cx, "alt-shift-up");
    assert_eq!(groups(cx), ["Work: c d b", "Home: e"]);
    key(cx, "alt-shift-home");
    key(cx, "alt-shift-up");
    assert_eq!(current(cx).pinned, paths("a b c d e"));
    let none = item_label(&t!("sidebar.no_group"), &[place(2, 2)]);
    assert!(told(cx, &none));
}

/// A screen reader hears a title's name with how many the group holds, and whether it is open.
#[gpui::test]
fn a_screen_reader_hears_the_group(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, grouped);
    refresh(cx);
    screen::connect(cx);
    let name = item_label("Work", &[tn!("info.items", 2)]);
    let expanded = |cx: &mut VisualTestContext| {
        let screen = screen::Screen::read(cx);
        let title = screen.named(&name);
        assert_eq!(title.role(), "TreeItem");
        title.expanded()
    };
    assert_eq!(expanded(cx), Some(true));
    let title = bounds(cx, "fav-group-title-0").center();
    click(cx, title);
    assert_eq!(expanded(cx), Some(false));
}

/// The current folder's row is the selected one in a group as outside of it, and a folder renamed
/// in Arke stays in its group.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_group_keeps_what_its_rows_do(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change(cx, grouped);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |v, cx| v.navigate(p("c"), NavKind::New, cx));
    wait_until(cx, &view, "c", loaded(r"C:\w\c"));
    refresh(cx);
    screen::connect(cx);
    let selected = |cx: &mut VisualTestContext| {
        screen::Screen::read(cx)
            .with_role("TreeItem")
            .any(|n| n.selected() == Some(true) && n.label().starts_with('c'))
    };
    assert!(selected(cx));

    let renamed = [(p("c"), p("c2"))];
    cx.update(|_, cx| cx.defer(move |cx| crate::workspace::follow_own_renames(&renamed, cx)));
    cx.run_until_parked();
    assert_eq!(groups(cx), ["Work: c2 d", "Home: e"]);
    assert_eq!(current(cx).pinned, paths("a b c2 d e"));
}

/// The collapsed sidebar has the favorites of every group, a folded one's too, with a gap where a
/// group starts.
#[gpui::test]
fn the_rail_sets_the_groups_apart(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        grouped(st);
        st.toggle_favorite_group("Work");
        st.sidebar_collapsed = true;
    });
    refresh(cx);
    let tops: Vec<Pixels> = ["a", "b", "c", "d", "e"]
        .iter()
        .map(|name| bounds(cx, &format!("rail {name}")).top())
        .collect();
    let steps: Vec<Pixels> = tops.windows(2).map(|w| w[1] - w[0]).collect();
    assert_eq!(steps[2], steps[0], "c and d are in one group");
    assert!(steps[1] > steps[0] && steps[3] > steps[0], "{steps:?}");
}

/// A group made, folded or named in one window is so in the others.
#[gpui::test]
fn every_window_shows_the_same_groups(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let fs = FakeFs::new();
    fs.insert_many(r"C:\b", 1);
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let second = cx.add_window(move |window, cx| {
        let start = PathBuf::from(r"C:\b");
        Workspace::new(
            services,
            start,
            false,
            None,
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    let mut other = VisualTestContext::from_window(second.into(), &cx.cx);
    change(cx, grouped);
    refresh(cx);
    refresh(&mut other);
    assert!(drawn(&mut other, "pin-row-3") && drawn(&mut other, "fav-group-1"));
    let title = bounds(cx, "fav-group-title-0").center();
    click(cx, title);
    refresh(&mut other);
    assert!(!drawn(&mut other, "pin-row-3"), "folded there too");
    assert!(drawn(&mut other, "fav-group-count-0"));
}
