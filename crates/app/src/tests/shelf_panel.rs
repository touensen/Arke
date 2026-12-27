// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the Shelf's card in the sidebar (selecting, dragging, copying, opening, the
//! keyboard), for the tab that lists the shelf, and for the hint a drag gets.

use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};

use super::*;
use crate::settings::{Session, SessionPage, SettingsStore, SidebarSection};
use crate::shelf::ShelfStore;

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

/// `C:\one` with four files, `C:\two` with a folder and a file, and an empty `C:\dest`.
fn folders() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let files = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|name| file(name, 1));
    fs.insert_dir(r"C:\one", files.to_vec());
    fs.insert_dir(r"C:\two", vec![dir("sub"), file("e.txt", 1)]);
    fs.insert_dir(r"C:\two\sub", vec![]);
    fs.insert_dir(r"C:\dest", vec![]);
    fs
}

fn put_on_shelf(cx: &mut VisualTestContext, items: &[(&str, bool)]) {
    let items: Vec<(PathBuf, bool)> = items
        .iter()
        .map(|(path, is_dir)| (p(path), *is_dir))
        .collect();
    cx.update(|_, cx| ShelfStore::global(cx).update(cx, |s, cx| s.add(items, cx)));
    cx.run_until_parked();
}

/// A window at `start` with `held` on the shelf and the card open under the Shelf's row, which has
/// the sidebar's list to itself.
fn open_card<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    shell: Arc<FakeShell>,
    start: &str,
    held: &[(&str, bool)],
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let (ws, cx) = setup_workspace_with(cx, fs, shell, start);
    screen::connect(cx);
    let view = active(&ws, cx);
    wait_until(cx, &view, "load", loaded(start));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    for section in [
                        SidebarSection::Favorites,
                        SidebarSection::ThisPc,
                        SidebarSection::Network,
                    ] {
                        st.set_hidden(section, true);
                    }
                },
                cx,
            );
        });
    });
    put_on_shelf(cx, held);
    click_drawn(cx, "shelf-row");
    redraw(cx);
    assert!(cx.debug_bounds("shelf-card").is_some(), "the card is open");
    (ws, cx)
}

const FOUR: [(&str, bool); 4] = [
    (r"C:\one\a.txt", false),
    (r"C:\one\b.txt", false),
    (r"C:\one\c.txt", false),
    (r"C:\one\d.txt", false),
];

fn active(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Explorer> {
    ws.update(cx, |ws, _| ws.active_view().clone())
}

/// Draws the window until an opening card has its full height.
fn redraw(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// The items on the card, as a screen reader reads them, with whether each is selected.
fn items_read(cx: &mut VisualTestContext) -> Vec<(String, bool)> {
    screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|n| n.made_as("shelf-item"))
        .map(|n| (n.label().to_owned(), n.selected() == Some(true)))
        .collect()
}

/// The names of the items selected on the card.
fn picked(cx: &mut VisualTestContext) -> Vec<String> {
    items_read(cx)
        .into_iter()
        .filter(|(_, selected)| *selected)
        .map(|(label, _)| label.split(',').next().unwrap_or_default().to_owned())
        .collect()
}

/// The names of what is on the shelf.
fn held(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        let shelf = ShelfStore::global(cx).read(cx).shelf();
        let name = |path: &Path| arke_core::path::shown_name(path);
        shelf.items().iter().map(|i| name(&i.path)).collect()
    })
}

fn double_click(cx: &mut VisualTestContext, selector: &'static str) {
    click_drawn(cx, selector);
    let at = cx.debug_bounds(selector).expect("still drawn").center();
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
}

