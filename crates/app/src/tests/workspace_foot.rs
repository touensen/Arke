// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the sidebar's bottom row (`workspace/sidebar/foot.rs`) and going from one saved
//! workspace to another with it: nothing open is lost on the way, a workspace saved before 0.15
//! stays as it was saved, tabs in no workspace are kept, the list and the menu, an icon from a
//! file, and all of it from the keyboard (#1064, #1459, #1530, #1759, #1731).

use std::sync::Arc;

use gpui::{Bounds, ExternalPaths, FileDropEvent, Modifiers, Pixels, point, px, size};

use super::tabs::{save_workspace_as, workspace_card_shown, workspaces_error};
use super::*;
use crate::saved_workspaces::{SavedWorkspace, WorkspaceStore};
use crate::settings::{Settings, SettingsStore, SidebarSection, TabLayout};
use crate::workspace::OpenWorkspaces;
use crate::workspace_icon::WorkspaceIcon;

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

fn folders() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    for path in [r"C:\w", r"C:\x", r"C:\y", r"C:\z"] {
        fs.insert_many(path, 1);
    }
    fs
}

fn refresh(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// A window on `C:\w`, listed, with the tabs `layout`.
fn window(
    cx: &mut TestAppContext,
    layout: TabLayout,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    window_on(cx, folders(), layout)
}

fn window_on(
    cx: &mut TestAppContext,
    fs: Arc<FakeFs>,
    layout: TabLayout,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\w"));
    cx.simulate_resize(size(px(1300.), px(800.)));
    change(cx, move |st| st.tab_layout = layout);
    (ws, cx)
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    refresh(cx);
}

/// Opens a tab on `path` after the others.
fn open(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str) {
    ws.update_in(cx, |ws, window, cx| {
        let at = ws.tab_views().count();
        ws.open_tab(p(path), at, true, window, cx);
    });
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, path, loaded(path));
}

fn close(ws: &Entity<Workspace>, cx: &mut VisualTestContext, ix: usize) {
    ws.update_in(cx, |ws, window, cx| ws.close_tab(ix, window, cx));
    refresh(cx);
}

fn tabs(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<PathBuf> {
    ws.update(cx, |ws, cx| {
        tab_paths(ws, cx).into_iter().flatten().collect()
    })
}

fn paths(of: &[&str]) -> Vec<PathBuf> {
    of.iter().map(|path| p(path)).collect()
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

fn click(cx: &mut VisualTestContext, selector: &str) {
    refresh(cx);
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::none());
    refresh(cx);
}

fn icon(name: &str) -> String {
    format!("foot-workspace {name}")
}

/// Saves the open tabs as `name` with the row's "+".
fn save_as(cx: &mut VisualTestContext, name: &str) {
    click(cx, "foot-save-workspace");
    assert!(workspace_card_shown(cx), "+ asks for a name");
    save_workspace_as(cx, name);
    refresh(cx);
}

fn saved(cx: &mut VisualTestContext, name: &str) -> Option<SavedWorkspace> {
    cx.update(|_, cx| {
        let store = WorkspaceStore::global(cx).read(cx);
        store.workspaces().get(name).cloned()
    })
}

fn saved_folders(cx: &mut VisualTestContext, name: &str) -> Vec<PathBuf> {
    let saved = saved(cx, name).expect("saved");
    saved.tabs.iter().map(|t| t.panes[0].clone()).collect()
}

/// The workspace `name` no longer keeps up with its tabs, as the ones saved before 0.15.
fn stop_following(cx: &mut VisualTestContext, name: &'static str) {
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(|w| w.change(name, |saved| saved.auto = false), cx);
        });
    });
    refresh(cx);
}

fn undo(cx: &mut VisualTestContext) {
    click(cx, "toast-notice-action-0");
}

