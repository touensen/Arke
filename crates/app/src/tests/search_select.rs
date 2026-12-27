// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for selecting in search results (#413, `explorer/search_select.rs`): Ctrl+A,
//! Ctrl and Shift clicks and keys, the marquee, and the actions on a selection from several
//! folders (delete, copy, the menu, the shelf, drag); and for opening a hit's folder from its
//! Location (#398).

use gpui::{Modifiers, MouseButton, point, px};

use super::*;
use crate::shelf::ShelfStore;

/// Opens `C:\s` on `fs`, searches its subfolders for `query` and waits for `count` hits, then
/// sorts them by name so they are in a known order.
fn search<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    shell: Arc<FakeShell>,
    query: &str,
    count: usize,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let (view, cx) = setup(cx, fs, shell, r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input(query);
    wait_until(cx, &view, "search results", |v| {
        final_hits(v).len() == count
    });
    view.update(cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Name, cx);
    });
    cx.run_until_parked();
    (view, cx)
}

/// Four hits with different names, in three folders: by name `a\alpha_x.txt`, `b\beta_x.txt`,
/// `b\deep\delta_x.txt`, `gamma_x.txt`.
fn four_hits() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\s",
        vec![
            dir("a"),
            dir("b"),
            file("gamma_x.txt", 1),
            file("other.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\s\a", vec![file("alpha_x.txt", 1)]);
    fs.insert_dir(r"C:\s\b", vec![dir("deep"), file("beta_x.txt", 1)]);
    fs.insert_dir(r"C:\s\b\deep", vec![file("delta_x.txt", 1)]);
    fs
}

const ALPHA: &str = r"a\alpha_x.txt";
const BETA: &str = r"b\beta_x.txt";
const DELTA: &str = r"b\deep\delta_x.txt";
const GAMMA: &str = "gamma_x.txt";

/// The same name in two folders, and one more hit: `docs\report.txt`, `notes\report.txt`,
/// `report_top.txt`.
fn same_names() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\s",
        vec![dir("docs"), dir("notes"), file("report_top.txt", 1)],
    );
    fs.insert_dir(r"C:\s\docs", vec![file("report.txt", 1)]);
    fs.insert_dir(r"C:\s\notes", vec![file("report.txt", 1)]);
    fs
}

/// The two `report.txt` from [`same_names`].
fn both_reports() -> Vec<PathBuf> {
    vec![
        PathBuf::from(r"C:\s\docs\report.txt"),
        PathBuf::from(r"C:\s\notes\report.txt"),
    ]
}

/// The selected hits (`rel`) in list order.
fn selected(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.update(cx, |v, _| {
        v.selected_hits()
            .iter()
            .map(|(_, hit)| hit.rel.to_string())
            .collect()
    })
}

/// `paths` in a known order.
fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort();
    paths
}

/// Where hit `rel` is in the list.
fn hit_index(view: &Entity<Explorer>, cx: &mut VisualTestContext, rel: &str) -> usize {
    view.update(cx, |v, _| final_hits(v))
        .iter()
        .position(|h| h == rel)
        .expect("listed")
}

/// A click on what `selector` names (drawn in the last frame), with `m` held.
fn click(cx: &mut VisualTestContext, selector: &'static str, m: Modifiers) {
    let at = name_at(cx, selector);
    cx.simulate_click(at, m);
}

/// Selects both `report.txt` of [`same_names`] by their Location: a click, then Ctrl+click.
fn select_both_reports(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    click(cx, r"location:docs\report.txt", Modifiers::none());
    click(cx, r"location:notes\report.txt", Modifiers::control());
    assert_eq!(
        selected(view, cx),
        [r"docs\report.txt", r"notes\report.txt"]
    );
}

