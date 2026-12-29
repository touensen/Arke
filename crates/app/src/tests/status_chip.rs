// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The status row (#528): the item count and, with a selection, its count and size in a thin row
//! along the bottom of each pane's paper, under the list, not in the pane row; one per pane,
//! hidden by its setting, and never over a row since the list ends above it.

use arke_core::format::format_size;
use gpui::{Modifiers, MouseButton, point, px, size};

use super::kit::{bounds, settle};
use super::*;

const DIR: &str = r"C:\chip";
const OTHER: &str = r"C:\other";
const LONG: &str = r"C:\long";

/// A window `width` wide on [`DIR`]: two files of 12 and 30 bytes and a folder.
fn open(
    cx: &mut TestAppContext,
    width: f32,
) -> (Entity<Workspace>, Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![file("a.txt", 12), file("b.txt", 30), dir("sub")]);
    fs.insert_dir(format!(r"{DIR}\sub"), vec![]);
    fs.insert_many(OTHER, 2);
    fs.insert_many(LONG, 60);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(width), px(650.)));
    settle(cx);
    (ws, view, cx)
}

/// The panes' status rows a screen reader finds, left to right: what each says. A row reads its
/// count and its selection as one line, ", " between them ("3 items, 1 selected · 12 B").
pub(super) fn status_rows(cx: &mut VisualTestContext) -> Vec<String> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|n| {
            n.role() == "Status"
                && n.json()["element_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("\"status-row\""))
        })
        .map(|n| n.label().to_owned())
        .collect()
}

/// The one pane's status row, as a screen reader reads it; `None` where none is drawn.
pub(super) fn row_text(cx: &mut VisualTestContext) -> Option<String> {
    let rows = status_rows(cx);
    assert!(rows.len() <= 1, "one pane, one row: {rows:?}");
    rows.into_iter().next()
}

fn set_row(cx: &mut VisualTestContext, on: bool) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.status_chip = on, cx));
    });
    settle(cx);
}

fn select(cx: &mut VisualTestContext, view: &Entity<Explorer>, names: &[&str]) {
    view.update(cx, |v, cx| {
        v.selection.clear();
        // `select_name` replaces the selection: several go in at once.
        v.selection
            .select_names(names.iter().map(|name| Arc::<str>::from(*name)));
        cx.notify();
    });
    settle(cx);
}

/// "3 items" in a thin row across the bottom of the paper, under the list.
#[gpui::test]
fn the_row_shows_the_item_count_under_the_list(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx, 1200.);
    assert_eq!(row_text(cx).as_deref(), Some("3 items"));
    let row = bounds(cx, "status-row");
    let paper = bounds(cx, "paper");
    let list = bounds(cx, "file-list");
    assert!(
        (row.left() - paper.left()).abs() <= px(1.)
            && (row.right() - paper.right()).abs() <= px(1.)
            && (row.bottom() - paper.bottom()).abs() <= px(1.),
        "along the paper's bottom: {row:?} in {paper:?}"
    );
    assert!(
        row.size.height <= crate::theme::s_24() + px(1.),
        "thin: {row:?}"
    );
    assert!(list.bottom() <= row.top() + px(0.5), "under the list");
    // Where the Name column starts: a row's left edge and its padding (`layout::row_pad_l`).
    let info = bounds(cx, "status-row-info");
    let first = bounds(cx, "row-0");
    assert!(
        (info.left() - (first.left() + crate::theme::s_12())).abs() <= px(1.),
        "lined up with the Name column: {info:?} {first:?}"
    );
    assert!(cx.debug_bounds("status-row-selection").is_none());
}

/// One item selected also says when it was changed and made; two don't (there is no one date).
#[gpui::test]
fn one_selected_item_adds_its_dates(cx: &mut TestAppContext) {
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let mut dated = Entry::new("dated.txt", EntryKind::File, 5, Some(stamp), 0);
    dated.created = Some(stamp);
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![dated, file("plain.txt", 7)]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1200.), px(650.)));
    settle(cx);
    select(cx, &view, &["dated.txt"]);
    let text = row_text(cx).unwrap_or_default();
    assert!(text.contains(" · Modified "), "{text}");
    assert!(text.contains(" · Created "), "{text}");
    // No dates known: nothing after the size.
    select(cx, &view, &["plain.txt"]);
    let text = row_text(cx).unwrap_or_default();
    assert!(
        !text.contains("Modified") && !text.contains("Created"),
        "{text}"
    );
    select(cx, &view, &["dated.txt", "plain.txt"]);
    let text = row_text(cx).unwrap_or_default();
    assert!(
        !text.contains("Modified") && !text.contains("Created"),
        "{text}"
    );
}