/// Someone who never saved a workspace sees only a "+" between Settings and the Shelf, in every
/// layout of the tabs, and the row stays at the sidebar's foot.
#[gpui::test]
fn without_workspaces_the_row_has_a_plus_in_the_middle(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Vertical);
    for layout in [TabLayout::Vertical, TabLayout::Horizontal] {
        change(cx, move |st| st.tab_layout = layout);
        assert!(!drawn(cx, "foot-workspaces") && !drawn(cx, "foot-unsaved"));
        let [settings, plus, shelf, bin] = [
            "open-settings",
            "foot-save-workspace",
            "shelf-row",
            "open-recycle",
        ]
        .map(|id| bounds(cx, id));
        let before = plus.left() - settings.right();
        let after = shelf.left() - plus.right();
        assert!((before - after).abs() < px(2.), "{before:?} and {after:?}");
        assert!(bin.left() >= shelf.right());
        assert_eq!(settings.center().y, bin.center().y, "one row");
        let row = bounds(cx, "sidebar-foot");
        let column = bounds(cx, "sidebar-column");
        assert!(column.bottom() - row.bottom() < crate::theme::s_32());
    }
}

/// A click on another workspace's icon goes to it; what was open is there again on the way back,
/// with the tab that was in front, and the tabs opened since are in it (#1064).
#[gpui::test]
fn a_click_goes_from_one_workspace_to_the_other(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Vertical);
    open(&ws, cx, r"C:\x");
    save_as(cx, "Work");
    save_as(cx, "Home");
    close(&ws, cx, 1);
    open(&ws, cx, r"C:\y");
    open(&ws, cx, r"C:\z");
    ws.update_in(cx, |ws, window, cx| ws.activate(1, window, cx));

    click(cx, &icon("Work"));
    assert_eq!(tabs(&ws, cx), paths(&[r"C:\w", r"C:\x"]));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);
    assert_eq!(
        saved_folders(cx, "Home"),
        paths(&[r"C:\w", r"C:\y", r"C:\z"]),
        "it remembers what was open when it was left"
    );

    click(cx, &icon("Home"));
    assert_eq!(tabs(&ws, cx), paths(&[r"C:\w", r"C:\y", r"C:\z"]));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1, "the tab in front");
    assert_eq!(saved_folders(cx, "Work"), paths(&[r"C:\w", r"C:\x"]));
    assert!(!drawn(cx, "foot-unsaved"), "every tab was in a workspace");
}

/// One that doesn't remember its tabs opens with the tabs it was saved with each time; the ones
/// opened since come back with Ctrl+Shift+T. "Update with current tabs" is in its menu.
#[gpui::test]
fn an_older_workspace_stays_as_it_was_saved(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Vertical);
    save_as(cx, "Old");
    stop_following(cx, "Old");
    save_as(cx, "New");
    click(cx, &icon("Old"));
    open(&ws, cx, r"C:\y");
    click(cx, &icon("New"));
    assert_eq!(saved_folders(cx, "Old"), paths(&[r"C:\w"]), "as saved");
    cx.simulate_keystrokes("ctrl-shift-t");
    refresh(cx);
    assert!(tabs(&ws, cx).contains(&p(r"C:\y")), "not lost");

    side_menus::right_click(cx, &icon("Old"));
    let labels = side_menus::labels(cx).expect("its menu");
    let update = t!("workspaces.update").into_owned();
    assert!(labels.contains(&update), "{labels:?}");
    side_menus::pick(cx, &t!("workspaces.auto"));
    assert!(saved(cx, "Old").expect("saved").auto);
    side_menus::right_click(cx, &icon("Old"));
    let labels = side_menus::labels(cx).expect("its menu");
    assert!(!labels.contains(&update), "it keeps up itself: {labels:?}");
}