/// Drags what is drawn as `from` onto what is drawn as `to`.
fn drag(cx: &mut VisualTestContext, from: &'static str, to: &'static str) {
    let start = cx.debug_bounds(from).expect("drawn").center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for at in [
        start + point(px(12.), px(4.)),
        cx.debug_bounds(to).expect("drawn").center(),
    ] {
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
    }
    let end = cx.debug_bounds(to).expect("drawn").center();
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// A click selects one item, Ctrl adds and takes away, Shift selects up to it, Ctrl+A all; Esc
/// and a click beside the items clear the selection.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn items_select_as_in_the_file_list(cx: &mut TestAppContext) {
    let (_ws, cx) = open_card(cx, folders(), Arc::default(), r"C:\dest", &FOUR);
    assert_eq!(picked(cx), Vec::<String>::new());

    click_drawn(cx, "shelf-item:b.txt");
    assert_eq!(picked(cx), ["b.txt"]);
    click_drawn_with(cx, "shelf-item:d.txt", Modifiers::control());
    assert_eq!(picked(cx), ["b.txt", "d.txt"]);
    // With Ctrl, letting go takes a selected one out again.
    click_drawn_with(cx, "shelf-item:b.txt", Modifiers::control());
    assert_eq!(picked(cx), ["d.txt"]);

    click_drawn(cx, "shelf-item:a.txt");
    click_drawn_with(cx, "shelf-item:c.txt", Modifiers::shift());
    assert_eq!(picked(cx), ["a.txt", "b.txt", "c.txt"]);
    // A plain click on one of them leaves only it.
    click_drawn(cx, "shelf-item:b.txt");
    assert_eq!(picked(cx), ["b.txt"]);

    cx.simulate_keystrokes("escape");
    assert_eq!(picked(cx), Vec::<String>::new());
    click_drawn(cx, "shelf-item:b.txt");
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(picked(cx).len(), 4);
    click_drawn(cx, "shelf-count");
    assert_eq!(picked(cx), Vec::<String>::new());
}

/// The selection is kept by path: it stays as other items come and go, and forgets one that
/// leaves.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_selection_forgets_what_leaves_the_shelf(cx: &mut TestAppContext) {
    let (_ws, cx) = open_card(cx, folders(), Arc::default(), r"C:\dest", &FOUR);
    click_drawn(cx, "shelf-item:b.txt");
    click_drawn_with(cx, "shelf-item:c.txt", Modifiers::control());
    let take_off = |cx: &mut VisualTestContext, path: &str| {
        let path = p(path);
        cx.update(|_, cx| ShelfStore::global(cx).update(cx, |s, cx| s.remove(&path, cx)));
        cx.run_until_parked();
    };
    take_off(cx, r"C:\one\a.txt");
    assert_eq!(picked(cx), ["b.txt", "c.txt"]);
    take_off(cx, r"C:\one\b.txt");
    assert_eq!(picked(cx), ["c.txt"]);
}

/// Copy and Move take the selected items, or all of them when none is; what was copied stays on
/// the shelf and what was moved leaves it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn copy_and_move_take_the_selected_items(cx: &mut TestAppContext) {
    let fs = folders();
    let shell = Arc::new(FakeShell::default());
    let moved_fs = Arc::clone(&fs);
    *shell.on_op.lock() = Some(Box::new(move |op| {
        if let FileOp::Move { sources, .. } = op {
            for path in sources {
                let name = path.file_name().unwrap().to_str().unwrap();
                moved_fs.remove(path.parent().unwrap(), name);
            }
        }
    }));
    let (_ws, cx) = open_card(cx, fs, Arc::clone(&shell), r"C:\dest", &FOUR);

    click_drawn(cx, "shelf-item:b.txt");
    click_drawn_with(cx, "shelf-item:d.txt", Modifiers::control());
    click_drawn(cx, "shelf-copy-here");
    wait_shell_in(cx, "copy", || shell.ops().len() == 1);
    assert_eq!(
        shell.ops()[0],
        FileOp::Copy {
            sources: vec![p(r"C:\one\b.txt"), p(r"C:\one\d.txt")],
            dest: p(r"C:\dest"),
        }
    );
    assert_eq!(held(cx).len(), 4, "copied items stay");
    assert_eq!(picked(cx), ["b.txt", "d.txt"], "still selected");

    click_drawn(cx, "shelf-item:a.txt");
    click_drawn(cx, "shelf-move-here");
    wait_shell_in(cx, "move", || shell.ops().len() == 2);
    assert_eq!(
        shell.ops()[1],
        FileOp::Move {
            sources: vec![p(r"C:\one\a.txt")],
            dest: p(r"C:\dest"),
        }
    );
    wait_screen(cx, "the moved item leaves", |cx| held(cx).len() == 3);

    // The moved one was the selection: nothing is selected now, so all of them go.
    click_drawn(cx, "shelf-copy-here");
    wait_shell_in(cx, "copy all", || shell.ops().len() == 3);
    assert_eq!(
        shell.ops()[2],
        FileOp::Copy {
            sources: vec![p(r"C:\one\b.txt"), p(r"C:\one\c.txt"), p(r"C:\one\d.txt")],
            dest: p(r"C:\dest"),
        }
    );
}