/// In a narrow pane the selection's details are cut short, not the item count: "8 …" would say
/// nothing (seen with the window in two sides).
#[gpui::test]
fn a_narrow_row_cuts_the_selection_not_the_count(cx: &mut TestAppContext) {
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let mut dated = Entry::new(
        "a file with a rather long name.txt",
        EntryKind::File,
        5,
        Some(stamp),
        0,
    );
    dated.created = Some(stamp);
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![dated, file("plain.txt", 7)]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1200.), px(650.)));
    settle(cx);
    select(cx, &view, &["a file with a rather long name.txt"]);
    let count_wide = bounds(cx, "status-row-info");
    let selection_wide = bounds(cx, "status-row-selection");
    cx.simulate_resize(size(px(560.), px(650.)));
    settle(cx);
    let count = bounds(cx, "status-row-info");
    let selection = bounds(cx, "status-row-selection");
    let row = bounds(cx, "status-row");
    assert!(
        (count.size.width - count_wide.size.width).abs() <= px(0.5),
        "the count whole: {count:?}, wide {count_wide:?}"
    );
    assert!(
        selection.size.width < selection_wide.size.width && selection.right() <= row.right(),
        "the selection cut short: {selection:?}, wide {selection_wide:?}, row {row:?}"
    );
}

/// With files selected: their count and size after the item count; with nothing selected again,
/// the count alone.
#[gpui::test]
fn a_selection_adds_its_count_and_size(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    select(cx, &view, &["a.txt"]);
    let one = t!("sel.count", count = "1");
    assert_eq!(
        row_text(cx),
        Some(format!("3 items, {one} · {}", format_size(12)))
    );
    assert!(cx.debug_bounds("status-row-selection").is_some());
    select(cx, &view, &["a.txt", "b.txt"]);
    let two = t!("sel.count", count = "2");
    assert_eq!(
        row_text(cx),
        Some(format!("3 items, {two} · {}", format_size(42)))
    );
    select(cx, &view, &[]);
    assert_eq!(row_text(cx).as_deref(), Some("3 items"));
}

/// With "Calculate folder sizes" off, a selection with folders says how many of them its size
/// leaves out, with "Calculate size" after it. A click works out just those folders: their sizes
/// join the total and show in the Size column, and the offer goes (#991). Leaving the folder
/// forgets them.
#[gpui::test]
fn the_row_offers_to_calculate_the_selected_folders(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![file("a.txt", 12), dir("sub"), dir("big")]);
    // Joined as the walk joins them: on Linux `C:\chip` is a folder name of its own.
    fs.insert_dir(Path::new(DIR).join("sub"), vec![file("x.bin", 100)]);
    fs.insert_dir(Path::new(DIR).join("big"), vec![file("y.bin", 1000)]);
    fs.insert_many(OTHER, 2);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.folder_sizes = false, cx));
    });
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1200.), px(650.)));
    settle(cx);
    // Files only: nothing is left out, nothing offered.
    select(cx, &view, &["a.txt"]);
    assert!(cx.debug_bounds("status-row-calculate").is_none());
    select(cx, &view, &["a.txt", "sub", "big"]);
    let three = t!("sel.count", count = "3");
    let left_out = tn!("sel.left_out", 2usize);
    assert_eq!(
        row_text(cx),
        Some(format!("3 items, {three} · {}{left_out}", format_size(12)))
    );
    assert!(cx.debug_bounds("status-row-calculate").is_some());
    assert_eq!(
        view.read_with(cx, |v, _| v.folder_size("sub")),
        FolderSize::Unknown,
        "nothing walked before the click"
    );
    click_drawn(cx, "status-row-calculate");
    wait_until(cx, &view, "sizes", |v| {
        matches!(v.folder_size("sub"), FolderSize::Known { bytes: 100, .. })
            && matches!(v.folder_size("big"), FolderSize::Known { bytes: 1000, .. })
    });
    settle(cx);
    assert_eq!(
        row_text(cx),
        Some(format!("3 items, {three} · {}", format_size(1112)))
    );
    assert!(cx.debug_bounds("status-row-calculate").is_none());
    // Somewhere else and back: forgotten, offered again.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(OTHER), NavKind::New, cx);
    });
    wait_until(cx, &view, "other", loaded(OTHER));
    view.update(cx, |v, cx| v.navigate(PathBuf::from(DIR), NavKind::New, cx));
    wait_until(cx, &view, "back", loaded(DIR));
    settle(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.folder_size("sub")),
        FolderSize::Unknown
    );
}