/// Tabs that are in no workspace are kept on the way to one, without a question, under an icon of
/// their own; a click on it brings them back with the tab that was in front.
#[gpui::test]
fn tabs_in_no_workspace_are_kept(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Horizontal);
    save_as(cx, "Work");
    save_as(cx, "Home");
    // The one shown deleted: its tabs stay open, in no workspace.
    side_menus::right_click(cx, &icon("Home"));
    side_menus::pick(cx, &t!("workspaces.delete_this"));
    open(&ws, cx, r"C:\x");
    open(&ws, cx, r"C:\y");
    close(&ws, cx, 0);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    refresh(cx);
    assert!(drawn(cx, "foot-unsaved"), "the tabs open now");

    click(cx, &icon("Work"));
    assert_eq!(tabs(&ws, cx), paths(&[r"C:\w"]));
    assert!(drawn(cx, "foot-unsaved"), "kept");
    click(cx, "foot-unsaved");
    assert_eq!(tabs(&ws, cx), paths(&[r"C:\x", r"C:\y"]));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 0);

    // Kept again, deleted from its menu, and back with Undo.
    click(cx, &icon("Work"));
    side_menus::right_click(cx, "foot-unsaved");
    side_menus::pick(cx, &t!("workspaces.delete_unsaved"));
    refresh(cx);
    assert!(!drawn(cx, "foot-unsaved"));
    undo(cx);
    click(cx, "foot-unsaved");
    assert_eq!(tabs(&ws, cx), paths(&[r"C:\x", r"C:\y"]));
}

/// The current workspace's icon, and with the tabs in the sidebar their heading, open the list of
/// all of them: each with its number of tabs, the one shown checked, and saving at the end.
#[gpui::test]
fn the_current_icon_and_the_heading_open_the_list(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Vertical);
    save_as(cx, "Home");
    open(&ws, cx, r"C:\x");
    save_as(cx, "Work");
    assert!(drawn(cx, "tabs-workspace"), "the heading names it");
    for opener in [icon("Work"), "tabs-workspace".to_owned()] {
        click(cx, &opener);
        let labels = side_menus::labels(cx).unwrap_or_else(|| panic!("{opener} opens the list"));
        assert_eq!(labels.len(), 3, "{labels:?}");
        assert!(labels[0].starts_with("Home"), "{labels:?}");
        assert!(labels[1].starts_with("Work"), "{labels:?}");
        assert_eq!(labels[2], t!("workspaces.save_tabs"));
        cx.simulate_keystrokes("escape");
        refresh(cx);
    }
    click(cx, &icon("Work"));
    side_menus::pick_row(cx, 0);
    refresh(cx);
    let shown = ws.update(cx, |ws, cx| ws.shown_workspace_name(cx));
    assert_eq!(shown.as_deref(), Some("Home"));
}

/// Renaming, "Open first when Arke starts" and deleting are in a workspace's menu, and deleting
/// can be undone with the start workspace it was.
#[gpui::test]
fn a_workspaces_menu_changes_it(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Horizontal);
    save_as(cx, "Work");
    save_as(cx, "Home");
    let first = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let store = SettingsStore::global(cx).read(cx);
            store.settings.start_workspace.clone()
        })
    };
    side_menus::right_click(cx, &icon("Work"));
    side_menus::pick(cx, &t!("workspaces.open_first"));
    assert_eq!(first(cx).as_deref(), Some("Work"));

    side_menus::right_click(cx, &icon("Work"));
    side_menus::pick(cx, &t!("workspaces.rename"));
    refresh(cx);
    assert!(workspace_card_shown(cx), "renamed on the card");
    save_workspace_as(cx, "Office");
    refresh(cx);
    assert!(drawn(cx, &icon("Office")) && !drawn(cx, &icon("Work")));
    assert_eq!(first(cx).as_deref(), Some("Office"), "still the first");

    side_menus::right_click(cx, &icon("Office"));
    side_menus::pick(cx, &t!("workspaces.delete_this"));
    refresh(cx);
    assert!(!drawn(cx, &icon("Office")));
    assert_eq!(first(cx), None);
    assert!(!tabs(&ws, cx).is_empty(), "the open tabs stay");
    undo(cx);
    assert!(drawn(cx, &icon("Office")), "back");
    assert_eq!(first(cx).as_deref(), Some("Office"));
}