/// Until something is picked the first hit counts as selected, as it always did; Ctrl+A in the
/// list then selects every hit, the same name in two folders included.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_a_selects_every_result(cx: &mut TestAppContext) {
    let (view, cx) = search(cx, same_names(), Arc::default(), "report", 3);
    let hits = view.update(cx, |v, _| final_hits(v));
    // The sort kept the cursor on the hit that came first.
    let cursor = view.update(cx, |v, _| v.search.cursor).expect("a hit");
    assert_eq!(selected(&view, cx), [hits[cursor].clone()]);

    cx.simulate_keystrokes("down ctrl-a");
    assert_eq!(selected(&view, cx), hits);
    assert_eq!(view.update(cx, |v, _| v.search_selected_count()), 3);

    // Ctrl+Space takes the one under the cursor out again.
    cx.simulate_keystrokes("ctrl-space");
    let mut rest = hits;
    rest.remove(cursor);
    assert_eq!(selected(&view, cx), rest);
}

/// D#1160: Ctrl+arrows move the cursor over the results without selecting, and Ctrl+Space picks
/// hits that aren't next to each other.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_arrows_move_over_results_without_selecting(cx: &mut TestAppContext) {
    let (view, cx) = search(cx, four_hits(), Arc::default(), "_x", 4);
    click(cx, "name:alpha_x.txt", Modifiers::none());
    assert_eq!(selected(&view, cx), [ALPHA]);
    cx.simulate_keystrokes("ctrl-down ctrl-down");
    assert_eq!(selected(&view, cx), [ALPHA]);
    assert_eq!(view.update(cx, |v, _| v.search.cursor), Some(2));
    cx.simulate_keystrokes("ctrl-space");
    assert_eq!(selected(&view, cx), [ALPHA, DELTA]);
    cx.simulate_keystrokes("ctrl-end ctrl-home");
    assert_eq!(view.update(cx, |v, _| v.search.cursor), Some(0));
    assert_eq!(selected(&view, cx), [ALPHA, DELTA]);
}

/// Clicks with Ctrl and Shift, and Shift with the arrow keys, select as in a folder's list.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_and_shift_clicks_select_results(cx: &mut TestAppContext) {
    let (view, cx) = search(cx, four_hits(), Arc::default(), "_x", 4);
    assert_eq!(
        view.update(cx, |v, _| final_hits(v)),
        [ALPHA, BETA, DELTA, GAMMA]
    );
    let ctrl_shift = Modifiers {
        control: true,
        shift: true,
        ..Modifiers::default()
    };

    click(cx, "name:beta_x.txt", Modifiers::none());
    assert_eq!(selected(&view, cx), [BETA]);
    click(cx, "name:gamma_x.txt", Modifiers::control());
    assert_eq!(selected(&view, cx), [BETA, GAMMA]);
    // Ctrl+click on a selected hit takes it out, and starts the next range there.
    click(cx, "name:beta_x.txt", Modifiers::control());
    assert_eq!(selected(&view, cx), [GAMMA]);
    click(cx, "name:alpha_x.txt", Modifiers::shift());
    assert_eq!(selected(&view, cx), [ALPHA, BETA]);
    // Ctrl+Shift adds the range to what is selected.
    click(cx, "name:gamma_x.txt", ctrl_shift);
    assert_eq!(selected(&view, cx), [ALPHA, BETA, DELTA, GAMMA]);
    // A plain click inside the selection keeps it until the release, then selects only that hit.
    click(cx, "name:delta_x.txt", Modifiers::none());
    assert_eq!(selected(&view, cx), [DELTA]);

    // Shift+arrows extend from there.
    cx.simulate_keystrokes("shift-down");
    assert_eq!(selected(&view, cx), [DELTA, GAMMA]);
    cx.simulate_keystrokes("shift-up shift-up");
    assert_eq!(selected(&view, cx), [BETA, DELTA]);
    cx.simulate_keystrokes("down");
    assert_eq!(selected(&view, cx), [DELTA]);
}