/// A folder's size asked for in the preview pane shows in the Size column and the status row
/// too, and the other way round: neither place offers what the other has worked out (#991). The
/// pane's summary of several items says what its total leaves out only while it does.
#[gpui::test]
fn the_preview_and_the_row_share_the_sizes_asked_for(cx: &mut TestAppContext) {
    use super::preview_info::info_value;
    use crate::explorer::FolderSize;
    let known = |v: &Explorer, name: &str, want: u64| matches!(v.folder_size(name), FolderSize::Known { bytes, .. } if bytes == want);
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![dir("big"), dir("sub"), file("a.txt", 12)]);
    fs.insert_dir(Path::new(DIR).join("big"), vec![file("y.bin", 1000)]);
    fs.insert_dir(Path::new(DIR).join("sub"), vec![file("x.bin", 100)]);
    fs.insert_many(OTHER, 2);
    // Opened elsewhere: the list would work out (and remember) the sizes until they are off.
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), OTHER);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "elsewhere", loaded(OTHER));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.folder_sizes = false;
                    st.preview_pane = true;
                },
                cx,
            );
        });
    });
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        v.navigate(PathBuf::from(DIR), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1400.), px(800.)));
    settle(cx);

    let label = t!("col.size").to_string();
    let calculate = t!("sel.calculate").to_string();
    // Asked for in the pane: the list and the row have it.
    cx.simulate_keystrokes("down");
    wait_screen(cx, "big offered", |cx| {
        info_value(cx, &label).as_deref() == Some(calculate.as_str())
    });
    click_drawn(cx, "pane-calculate-size");
    wait_until(cx, &view, "big in the list", |v| known(v, "big", 1000));
    settle(cx);
    assert!(cx.debug_bounds("status-row-calculate").is_none());

    // Asked for in the row: the pane has it.
    cx.simulate_keystrokes("down");
    wait_screen(cx, "sub offered", |cx| {
        info_value(cx, &label).as_deref() == Some(calculate.as_str())
    });
    click_drawn(cx, "status-row-calculate");
    wait_screen(cx, "sub in the pane", |cx| {
        info_value(cx, &label).as_deref() == Some(format_size(100).as_str())
    });
    assert!(view.read_with(cx, |v, _| known(v, "sub", 100)));

    // All of them known: nothing is left out of the total.
    select(cx, &view, &["big", "sub", "a.txt"]);
    let totals = view.read_with(cx, |v, _| v.selection_totals()).unwrap();
    assert_eq!((totals.size, totals.uncounted_dirs), (Some(1112), 0));
    // F5 forgets them.
    cx.simulate_keystrokes("f5");
    settle(cx);
    assert!(view.read_with(cx, |v, _| !known(v, "big", 1000)));
}

/// Everything selected in a folder too long to be gone through while drawing: the total comes from
/// the background, and stays on screen while a changed selection is counted.
#[gpui::test]
fn a_long_folder_selected_whole_has_its_total(cx: &mut TestAppContext) {
    let count = 6_000;
    let fs = FakeFs::new();
    let names: Vec<String> = (0..count).map(|n| format!("f{n:05}.txt")).collect();
    fs.insert_dir(DIR, names.iter().map(|name| file(name, 10)).collect());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1200.), px(650.)));
    settle(cx);
    let total = |v: &Explorer| v.selection_totals().map(|t| (t.files, t.size));

    view.update(cx, |v, cx| {
        let list = v.view().unwrap();
        v.selection.select_all(&list);
        cx.notify();
        assert_eq!(total(v), None, "not on the UI thread");
    });
    settle(cx);
    let all = (count, Some(count as u64 * 10));
    assert_eq!(view.read_with(cx, |v, _| total(v)), Some(all));
    let kinds = view.read_with(cx, |v, _| v.selection_kinds()).unwrap();
    assert_eq!(kinds.iter().map(|k| k.2).collect::<Vec<_>>(), [count]);
    assert!(row_text(cx).is_some_and(|text| text.contains(&format_size(60_000))));

    view.update(cx, |v, cx| {
        let list = v.view().unwrap();
        v.selection.toggle(&list, 0);
        cx.notify();
    });
    settle(cx);
    let rest = (count - 1, Some(all.1.unwrap() - 10));
    assert_eq!(view.read_with(cx, |v, _| total(v)), Some(rest));
}