/// A drag of a selected item takes all the selected ones; one of an item that isn't selected
/// takes that one alone. Both copy.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drag_takes_the_selected_items(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = open_card(cx, folders(), Arc::clone(&shell), r"C:\two", &FOUR);
    click_drawn(cx, "shelf-item:a.txt");
    click_drawn_with(cx, "shelf-item:c.txt", Modifiers::control());
    drag(cx, "shelf-item:c.txt", "name:sub");
    wait_shell_in(cx, "both", || shell.ops().len() == 1);
    assert_eq!(
        shell.ops()[0],
        FileOp::Copy {
            sources: vec![p(r"C:\one\a.txt"), p(r"C:\one\c.txt")],
            dest: p(r"C:\two\sub"),
        }
    );

    drag(cx, "shelf-item:b.txt", "name:sub");
    wait_shell_in(cx, "one", || shell.ops().len() == 2);
    assert_eq!(
        shell.ops()[1],
        FileOp::Copy {
            sources: vec![p(r"C:\one\b.txt")],
            dest: p(r"C:\two\sub"),
        }
    );
    assert_eq!(held(cx).len(), 4, "the shelf keeps them");
}

/// A double-click opens a file with its program, and a folder in the active tab; the card stays
/// open while the folder changes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_double_click_opens_the_item(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let items = [(r"C:\one\a.txt", false), (r"C:\two\sub", true)];
    let (ws, cx) = open_card(cx, folders(), Arc::clone(&shell), r"C:\dest", &items);
    let view = active(&ws, cx);

    double_click(cx, "shelf-item:a.txt");
    wait_shell_in(cx, "opened", || !shell.opened.lock().is_empty());
    assert_eq!(*shell.opened.lock(), [p(r"C:\one\a.txt")]);

    past_double_click_time(cx);
    double_click(cx, "shelf-item:sub");
    wait_until(cx, &view, "the folder", loaded(r"C:\two\sub"));
    redraw(cx);
    assert!(cx.debug_bounds("shelf-card").is_some(), "still open");
}

/// The arrows go over the items, Space and Shift with the arrows select, Delete takes them off
/// the shelf and nothing else, and each reads its name, folder and state.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_items_work_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::workspace::ShowShelf;
    let fs = folders();
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = open_card(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\dest", &FOUR);
    let cursor = |cx: &mut VisualTestContext| {
        let screen = screen::Screen::read(cx);
        screen.focused().map(|n| n.label().to_owned())
    };
    cx.dispatch_action(ShowShelf);
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(cursor(cx).as_deref(), Some("a.txt, one"), "on the first");
    // From any button of the row under the card, Up goes to its last item.
    for button in ["end", "end left left"] {
        cx.simulate_keystrokes(button);
        assert!(!cursor(cx).unwrap_or_default().contains(".txt"));
        cx.simulate_keystrokes("up");
        assert_eq!(cursor(cx).as_deref(), Some("d.txt, one"));
    }
    cx.simulate_keystrokes("up up up");
    assert_eq!(cursor(cx).as_deref(), Some("a.txt, one"));
    cx.simulate_keystrokes("down");
    assert_eq!(cursor(cx).as_deref(), Some("b.txt, one"));
    assert_eq!(picked(cx), Vec::<String>::new(), "the arrows only move");
    cx.simulate_keystrokes("space");
    assert_eq!(picked(cx), ["b.txt"]);
    cx.simulate_keystrokes("shift-down");
    assert_eq!(cursor(cx).as_deref(), Some("c.txt, one"));
    assert_eq!(picked(cx), ["b.txt", "c.txt"]);

    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    assert_eq!(held(cx), ["a.txt", "d.txt"]);
    assert_eq!(
        cursor(cx).as_deref(),
        Some("d.txt, one"),
        "on what took their place"
    );
    assert!(shell.ops().is_empty(), "no file was touched");

    // One that is gone from its folder says so.
    fs.remove(Path::new(r"C:\one"), "d.txt");
    let view = active(&ws, cx);
    view.update(cx, |v, cx| {
        let fs: Arc<dyn arke_core::Fs> = Arc::clone(&v.services.fs);
        ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
    });
    let gone = format!("d.txt, one, {}", t!("shelf.missing_short"));
    wait_screen(cx, "marked missing", |cx| {
        items_read(cx).iter().any(|(label, _)| *label == gone)
    });

    // The list and the buttons have names.
    let screen = screen::Screen::read(cx);
    let title = t!("shelf.title").into_owned();
    assert!(screen.with_role("ListBox").any(|n| n.label() == title));
    for name in [
        t!("shelf.open_tab"),
        t!("shelf.close"),
        t!("op.copy"),
        t!("op.move"),
    ] {
        assert_eq!(screen.named(&name).role(), "Button", "{name}");
    }
}