/// A drag from the empty space under the results selects the hits it reaches into; with Ctrl
/// the selection stays and the box adds to it; a click there clears it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marquee_selects_results(cx: &mut TestAppContext) {
    let (view, cx) = search(cx, four_hits(), Arc::default(), "_x", 4);
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let last = cx.debug_bounds("name:gamma_x.txt").expect("drawn");
    // Below the hits and the "Similar results" row, if there is one.
    let start = point(bounds.left() + px(200.), last.bottom() + row * 2.5);
    assert!(start.y < bounds.bottom(), "need empty space below the hits");
    let drag_to = |cx: &mut VisualTestContext, name: &'static str, m: Modifiers| {
        let end = point(start.x + px(40.), name_at(cx, name).y);
        cx.simulate_mouse_down(start, MouseButton::Left, m);
        cx.simulate_mouse_move(end, Some(MouseButton::Left), m);
        cx.simulate_mouse_up(end, MouseButton::Left, m);
    };

    drag_to(cx, "name:beta_x.txt", Modifiers::none());
    assert_eq!(selected(&view, cx), [BETA, DELTA, GAMMA]);

    click(cx, "name:alpha_x.txt", Modifiers::none());
    drag_to(cx, "name:delta_x.txt", Modifiers::control());
    assert_eq!(selected(&view, cx), [ALPHA, DELTA, GAMMA]);

    cx.simulate_click(start, Modifiers::none());
    assert_eq!(selected(&view, cx), Vec::<String>::new());
}