/// Settings › Files and folders hides the row and the list takes its room; turned on again it
/// comes back.
#[gpui::test]
fn the_setting_hides_the_row(cx: &mut TestAppContext) {
    let (_ws, _view, cx) = open(cx, 1200.);
    let with_row = bounds(cx, "file-list");
    let row = bounds(cx, "status-row");
    set_row(cx, false);
    assert!(cx.debug_bounds("status-row").is_none());
    assert_eq!(row_text(cx), None);
    let without = bounds(cx, "file-list");
    assert!(
        without.size.height >= with_row.size.height + row.size.height - px(1.),
        "the list takes the row's room: {with_row:?} -> {without:?}"
    );
    set_row(cx, true);
    assert!(cx.debug_bounds("status-row").is_some());
    assert_eq!(row_text(cx).as_deref(), Some("3 items"));
}

/// Split view: each pane counts its own folder, in a row under its own list.
#[gpui::test]
fn each_split_pane_has_its_own_row(cx: &mut TestAppContext) {
    let (ws, left, cx) = open(cx, 1600.);
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    right.update(cx, |e, cx| {
        e.navigate(PathBuf::from(OTHER), NavKind::New, cx);
    });
    wait_until(cx, &right, "right pane", loaded(OTHER));
    settle(cx);
    // Left to right: the left pane's row, then the right one's.
    assert_eq!(status_rows(cx), ["3 items", "2 items"]);
    // A selection on one side shows in its row only.
    select(cx, &right, &["file_000000.txt"]);
    let one = t!("sel.count", count = "1");
    let rows = status_rows(cx);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[1].contains(&*one), "{rows:?}");
    assert_eq!(rows[0], "3 items");
    // The row found is one pane's, not one across both.
    let row = bounds(cx, "status-row");
    assert!(row.size.width < px(1600.) / 2., "a row per pane: {row:?}");
}

/// Shows [`LONG`]'s 60 files: more than fit.
fn open_long(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    view.update(cx, |e, cx| {
        e.navigate(PathBuf::from(LONG), NavKind::New, cx);
    });
    wait_until(cx, &view, LONG, loaded(LONG));
    settle(cx);
    (view, cx)
}

/// The last row, whole, above the status row.
fn assert_last_row_clear(cx: &mut VisualTestContext, how: &str) {
    let last_row: &'static str = Box::leak(format!("row-{}", 59).into_boxed_str());
    let row = bounds(cx, last_row);
    let list = bounds(cx, "file-list");
    let status = bounds(cx, "status-row");
    assert!(
        row.top() >= list.top() && row.bottom() <= list.bottom() + px(0.5),
        "{how}: the last row {row:?} whole in the list {list:?}"
    );
    assert!(
        row.bottom() <= status.top() + px(0.5),
        "{how}: the last row {row:?} above the status row {status:?}"
    );
}

/// Scrolled to the end by the wheel, the last row is whole and above the status row.
#[gpui::test]
fn the_last_row_is_whole_at_the_end_by_the_wheel(cx: &mut TestAppContext) {
    let (_view, cx) = open_long(cx);
    let last_row: &'static str = Box::leak(format!("row-{}", 59).into_boxed_str());
    assert!(cx.debug_bounds(last_row).is_none(), "60 rows don't fit");
    let list = bounds(cx, "file-list").center();
    for _ in 0..10 {
        cx.simulate_event(gpui::ScrollEvent {
            position: point(list.x, list.y),
            delta: gpui::ScrollDelta::Lines(point(0., -100.)),
            ..gpui::ScrollEvent::default()
        });
        settle(cx);
    }
    assert_last_row_clear(cx, "the wheel");
}

/// End goes to the last item and scrolls it into view: whole, above the status row.
#[gpui::test]
fn the_last_row_is_whole_after_end(cx: &mut TestAppContext) {
    let (view, cx) = open_long(cx);
    // A click on the first row puts the keyboard in the list.
    let first = bounds(cx, "row-0").center();
    cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::none());
    settle(cx);
    cx.simulate_keystrokes("end");
    settle(cx);
    assert_eq!(
        view.update(cx, |v, _| v.cursor),
        Some(59),
        "End went to the last item"
    );
    assert_last_row_clear(cx, "End");
}