/// Drags `path` from another program and lets it go on the button `selector`.
fn let_go_on(cx: &mut VisualTestContext, selector: &str, path: &str) {
    let at = bounds(cx, selector).center();
    cx.simulate_event(FileDropEvent::Entered {
        position: at,
        paths: ExternalPaths(vec![p(path)].into()),
    });
    let over = at + point(px(1.), px(0.));
    cx.simulate_event(FileDropEvent::Pending { position: over });
    cx.run_until_parked();
    cx.simulate_event(FileDropEvent::Submit { position: over });
    cx.run_until_parked();
}

/// What a button takes shrinks into its icon, but not when the drop did nothing or is asked about
/// first.
#[gpui::test]
fn what_is_let_go_goes_into_the_icon(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Vertical);
    let landed =
        |cx: &mut VisualTestContext| cx.update(|_, cx| crate::explorer::landed_for_test(cx));
    let_go_on(cx, "shelf-row", r"C:\x\f0.txt");
    assert_eq!(landed(cx).as_deref(), Some("shelf"));
    let_go_on(cx, "shelf-row", r"C:\x\f0.txt");
    assert_eq!(landed(cx), None, "it is on the shelf already");

    change(cx, |st| st.confirm_recycle = true);
    let_go_on(cx, "open-recycle", r"C:\x\f0.txt");
    assert_eq!(landed(cx), None, "asked about first");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    change(cx, |st| st.confirm_recycle = false);
    let_go_on(cx, "open-recycle", r"C:\x\f0.txt");
    assert_eq!(landed(cx).as_deref(), Some("foot-recycle"));
}

/// "+" opens a card over the row with a name to take or type over, and closes it again. It says
/// how many tabs are kept; the choices of icon are folded away until its icon is clicked. A name
/// another workspace has can't be saved, and says so.
#[gpui::test]
fn a_workspace_is_made_on_a_small_card(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Vertical);
    open(&ws, cx, r"C:\x");
    click(cx, "foot-save-workspace");
    let card = bounds(cx, "workspace-card");
    let row = bounds(cx, "sidebar-foot");
    assert!(card.bottom() <= row.top(), "over the row: {card:?} {row:?}");
    assert!((card.left() - row.left()).abs() < px(1.));
    assert!(!drawn(cx, "icon-choice-0"));
    super::screen::connect(cx);
    let says = tn!("workspaces.keeps_tabs", 2_usize).into_owned();
    let read = super::screen::Screen::read(cx);
    let dialog = read.with_role("Dialog").next().expect("the card");
    assert_eq!(dialog.description(), says);
    click(cx, "foot-save-workspace");
    assert!(!workspace_card_shown(cx), "again: closed");
    let names = |cx: &mut VisualTestContext| -> Vec<String> {
        cx.update(|_, cx| {
            let store = WorkspaceStore::global(cx).read(cx);
            let list = store.workspaces().list();
            list.iter().map(|w| w.name.clone()).collect()
        })
    };
    assert_eq!(names(cx), Vec::<String>::new());

    click(cx, "foot-save-workspace");
    cx.simulate_keystrokes("enter");
    refresh(cx);
    let offered = names(cx).pop().expect("the name offered");
    assert!(offered.ends_with("w + 1"), "{offered}");
    let first = saved(cx, &offered).expect("saved");
    assert!(drawn(cx, &icon(&offered)));

    click(cx, "foot-save-workspace");
    save_workspace_as(cx, &offered.to_uppercase());
    assert_eq!(
        workspaces_error(cx),
        Some(t!("workspaces.name_taken").into_owned())
    );
    assert!(workspace_card_shown(cx), "still open");
    click(cx, "workspace-card-icon");
    assert!(drawn(cx, "icon-choice-0"), "the icons to pick from");
    click(cx, "icon-choice-1");
    click(cx, "tag-color-7");
    assert!(workspace_card_shown(cx), "a choice leaves it open");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(!workspace_card_shown(cx));

    // The next one has another color.
    click(cx, "foot-save-workspace");
    save_workspace_as(cx, "Next");
    refresh(cx);
    let next = saved(cx, "Next").expect("saved");
    assert_ne!(next.color(), first.color());
}