/// Copy and delete take every selected hit, from both folders; Delete recycles them with Undo
/// putting each back in its own folder, and the hit left after them is selected.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn copy_and_delete_a_selection_from_two_folders(cx: &mut TestAppContext) {
    use crate::shell::Undo;
    let fs = same_names();
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = search(cx, fs, Arc::clone(&shell), "report", 3);
    select_both_reports(&view, cx);

    cx.simulate_keystrokes("ctrl-c");
    wait_shell("put on clipboard", || shell.clipboard().is_some());
    let copied = shell.clipboard().expect("files");
    assert!(!copied.cut);
    assert_eq!(sorted(copied.paths), both_reports());

    cx.simulate_keystrokes("delete");
    wait_until(cx, &view, "both deleted", |v| {
        v.running.count() == 0 && final_hits(v) == ["report_top.txt"]
    });
    let deleted: Vec<PathBuf> = shell
        .ops()
        .into_iter()
        .filter_map(|op| match op {
            FileOp::Delete { paths, recycle } => {
                assert!(recycle, "to the Recycle Bin");
                Some(paths)
            }
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(sorted(deleted), both_reports());
    assert_eq!(selected(&view, cx), ["report_top.txt"]);

    cx.simulate_keystrokes("ctrl-z");
    wait_until(cx, &view, "undo", |v| {
        v.running.count() == 0 && !shell.undone.lock().is_empty()
    });
    let undone = shell.undone.lock().clone();
    let [Undo::PutBack(items)] = undone.as_slice() else {
        panic!("one put-back: {undone:?}");
    };
    let back: Vec<PathBuf> = items.iter().map(|i| i.parent.join(&i.name)).collect();
    assert_eq!(sorted(back), both_reports());
}

/// Right-click inside a selection from two folders keeps it: the menu is for both, the Windows
/// menu is read for both, and a drag from either takes both.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_menu_and_drag_take_a_selection_from_two_folders(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = search(cx, same_names(), Arc::clone(&shell), "report", 3);
    select_both_reports(&view, cx);
    let notes = hit_index(&view, cx, r"notes\report.txt");
    let top = hit_index(&view, cx, "report_top.txt");

    right_click(&view, cx, Some(notes));
    assert_eq!(
        selected(&view, cx),
        [r"docs\report.txt", r"notes\report.txt"]
    );
    wait_until(cx, &view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
    assert!(
        shell
            .system_menus
            .lock()
            .iter()
            .any(|paths| sorted(paths.clone()) == both_reports()),
        "{:?}",
        shell.system_menus.lock()
    );
    run_command(&view, cx, MenuCommand::CopyPath);
    wait_shell("copy path", || shell.clipboard_text.lock().is_some());
    let text = shell.clipboard_text.lock().clone().unwrap_or_default();
    let mut lines: Vec<&str> = text.split("\r\n").collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [r#""C:\s\docs\report.txt""#, r#""C:\s\notes\report.txt""#]
    );

    let dragged = view.update(cx, |v, _| sorted(v.drag_paths(notes)));
    assert_eq!(dragged, both_reports());
    // A drag from a hit outside the selection takes only that hit.
    let other = view.update(cx, |v, _| v.drag_paths(top));
    assert_eq!(other, [PathBuf::from(r"C:\s\report_top.txt")]);

    // The command closed the menu (an Esc now would leave the search). Right-click outside the
    // selection selects only that hit.
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    right_click(&view, cx, Some(top));
    assert_eq!(selected(&view, cx), ["report_top.txt"]);
}

/// A drop on a folder found goes into that folder; a file found takes none, and neither does the
/// list itself (it used to put the files in the folder that was searched).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drop_on_results_goes_only_into_a_folder_found(cx: &mut TestAppContext) {
    use gpui::{MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![dir("sub"), file("x_top.txt", 1)]);
    fs.insert_dir(r"C:\s\sub", vec![dir("x_folder"), file("x_low.txt", 1)]);
    fs.insert_dir(r"C:\s\sub\x_folder", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = search(cx, fs, Arc::clone(&shell), "x_", 3);
    let folder = hit_index(&view, cx, r"sub\x_folder");
    let low = hit_index(&view, cx, r"sub\x_low.txt");
    let top = hit_index(&view, cx, "x_top.txt");
    view.update(cx, |v, _| {
        assert_eq!(
            v.drop_dir_for_test(folder),
            Some((PathBuf::from(r"C:\s\sub\x_folder"), true))
        );
        assert_eq!(v.drop_dir_for_test(top), None);
    });
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let mut drag = |from: usize, to: f32| {
        let at = |n: f32| point(bounds.left() + px(60.), bounds.top() + row * (n + 0.5));
        let start = at(f32::from(u16::try_from(from).unwrap()));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        for end in [start + point(px(20.), px(2.)), at(to)] {
            cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(at(to), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    };
    let row_of = |ix: usize| f32::from(u16::try_from(ix).unwrap());
    drag(low, row_of(top));
    drag(low, 6.);
    assert!(shell.ops().is_empty(), "{:?}", shell.ops());
    drag(top, row_of(folder));
    wait_shell("moved into the folder found", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\s\x_top.txt")],
            dest: PathBuf::from(r"C:\s\sub\x_folder"),
        }]
    );
}

/// "Add to shelf" puts every selected hit on the shelf.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_shelf_takes_every_selected_result(cx: &mut TestAppContext) {
    let (view, cx) = search(cx, same_names(), Arc::default(), "report", 3);
    cx.simulate_keystrokes("down ctrl-a ctrl-shift-a");
    let shelved: Vec<PathBuf> = cx.update(|_, cx| {
        ShelfStore::global(cx)
            .read(cx)
            .shelf()
            .items()
            .iter()
            .map(|i| i.path.clone())
            .collect()
    });
    let mut all = both_reports();
    all.push(PathBuf::from(r"C:\s\report_top.txt"));
    assert_eq!(sorted(shelved), sorted(all));
    assert_eq!(
        view.update(cx, |v, _| v.notice.text.clone()),
        Some(tn!("shelf.added", 3).into_owned())
    );
}

/// A pressed and released double-click on what `selector` names.
fn double_click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = name_at(cx, selector);
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
}