/// The status lines a screen reader is given, by their labels.
fn spoken_status(cx: &mut VisualTestContext) -> Vec<String> {
    settle(cx);
    let json = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("the tree is built once a screen reader is connected");
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter(|n| n["aria"]["role"].as_str() == Some("Status"))
        .filter_map(|n| n["aria"]["label"].as_str().map(str::to_owned))
        .collect()
}

/// Screen readers find the counts in a status line: the row's, and with the row turned off one of
/// no size in its place.
#[gpui::test]
fn screen_readers_find_the_counts(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    select(cx, &view, &["a.txt"]);
    cx.simulate_a11y_activation();
    let selected = t!("sel.count", count = "1");
    let heard = |lines: &[String]| {
        lines
            .iter()
            .any(|l| l.contains("3 items") && l.contains(&*selected))
    };
    let shown = spoken_status(cx);
    assert!(heard(&shown), "{shown:?}");
    set_row(cx, false);
    assert!(cx.debug_bounds("status-row").is_none());
    let hidden = spoken_status(cx);
    assert!(heard(&hidden), "{hidden:?}");
}

/// Waits until the pane's status row, as a screen reader reads it, says what `ok` accepts.
fn wait_row(cx: &mut VisualTestContext, what: &str, ok: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        settle(cx);
        let text = row_text(cx).unwrap_or_default();
        if ok(&text) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {text:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A click on the item count shows the folder's size (#775): its files first, "Calculating…"
/// while the subfolders are walked in the background, then the total with them. Another click
/// hides it, and so does leaving the folder. Nothing shows until asked for, so listing costs
/// nothing more.
#[gpui::test]
fn a_click_on_the_count_shows_the_folders_size(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![file("a.txt", 12), file("b.txt", 30), dir("sub")]);
    // Joined as the walk joins it: on Linux `C:\chip` is a folder name of its own.
    let sub = Path::new(DIR).join("sub");
    fs.insert_dir(&sub, vec![file("deep.bin", 1000)]);
    fs.insert_many(OTHER, 2);
    // The walk waits inside the subfolder. Hung before the window opens: the list's own walk
    // (folder sizes are on) would otherwise have measured "sub" at once, and the row's walk adds
    // a subfolder's size that is known and unchanged instead of reading it again.
    fs.hang(&sub);
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1200.), px(650.)));
    settle(cx);
    let reads = fs.read_dir_calls();
    assert_eq!(row_text(cx).as_deref(), Some("3 items"));

    let count = bounds(cx, "status-row-info").center();
    cx.simulate_click(count, Modifiers::none());
    let files = t!("info.size_files", size = format_size(42));
    let text = wait_row(cx, "the files' size", |t| t.contains(&*files));
    assert!(text.starts_with("3 items"), "{text:?}");
    assert!(text.contains(&*t!("props.calculating")), "{text:?}");

    fs.release(&sub);
    let total = t!("info.size_total", size = format_size(1042));
    wait_row(cx, "the total", |t| t.contains(&*total));
    assert!(
        fs.read_dir_calls() > reads,
        "the subfolders were walked on the click, not before"
    );

    // Another click hides it again.
    let count = bounds(cx, "status-row-info").center();
    cx.simulate_click(count, Modifiers::none());
    wait_row(cx, "hidden", |t| t == "3 items");

    // Shown again, then leaving the folder takes it off.
    let count = bounds(cx, "status-row-info").center();
    cx.simulate_click(count, Modifiers::none());
    wait_row(cx, "shown again", |t| t.contains(&*total));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(OTHER), NavKind::New, cx);
    });
    wait_until(cx, &view, "other", loaded(OTHER));
    wait_row(cx, "the other folder", |t| t == "2 items");
}

/// A folder with no subfolders has only the files' size, and nothing is walked for it.
#[gpui::test]
fn a_folder_without_subfolders_shows_only_its_files(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![file("a.txt", 12), file("b.txt", 30)]);
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(1200.), px(650.)));
    settle(cx);
    let reads = fs.read_dir_calls();
    let count = bounds(cx, "status-row-info").center();
    cx.simulate_click(count, Modifiers::none());
    let files = t!("info.size_files", size = format_size(42));
    let text = wait_row(cx, "the files' size", |t| t.contains(&*files));
    assert_eq!(text, format!("2 items · {files}"));
    assert_eq!(fs.read_dir_calls(), reads, "no walk");
}