/// #2740: an icon or a color picked for a workspace stays when the card is left with a click
/// elsewhere, with Undo; a name typed there doesn't. "Cancel" and Esc keep nothing, and a new
/// workspace isn't made by leaving its card.
#[gpui::test]
fn an_icon_picked_stays_when_the_card_is_left(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Vertical);
    save_as(cx, "Work");
    let look = |cx: &mut VisualTestContext| {
        let saved = saved(cx, "Work").expect("saved");
        (saved.icon.clone(), saved.color())
    };
    let pick = |cx: &mut VisualTestContext| {
        side_menus::right_click(cx, &icon("Work"));
        side_menus::pick(cx, &t!("sidebar.change_icon"));
        refresh(cx);
        click(cx, "icon-choice-2");
        click(cx, "tag-color-7");
        assert!(workspace_card_shown(cx));
    };
    let elsewhere = |cx: &mut VisualTestContext| {
        cx.simulate_click(point(px(900.), px(500.)), Modifiers::default());
        refresh(cx);
        assert!(!workspace_card_shown(cx));
    };
    let before = look(cx);

    pick(cx);
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(!workspace_card_shown(cx));
    assert_eq!(look(cx), before, "Esc");
    pick(cx);
    click(cx, "workspace-card-cancel");
    refresh(cx);
    assert_eq!(look(cx), before, "Cancel");

    pick(cx);
    elsewhere(cx);
    let after = look(cx);
    assert!(matches!(after.0, Some(WorkspaceIcon::Glyph(_))));
    assert_ne!(after.1, before.1);
    undo(cx);
    assert_eq!(look(cx), before, "Undo");

    side_menus::right_click(cx, &icon("Work"));
    side_menus::pick(cx, &t!("workspaces.rename"));
    refresh(cx);
    cx.simulate_input("Office");
    elsewhere(cx);
    assert_eq!(look(cx), before, "still called Work, as it was");

    click(cx, "foot-save-workspace");
    click(cx, "workspace-card-icon");
    click(cx, "icon-choice-2");
    elsewhere(cx);
    let count = cx.update(|_, cx| {
        let store = WorkspaceStore::global(cx).read(cx);
        store.workspaces().list().len()
    });
    assert_eq!(count, 1, "none was made");
}

/// "+" does the same beside the Settings page, with the mouse and with a screen reader.
#[gpui::test]
fn the_card_opens_beside_settings(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Vertical);
    cx.dispatch_action(crate::workspace::OpenSettings);
    refresh(cx);
    click(cx, "foot-save-workspace");
    assert!(workspace_card_shown(cx), "opened with a click");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(!workspace_card_shown(cx));
    super::screen::expand(cx, &t!("workspaces.save_these"));
    refresh(cx);
    assert!(workspace_card_shown(cx), "opened by a screen reader");
}

/// The card opens where its workspaces are drawn: over the row, beside the collapsed sidebar's
/// "+" and under the title row's button, all of it in the window, however low that is.
#[gpui::test]
fn the_card_is_in_the_window(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Horizontal);
    save_as(cx, "Work");
    let card = |cx: &mut VisualTestContext| {
        super::tabs::open_workspace_card(cx);
        click(cx, "workspace-card-icon");
        let card = bounds(cx, "workspace-card");
        let window = cx.update(|window, _| window.viewport_size());
        assert!(card.left() >= px(0.) && card.right() <= window.width);
        assert!(
            card.top() >= px(0.) && card.bottom() <= window.height,
            "{card:?}"
        );
        assert!(drawn(cx, "workspace-card-done"));
        cx.simulate_keystrokes("escape");
        refresh(cx);
        card
    };
    card(cx);
    cx.simulate_resize(size(px(700.), px(300.)));
    refresh(cx);
    card(cx);
    cx.simulate_resize(size(px(1300.), px(800.)));
    change(cx, |st| st.sidebar_collapsed = true);
    let column = bounds(cx, "sidebar-column").right();
    assert!(card(cx).left() > px(0.) && column < px(100.));
}