/// #398: a double-click on a hit's Location opens its folder with it selected; anywhere else on
/// the row it opens the file, as before. A single click on the Location only selects.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn double_click_on_location_opens_the_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![dir("docs"), file("other.txt", 1)]);
    fs.insert_dir(r"C:\s\docs", vec![file("plan.txt", 1), file("zeta.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = search(cx, fs, Arc::clone(&shell), "plan", 1);

    click(cx, r"location:docs\plan.txt", Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.search.mode),
        "a click only selects"
    );
    assert_eq!(selected(&view, cx), [r"docs\plan.txt"]);
    past_double_click_time(cx);

    double_click(cx, "name:plan.txt");
    wait_shell("opened", || !shell.opened.lock().is_empty());
    assert_eq!(*shell.opened.lock(), [PathBuf::from(r"C:\s\docs\plan.txt")]);
    assert!(
        view.update(cx, |v, _| v.search.mode),
        "still in the results"
    );
    past_double_click_time(cx);

    double_click(cx, r"location:docs\plan.txt");
    wait_until(cx, &view, "the hit's folder", loaded(r"C:\s\docs"));
    view.update(cx, |v, _| {
        assert!(!v.search.mode);
        assert_eq!(selected_name(v).as_deref(), Some("plan.txt"));
    });
    assert_eq!(shell.opened.lock().len(), 1, "the file didn't open again");
}

/// #487, #695: a search result's menu has "Open file location" (its folder here, with it
/// selected) and "Open file location in new tab".
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_result_menu_has_open_file_location(cx: &mut TestAppContext) {
    let here = t!("menu.open_file_location").into_owned();
    let new_tab = t!("menu.open_file_location_new_tab").into_owned();
    let (view, cx) = search(cx, same_names(), Arc::default(), "report", 3);
    let docs = hit_index(&view, cx, r"docs\report.txt");

    right_click(&view, cx, Some(docs));
    let labels = menu_labels(&view, cx).expect("a menu is open");
    assert!(labels.contains(&here), "{labels:?}");
    assert!(labels.contains(&new_tab), "{labels:?}");
    run_command(&view, cx, MenuCommand::OpenHitLocation);
    wait_until(cx, &view, "the hit's folder", loaded(r"C:\s\docs"));
    view.update(cx, |v, _| {
        assert!(!v.search.mode, "the results are left");
        assert_eq!(selected_names(v), ["report.txt"]);
    });
}

/// With several hits selected only the new-tab row is offered: one tab can't hold two folders.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn several_results_offer_only_the_new_tab_location(cx: &mut TestAppContext) {
    let here = t!("menu.open_file_location").into_owned();
    let new_tab = t!("menu.open_file_location_new_tab").into_owned();
    let (view, cx) = search(cx, same_names(), Arc::default(), "report", 3);
    select_both_reports(&view, cx);
    let notes = hit_index(&view, cx, r"notes\report.txt");
    right_click(&view, cx, Some(notes));
    let labels = menu_labels(&view, cx).expect("a menu is open");
    assert!(!labels.contains(&here), "{labels:?}");
    assert!(labels.contains(&new_tab), "{labels:?}");
}

/// #487, #695: "Open file location in new tab" opens one tab per folder of the selected hits, each
/// with its hits selected; a hit in the folder that was searched leaves the results in place.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn open_file_location_in_new_tab_opens_each_folder(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, same_names(), r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 3);
    cx.simulate_keystrokes("down ctrl-a");
    assert_eq!(selected(&view, cx).len(), 3);
    let notes = hit_index(&view, cx, r"notes\report.txt");

    right_click(&view, cx, Some(notes));
    run_command(&view, cx, MenuCommand::OpenHitLocationInNewTab);
    let views: Vec<Entity<Explorer>> = ws.update(cx, |ws, _| ws.tab_views().cloned().collect());
    assert_eq!(
        views.len(),
        3,
        "the opener and one tab for each other folder"
    );
    let shown = |path: &str| {
        views
            .iter()
            .find(|v| v.read_with(cx, |e, _| e.display_path() == Some(Path::new(path))))
            .cloned()
            .unwrap_or_else(|| panic!("a tab on {path}"))
    };
    let docs = shown(r"C:\s\docs");
    let notes = shown(r"C:\s\notes");
    wait_until(cx, &docs, "docs shown", |v| {
        loaded(r"C:\s\docs")(v) && selected_names(v) == ["report.txt"]
    });
    wait_until(cx, &notes, "notes shown", |v| {
        loaded(r"C:\s\notes")(v) && selected_names(v) == ["report.txt"]
    });
    // The searched folder itself: the opener's tab leaves the results with its hit selected.
    wait_until(cx, &view, "the searched folder", |v| {
        loaded(r"C:\s")(v) && !v.search.mode && selected_names(v) == ["report_top.txt"]
    });
}