/// With no folder in the tab to copy into, the card says so and its buttons do nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_page_has_nowhere_to_copy_to(cx: &mut TestAppContext) {
    use crate::workspace::OpenSettings;
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = open_card(cx, folders(), Arc::clone(&shell), r"C:\dest", &FOUR);
    cx.dispatch_action(OpenSettings);
    cx.run_until_parked();
    redraw(cx);
    click_drawn(cx, "shelf-copy-here");
    assert!(shell.ops().is_empty());
}

/// Every hit of the tab that lists the shelf, by its whole path.
fn listed(cx: &mut VisualTestContext, view: &Entity<Explorer>, want: &[&str]) {
    wait_until(cx, view, "the shelf's items", |v| final_hits(v) == want);
}

/// The tab is where many items are looked through: it lists them all, past what a search shows.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tab_lists_every_item_of_a_full_shelf(cx: &mut TestAppContext) {
    const ITEMS: usize = arke_core::search::MAX_HITS + 100;
    let fs = folders();
    let names: Vec<String> = (0..ITEMS).map(|n| format!("{n}.txt")).collect();
    fs.insert_dir(r"C:\many", names.iter().map(|name| file(name, 1)).collect());
    let paths: Vec<String> = names
        .iter()
        .map(|name| format!(r"C:\many\{name}"))
        .collect();
    let items: Vec<(&str, bool)> = paths.iter().map(|path| (path.as_str(), false)).collect();
    let (ws, cx) = open_card(cx, fs, Arc::default(), r"C:\dest", &items);
    click_drawn(cx, "shelf-open-tab");
    let view = active(&ws, cx);
    wait_until(cx, &view, "all of the shelf's items", |v| {
        final_hits(v).len() == ITEMS
    });
}

/// "Open as a tab" lists the items with their folders, once per window. Delete there takes them
/// off the shelf and leaves the files; the list follows the shelf.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tab_lists_the_shelf(cx: &mut TestAppContext) {
    let fs = folders();
    let shell = Arc::new(FakeShell::default());
    let items = [
        (r"C:\two\e.txt", false),
        (r"C:\one\a.txt", false),
        (r"C:\one\gone.txt", false),
    ];
    let (ws, cx) = open_card(cx, fs, Arc::clone(&shell), r"C:\dest", &items);
    click_drawn(cx, "shelf-open-tab");
    let view = active(&ws, cx);
    // In the shelf's order; an item that isn't there is left out.
    listed(cx, &view, &[r"C:\two\e.txt", r"C:\one\a.txt"]);
    redraw(cx);
    assert!(
        cx.debug_bounds(r"location:C:\one\a.txt").is_some(),
        "with where it is"
    );
    let title = t!("shelf.title").into_owned();
    assert_eq!(tab_names(cx).len(), 2);
    assert!(tab_names(cx).contains(&title));

    // It has no folder: there is nowhere to copy to.
    click_drawn(cx, "shelf-copy-here");
    assert!(shell.ops().is_empty());

    // What comes onto the shelf shows.
    put_on_shelf(cx, &[(r"C:\two\sub", true)]);
    listed(
        cx,
        &view,
        &[r"C:\two\e.txt", r"C:\one\a.txt", r"C:\two\sub"],
    );

    click_drawn(cx, "name:a.txt");
    cx.simulate_keystrokes("delete");
    listed(cx, &view, &[r"C:\two\e.txt", r"C:\two\sub"]);
    assert_eq!(held(cx), ["e.txt", "gone.txt", "sub"]);
    assert_eq!(
        view.update(cx, |v, _| v.notice.text.clone()),
        Some(tn!("shelf.taken_off", 1).into_owned())
    );
    click_drawn(cx, "name:sub");
    cx.simulate_keystrokes("shift-delete");
    listed(cx, &view, &[r"C:\two\e.txt"]);
    assert!(shell.ops().is_empty(), "the files stay");

    // Asked for again, from another tab: the same one.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    assert_ne!(active(&ws, cx), view);
    click_drawn(cx, "shelf-open-tab");
    assert_eq!(active(&ws, cx), view);
    assert_eq!(tab_names(cx).len(), 2);
}