/// With more icons than there is room for, a window that opens on tabs in no workspace shows the
/// icon for those, the last one.
#[gpui::test]
fn the_icon_of_what_is_shown_is_in_view_from_the_start(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Horizontal);
    change(cx, |st| st.set_hidden(SidebarSection::Shelf, false));
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(
                |w| {
                    for ix in 0..12 {
                        w.save(&format!("W{ix}"), Vec::new(), 0).expect("saved");
                    }
                },
                cx,
            );
        });
    });
    refresh(cx);
    let row = bounds(cx, "foot-workspaces");
    let unsaved = bounds(cx, "foot-unsaved");
    assert!(
        unsaved.right() <= row.right() + px(3.),
        "{unsaved:?} {row:?}"
    );
}

/// The command and "More workspaces…" list the workspaces, with the one shown first among them.
#[gpui::test]
fn the_command_lists_the_workspaces(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Horizontal);
    cx.dispatch_action(OpenWorkspaces);
    refresh(cx);
    let empty = side_menus::labels(cx).expect("a list without any too");
    assert_eq!(empty, [t!("workspaces.save_tabs").into_owned()]);
    cx.simulate_keystrokes("escape");
    refresh(cx);
    save_as(cx, "Work");
    cx.dispatch_action(OpenWorkspaces);
    refresh(cx);
    let listed = side_menus::labels(cx).expect("the list");
    assert_eq!(listed[0], "Work", "{listed:?}");
}

/// A picture let go on a workspace's icon becomes it: the file stays where it is, and Undo brings
/// the letter back. A folder isn't taken.
#[gpui::test]
fn a_picture_dropped_on_a_workspace_becomes_its_icon(cx: &mut TestAppContext) {
    let fs = folders();
    let logo = r"C:\w\logo.svg";
    fs.set_content(
        logo,
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="red"/></svg>"#
            .to_vec(),
    );
    let (_ws, cx) = window_on(cx, Arc::clone(&fs), TabLayout::Horizontal);
    save_as(cx, "Work");
    let drop_on = |cx: &mut VisualTestContext, path: &str| let_go_on(cx, &icon("Work"), path);
    drop_on(cx, r"C:\w\notes");
    refresh(cx);
    assert!(saved(cx, "Work").expect("saved").icon.is_none());

    drop_on(cx, logo);
    let deadline = Instant::now() + Duration::from_secs(20);
    while saved(cx, "Work").expect("saved").icon.is_none() {
        assert!(Instant::now() < deadline, "the picture was never read");
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    let kept = saved(cx, "Work").expect("saved").icon;
    assert!(matches!(kept, Some(WorkspaceIcon::Picture(_))));
    refresh(cx);
    undo(cx);
    assert!(saved(cx, "Work").expect("saved").icon.is_none());
}

/// Everything in the row is reached with the arrows: down from the tabs to the row, then left and
/// right along it; Enter goes to a workspace, and the menu key opens its menu.
#[gpui::test]
fn the_row_is_walked_with_the_keyboard(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Vertical);
    save_as(cx, "Work");
    open(&ws, cx, r"C:\x");
    save_as(cx, "Home");
    let press = |cx: &mut VisualTestContext, keys: &str| {
        cx.simulate_keystrokes(keys);
        refresh(cx);
    };
    let at = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).cursor())
            .unwrap_or_default()
    };
    press(cx, "f6");
    press(cx, "end");
    assert_eq!(at(cx), "recycle", "the last stop");
    let mut seen = vec![at(cx)];
    for _ in 0..5 {
        press(cx, "left");
        seen.push(at(cx));
    }
    assert_eq!(
        seen,
        [
            "recycle",
            "shelf",
            "workspace-save",
            "workspace:Home",
            "workspace:Work",
            "settings"
        ]
    );
    press(cx, "right");
    press(cx, "enter");
    let shown = ws.update(cx, |ws, cx| ws.shown_workspace_name(cx));
    assert_eq!(shown.as_deref(), Some("Work"));
    assert_eq!(tabs(&ws, cx), paths(&[r"C:\w"]));
}