/// Past the limit the folders are left out: a select-all over a whole drive opens a few tabs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn open_file_location_in_new_tab_stops_at_the_limit(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let folders: Vec<_> = (0..12).map(|n| dir(&format!("d{n:02}"))).collect();
    fs.insert_dir(r"C:\s", folders);
    for n in 0..12 {
        fs.insert_dir(
            format!(r"C:\s\d{n:02}"),
            vec![file(&format!("report{n:02}.txt"), 1)],
        );
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 12);
    cx.simulate_keystrokes("down ctrl-a");
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::OpenHitLocationInNewTab);
    let tabs = ws.update(cx, |ws, _| ws.tab_views().count());
    assert_eq!(tabs, 1 + crate::explorer::search_select::MAX_LOCATION_TABS);
}

/// #1912: more matches than the list shows are all kept and counted (the search keeps a small
/// handle of each, not a copy), the first ones listed; sorting them by a header, selecting,
/// copying and going to a hit's folder work on them as on a few.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn more_matches_than_listed_are_counted_and_the_listed_ones_work(cx: &mut TestAppContext) {
    use arke_core::search::MAX_HITS;
    let many = MAX_HITS + 1;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![dir("many"), file("other.md", 1)]);
    fs.insert_many(r"C:\s\many", many);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("file_");
    wait_until(cx, &view, "every match counted", |v| {
        v.search
            .results
            .as_ref()
            .is_some_and(|r| !r.searching && r.matched as usize == many)
    });
    view.update(cx, |v, cx| {
        let r = v.search.results.as_ref().expect("results");
        assert_eq!(r.hits.len(), MAX_HITS, "the list shows the first ones");
        assert!(!r.truncated);
        assert!(r.hits.iter().all(|h| h.rel.starts_with(r"many\file_")));
        let parts = v.info_parts(cx);
        assert!(
            parts[0].starts_with(&*tn!("info.matched", many)),
            "{parts:?}"
        );
        assert!(!parts.contains(&t!("info.truncated").into_owned()));
    });

    // Sorted by name, the hits keep their paths and entries.
    view.update(cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Name, cx);
    });
    cx.run_until_parked();
    let hits = view.update(cx, |v, _| final_hits(v));
    assert_eq!(hits.len(), MAX_HITS);
    assert!(hits.windows(2).all(|w| w[0] < w[1]), "by name");

    // The hit under the cursor is copied with its whole path.
    cx.simulate_keystrokes("down");
    let picked = selected(&view, cx);
    assert_eq!(picked.len(), 1);
    cx.simulate_keystrokes("ctrl-c");
    wait_shell("put on clipboard", || shell.clipboard().is_some());
    let copied = shell.clipboard().expect("files");
    assert_eq!(copied.paths, [Path::new(r"C:\s").join(&picked[0])]);

    // And its folder opens with it selected.
    cx.simulate_keystrokes("shift-enter");
    wait_until(cx, &view, "the hit's folder", loaded(r"C:\s\many"));
    let name = picked[0].trim_start_matches(r"many\").to_owned();
    view.update(cx, |v, _| {
        assert!(!v.search.mode);
        assert_eq!(selected_name(v), Some(name));
    });
}