/// The tab comes back with the session, and is saved again as what it is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_tab_comes_back_with_the_session(cx: &mut TestAppContext) {
    cx.update(|cx| {
        ShelfStore::global(cx).update(cx, |s, cx| s.add([(p(r"C:\one\a.txt"), false)], cx));
    });
    let mut shelf = saved_tab(r"C:\one", false);
    shelf.page = Some(SessionPage::Shelf);
    let session = Session {
        workspace: None,
        split: None,
        tabs: vec![saved_tab(r"C:\dest", false), shelf],
        active: 1,
        other: serde_json::Map::new(),
    };
    let (ws, cx) = cold_window(cx, folders(), session, Instant::now(), None);
    let view = active(&ws, cx);
    listed(cx, &view, &[r"C:\one\a.txt"]);
    let pages = ws.update(cx, |ws, cx| {
        let tabs = ws.session_snapshot(cx).tabs;
        tabs.iter().map(|t| t.page).collect::<Vec<_>>()
    });
    assert_eq!(pages, [None, Some(SessionPage::Shelf)]);
}

/// A window has one tab for the shelf: closed with a folder beside it and reopened while there is
/// another, the tab comes back on its folders.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_reopened_shelf_tab_is_the_only_one(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = open_card(cx, folders(), shell, r"C:\dest", &FOUR);
    // How many panes each tab has, and which of the shown tab's list the shelf.
    let panes = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| {
            let tabs = ws.session_snapshot(cx).tabs;
            let shown = ws.pane_views();
            (
                tabs.iter().map(|t| t.panes.len()).collect::<Vec<_>>(),
                (shown.iter().map(|v| v.read(cx).shows_shelf())).collect::<Vec<_>>(),
            )
        })
    };
    click_drawn(cx, "shelf-open-tab");
    assert_eq!(panes(cx), (vec![1, 1], vec![true]));
    active(&ws, cx).update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    redraw(cx);
    assert_eq!(panes(cx), (vec![1, 2], vec![true, false]));
    ws.update_in(cx, |ws, window, cx| ws.close_tab(1, window, cx));
    redraw(cx);
    click_drawn(cx, "shelf-open-tab");
    assert_eq!(panes(cx), (vec![1, 1], vec![true]));
    cx.simulate_keystrokes("ctrl-shift-t");
    redraw(cx);
    let (tabs, shown) = panes(cx);
    assert_eq!(tabs.iter().sum::<usize>(), 4, "both its folders are back");
    assert_eq!(shown, [false, false], "the list stays in its tab");
}

/// Drags `a.txt` about in its list and lets it rest there, then lets go of it where it is.
fn rest_a_drag(cx: &mut VisualTestContext) {
    let start = name_at(cx, "name:a.txt");
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for by in [12., 24.] {
        cx.simulate_mouse_move(
            start + point(px(by), px(0.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        cx.run_until_parked();
    }
    cx.update(|_, cx| assert!(cx.has_active_drag()));
    cx.executor().advance_clock(crate::spring::SPRING_DELAY);
    cx.run_until_parked();
    let end = start + point(px(24.), px(0.));
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    redraw(cx);
}

/// A drag that rests is told of the shelf three times in all, and never once it was used.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drag_is_told_of_the_shelf_three_times(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, folders(), r"C:\one");
    let view = active(&ws, cx);
    wait_until(cx, &view, "load", loaded(r"C:\one"));
    let mut told = Vec::new();
    for _ in 0..4 {
        rest_a_drag(cx);
        told.push(session_state(cx).shelf_hints);
    }
    assert_eq!(told, [1, 2, 3, 3]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_used_shelf_is_not_hinted_at(cx: &mut TestAppContext) {
    use crate::session_state::SHELF_HINTS_MAX;
    let (ws, cx) = setup_workspace(cx, folders(), r"C:\one");
    let view = active(&ws, cx);
    wait_until(cx, &view, "load", loaded(r"C:\one"));
    rest_a_drag(cx);
    assert_eq!(session_state(cx).shelf_hints, 1);
    put_on_shelf(cx, &[(r"C:\one\b.txt", false)]);
    assert_eq!(session_state(cx).shelf_hints, SHELF_HINTS_MAX);
    // Emptied again, it stays untold.
    cx.update(|_, cx| ShelfStore::global(cx).update(cx, ShelfStore::clear));
    rest_a_drag(cx);
    assert_eq!(session_state(cx).shelf_hints, SHELF_HINTS_MAX);
}

/// An open card's buttons and the empty card: closing hides it, and empty it only says what it is
/// for.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_empty_card_says_what_it_is_for(cx: &mut TestAppContext) {
    let (_ws, cx) = open_card(cx, folders(), Arc::default(), r"C:\dest", &[]);
    for part in [
        "shelf-list",
        "shelf-target",
        "shelf-open-tab",
        "shelf-copy-here",
    ] {
        assert!(cx.debug_bounds(part).is_none(), "{part}");
    }
    click_drawn(cx, "shelf-close");
    redraw(cx);
    assert!(cx.debug_bounds("shelf-card").is_none(), "closed");
}