/// The icons' names and which one is shown are read by a screen reader.
#[gpui::test]
fn a_screen_reader_reads_the_row(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Horizontal);
    save_as(cx, "Work");
    save_as(cx, "Home");
    let held = vec![(p(r"C:\w\f0"), false), (p(r"C:\w\f1"), false)];
    cx.update(|_, cx| {
        crate::shelf::ShelfStore::global(cx).update(cx, |s, cx| s.add(held, cx));
    });
    refresh(cx);
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let selected = |name: &str| {
        let button = screen
            .with_role("Button")
            .find(|n| n.label() == name)
            .unwrap_or_else(|| panic!("no button {name}"));
        button.json()["aria"]["selected"].as_bool() == Some(true)
    };
    assert!(selected("Home") && !selected("Work"));
    for name in [
        t!("settings.title").into_owned(),
        t!("workspaces.save_these").into_owned(),
        crate::a11y::item_label(&t!("shelf.title"), &["2".to_owned()]),
        t!("recycle.title").into_owned(),
    ] {
        assert!(!selected(&name));
    }
}

/// More workspaces than fit scroll between Settings and the Shelf, which stay where they are; the
/// one shown comes into view.
#[gpui::test]
fn many_workspaces_scroll_in_the_row(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Horizontal);
    let before = (bounds(cx, "open-settings"), bounds(cx, "shelf-row"));
    for ix in 0..16 {
        save_as(cx, &format!("W{ix}"));
    }
    let after = (bounds(cx, "open-settings"), bounds(cx, "shelf-row"));
    assert_eq!(before, after);
    let room = bounds(cx, "foot-workspaces");
    assert!(room.right() <= after.1.left(), "{room:?}");
    let shown = bounds(cx, &icon("W15"));
    assert!(
        shown.left() >= room.left() - px(1.) && shown.right() <= room.right() + px(1.),
        "{shown:?} in {room:?}"
    );
}

/// A saved workspace with a pinned tab opens in its order while the window has that tab pinned.
#[gpui::test]
fn a_pinned_tab_leaves_the_others_in_order(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Horizontal);
    for path in [r"C:\x", r"C:\y"] {
        open(&ws, cx, path);
    }
    ws.update(cx, |ws, cx| ws.toggle_pin(0, cx));
    refresh(cx);
    let before = tabs(&ws, cx);
    save_as(cx, "Work");
    open(&ws, cx, r"C:\x");
    save_as(cx, "Home");
    for name in ["Work", "Home", "Work"] {
        click(cx, &icon(name));
    }
    assert_eq!(tabs(&ws, cx), before);
}

/// A screen reader hears which workspace is shown.
#[gpui::test]
fn the_workspace_shown_reads_as_pressed(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Horizontal);
    save_as(cx, "Work");
    open(&ws, cx, r"C:\x");
    save_as(cx, "Home");
    for (shown, other) in [("Work", "Home"), ("Home", "Work")] {
        click(cx, &icon(shown));
        let screen = screen::Screen::read(cx);
        let state = |name: &str| {
            let button = screen.in_order().into_iter();
            let mut button = button.filter(|n| n.made_as("foot-workspace") && n.label() == name);
            button.next().and_then(|n| n.toggled().map(str::to_owned))
        };
        assert_eq!(state(shown).as_deref(), Some("True"), "{shown}");
        assert_eq!(state(other).as_deref(), Some("False"), "{other}");
    }
}

/// Collapsed to icons, the same buttons are one above the other at the sidebar's foot, under the
/// places.
#[gpui::test]
fn the_collapsed_sidebar_stacks_the_row(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx, TabLayout::Vertical);
    save_as(cx, "Work");
    open(&ws, cx, r"C:\x");
    save_as(cx, "Home");
    cx.dispatch_action(crate::workspace::ToggleSidebar);
    refresh(cx);
    let names = [
        "Work".to_owned(),
        "Home".to_owned(),
        t!("shelf.title").into_owned(),
        t!("recycle.title").into_owned(),
    ];
    let rows: Vec<Bounds<Pixels>> = names
        .iter()
        .map(|name| bounds(cx, &format!("rail {name}")))
        .collect();
    for pair in rows.windows(2) {
        assert_eq!(pair[0].left(), pair[1].left(), "one column");
        assert!(pair[0].bottom() <= pair[1].top(), "in the row's order");
    }
    click(cx, "rail Work");
    let shown = ws.update(cx, |ws, cx| ws.shown_workspace_name(cx));
    assert_eq!(shown.as_deref(), Some("Work"));
}

/// The Shelf opens over the row and the list above gives way: the row stays, and so does the list
/// of files. Hidden, its button goes.
#[gpui::test]
fn the_shelf_opens_over_the_row(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Vertical);
    let row = bounds(cx, "sidebar-foot");
    click(cx, "shelf-row");
    let panel = bounds(cx, "shelf-card");
    assert_eq!(bounds(cx, "sidebar-foot"), row);
    assert!(panel.bottom() <= row.top());
    assert!(panel.right() <= bounds(cx, "sidebar-column").right());
    click(cx, "shelf-row");
    assert!(!drawn(cx, "shelf-card"));
    change(cx, |st| st.set_hidden(SidebarSection::Shelf, true));
    assert!(!drawn(cx, "shelf-row") && drawn(cx, "open-recycle"));
}

/// The icons and the colors to pick from are walked with the arrows, starting on what the
/// workspace has, and Enter gives it both.
#[gpui::test]
fn an_icon_is_picked_with_the_keyboard(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx, TabLayout::Horizontal);
    save_as(cx, "Work");
    let open_picker = |cx: &mut VisualTestContext| {
        side_menus::right_click(cx, &icon("Work"));
        side_menus::pick(cx, &t!("sidebar.change_icon"));
        refresh(cx);
        assert!(drawn(cx, "icon-choice-0"), "the icons to pick from");
    };
    let enter = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("enter");
        super::dialog_keys::release(cx, "enter");
        refresh(cx);
    };
    super::screen::connect(cx);
    open_picker(cx);
    cx.simulate_keystrokes("right right");
    refresh(cx);
    let on = super::screen::Screen::read(cx)
        .focused()
        .map(|n| n.label().to_owned());
    assert_eq!(on, Some(t!("home.title").into_owned()), "read by its name");
    let color = saved(cx, "Work").expect("saved").color();
    enter(cx);
    let second = saved(cx, "Work").expect("saved");
    assert!(matches!(second.icon, Some(WorkspaceIcon::Glyph(_))));
    assert_eq!(second.color(), color);
    assert!(!drawn(cx, "icon-choice-0"), "Enter closes it");
    // Opened again it is on that one: one to the left is the one before. The colors are the stop
    // before the icons.
    open_picker(cx);
    cx.simulate_keystrokes("left shift-tab right tab");
    enter(cx);
    let first = saved(cx, "Work").expect("saved");
    assert_eq!(first.icon, Some(WorkspaceIcon::Dot));
    assert_ne!(first.color(), color);
    undo(cx);
    let back = saved(cx, "Work").expect("saved");
    assert_eq!((back.color(), back.icon), (second.color(), second.icon));
    open_picker(cx);
    cx.simulate_keystrokes("left escape");
    refresh(cx);
    assert!(!drawn(cx, "icon-choice-0"));
    assert_eq!(saved(cx, "Work").expect("saved").color(), color);
}
