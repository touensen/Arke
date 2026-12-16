//! GPUI tests for remembering the view per folder (`folder_views.rs`, `explorer/folder_view.rs`).

use gpui::AppContext;
use std::sync::Arc;

use super::*;
use crate::explorer::ViewMode;
use crate::folder_views::{FolderView, FolderViewStore, MAX_FOLDERS, Picked};
use crate::settings::SettingsStore;

fn view_mode(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> ViewMode {
    view.update(cx, |v, _| v.view_mode)
}

fn sort_of(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> (SortColumn, bool) {
    view.update(cx, |v, _| (v.sort.column, v.sort.ascending))
}

fn remembered(cx: &mut VisualTestContext, path: &str) -> Option<FolderView> {
    cx.update(|_, cx| FolderViewStore::global(cx).read(cx).peek(Path::new(path)))
}

fn remembered_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| FolderViewStore::global(cx).read(cx).len())
}

fn change_settings(cx: &mut VisualTestContext, f: impl FnOnce(&mut crate::settings::Settings)) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

fn go(view: &Entity<Explorer>, cx: &mut VisualTestContext, path: &str) {
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(path), NavKind::New, cx);
    });
    wait_until(cx, view, path, loaded(path));
}

fn by_size_descending() -> SortSpec {
    SortSpec::by(SortColumn::Size, false, false)
}

fn two_folders() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("small.txt", 1), file("big.txt", 9)]);
    fs.insert_dir(r"C:\b", vec![file("one.txt", 1)]);
    fs
}

/// Change the view in A, go to B (defaults), come back to A (remembered), forward to B again
/// (still defaults: leaving A recorded nothing for B).
#[gpui::test]
fn view_and_sort_are_remembered_per_folder(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, two_folders(), Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    assert_eq!(view_mode(&view, cx), ViewMode::Details);

    cx.simulate_keystrokes("ctrl-shift-2");
    view.update(cx, |v, cx| v.set_sort(by_size_descending(), cx));
    assert_eq!(
        remembered(cx, r"C:\a"),
        Some(FolderView {
            view: ViewMode::Icons,
            icons: crate::explorer::IconSize::LARGE,
            column: SortColumn::Size,
            ascending: false,
            then: [None; 2],
            picked: Picked::default(),
        })
    );

    go(&view, cx, r"C:\b");
    assert_eq!(view_mode(&view, cx), ViewMode::Details, "B has no view yet");
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, true));
    assert_eq!(remembered(cx, r"C:\b"), None, "leaving A records nothing");

    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back to a", loaded(r"C:\a"));
    assert_eq!(view_mode(&view, cx), ViewMode::Icons);
    assert_eq!(sort_of(&view, cx), (SortColumn::Size, false));
    wait_until(cx, &view, "listed by size", |v| {
        names(v) == ["big.txt", "small.txt"]
    });

    cx.simulate_keystrokes("alt-right");
    wait_until(cx, &view, "forward to b", loaded(r"C:\b"));
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
    assert_eq!(remembered_count(cx), 1);
}

/// A folder opened in a new tab comes up the way it was left in another tab.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn remembered_view_follows_the_folder_into_new_tabs(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![dir("one"), dir("two")]);
    fs.insert_many(r"C:\t\one", 1);
    fs.insert_many(r"C:\t\two", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\t"));
    cx.simulate_keystrokes("ctrl-shift-2");
    assert_eq!(view_mode(&first, cx), ViewMode::Icons);

    // Ctrl+T, Enter: a new tab in the current folder
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let second = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_ne!(second.entity_id(), first.entity_id());
    wait_until(cx, &second, "new tab", loaded(r"C:\t"));
    assert_eq!(view_mode(&second, cx), ViewMode::Icons);

    // A folder inside it in a new tab: nothing of its own, so the view of the folder above (#905)
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: PathBuf::from(r"C:\t\two"),
            activate: true,
        });
    });
    cx.run_until_parked();
    let third = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &third, "two in a new tab", loaded(r"C:\t\two"));
    assert_eq!(view_mode(&third, cx), ViewMode::Icons);
    assert_eq!(remembered(cx, r"C:\t\two"), None, "nothing recorded for it");
}

/// Setting off: each tab keeps its own view and sort (carried from folder to folder, following
/// the defaults until changed by hand), nothing is recorded and remembered views aren't applied.
#[gpui::test]
fn setting_off_keeps_views_per_tab(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, two_folders(), Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    // Remembered while on
    cx.simulate_keystrokes("ctrl-shift-2");
    assert!(remembered(cx, r"C:\a").is_some());

    change_settings(cx, |s| s.remember_folder_views = false);
    go(&view, cx, r"C:\b");
    assert_eq!(
        view_mode(&view, cx),
        ViewMode::Icons,
        "the tab's view travels"
    );
    cx.simulate_keystrokes("ctrl-shift-6");
    view.update(cx, |v, cx| v.set_sort(by_size_descending(), cx));
    go(&view, cx, r"C:\a");
    assert_eq!(
        view_mode(&view, cx),
        ViewMode::Details,
        "A's view isn't applied"
    );
    assert_eq!(sort_of(&view, cx), (SortColumn::Size, false));
    assert_eq!(remembered(cx, r"C:\b"), None, "nothing recorded");
    assert_eq!(remembered_count(cx), 1);

    // Defaults: a tab changed by hand keeps its sort; the view it never changed from the
    // default (Details) follows.
    change_settings(cx, |s| {
        s.default_view = ViewMode::Columns;
        s.sort_by = crate::settings::SortBy::Modified;
    });
    assert_eq!(view_mode(&view, cx), ViewMode::Columns);
    assert_eq!(sort_of(&view, cx), (SortColumn::Size, false));
}

/// New defaults reach tabs showing a folder without a remembered view, not remembered ones.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn defaults_reach_folders_without_a_remembered_view(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("x.txt", 1)]);
    fs.insert_dir(r"C:\deep\b", vec![file("y.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    cx.simulate_keystrokes("ctrl-shift-2");
    go(&view, cx, r"C:\deep\b");

    change_settings(cx, |s| {
        s.default_view = ViewMode::Columns;
        s.sort_descending = true;
    });
    assert_eq!(
        view_mode(&view, cx),
        ViewMode::Columns,
        "B follows the defaults"
    );
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, false));

    // Not a columns move (C:\a is neither parent, child nor sibling of C:\deep\b): A's own view
    go(&view, cx, r"C:\a");
    assert_eq!(view_mode(&view, cx), ViewMode::Icons);
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, true));
    change_settings(cx, |s| {
        s.default_view = ViewMode::Details;
        s.sort_by = crate::settings::SortBy::Size;
    });
    assert_eq!(view_mode(&view, cx), ViewMode::Icons, "A keeps its view");
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, true), "and its sort");
}

/// #477: the default view can be icons at one of the four named sizes. The size reaches folders
/// without a remembered view (open now or opened later); a size picked by hand is remembered and
/// later defaults leave it.
#[gpui::test]
fn the_default_icon_size_reaches_folders_without_a_remembered_view(cx: &mut TestAppContext) {
    use crate::explorer::IconSize;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("x.txt", 1)]);
    fs.insert_dir(r"C:\deep\b", vec![file("y.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    let size =
        |view: &Entity<Explorer>, cx: &mut VisualTestContext| view.update(cx, |v, _| v.icons.size);
    assert_eq!(size(&view, cx), IconSize::LARGE, "as before the setting");

    change_settings(cx, |s| {
        s.default_view = ViewMode::Icons;
        s.default_icon_size = IconSize::SMALL;
    });
    assert_eq!(view_mode(&view, cx), ViewMode::Icons);
    assert_eq!(size(&view, cx), IconSize::SMALL, "A follows the default");
    go(&view, cx, r"C:\deep\b");
    assert_eq!(
        size(&view, cx),
        IconSize::SMALL,
        "so does a folder opened later"
    );

    cx.simulate_keystrokes("ctrl-shift-1");
    assert_eq!(size(&view, cx), IconSize::EXTRA_LARGE);
    change_settings(cx, |s| s.default_icon_size = IconSize::MEDIUM);
    assert_eq!(
        size(&view, cx),
        IconSize::EXTRA_LARGE,
        "B keeps the size picked there"
    );
    go(&view, cx, r"C:\a");
    assert_eq!(size(&view, cx), IconSize::MEDIUM, "A has none of its own");
}

/// "Reset folder views": everything is forgotten and a tab showing a remembered view goes back to
/// the defaults right away.
#[gpui::test]
fn reset_forgets_every_folder(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, two_folders(), Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    cx.simulate_keystrokes("ctrl-shift-2");
    view.update(cx, |v, cx| v.set_sort(by_size_descending(), cx));
    assert!(view.update(cx, |v, _| v.folder_view_applied()));

    cx.update(|_, cx| FolderViewStore::global(cx).update(cx, FolderViewStore::clear));
    cx.run_until_parked();
    assert_eq!(remembered_count(cx), 0);
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, true));

    go(&view, cx, r"C:\b");
    go(&view, cx, r"C:\a");
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
}

/// Past the cap the least recently used folder is forgotten and opens with the defaults again.
#[gpui::test]
fn oldest_folder_is_forgotten_past_the_cap(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, two_folders(), Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    cx.simulate_keystrokes("ctrl-shift-2");
    go(&view, cx, r"C:\b");
    let icons = FolderView {
        view: ViewMode::Icons,
        icons: crate::explorer::IconSize::LARGE,
        column: SortColumn::Name,
        ascending: true,
        then: [None; 2],
        picked: Picked::default(),
    };
    cx.update(|_, cx| {
        FolderViewStore::global(cx).update(cx, |s, cx| {
            for n in 0..MAX_FOLDERS {
                s.record(Path::new(&format!(r"D:\other{n}")), icons, cx);
            }
        });
    });
    assert_eq!(remembered_count(cx), MAX_FOLDERS);
    assert_eq!(remembered(cx, r"C:\a"), None);
    go(&view, cx, r"C:\a");
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
}

/// The same folder written with another case or a trailing separator is one entry.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
fn folders_match_regardless_of_case_and_trailing_separators(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\Data", vec![file("x.txt", 1)]);
    fs.insert_dir(r"C:\Other", vec![file("y.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\Data");
    wait_until(cx, &view, "load", loaded(r"C:\Data"));
    cx.simulate_keystrokes("ctrl-shift-2");
    assert!(remembered(cx, r"c:\DATA\").is_some());

    // Recorded under an odd spelling, applied to the real one
    let columns = FolderView {
        view: ViewMode::Columns,
        icons: crate::explorer::IconSize::LARGE,
        column: SortColumn::Type,
        ascending: true,
        then: [None; 2],
        picked: Picked::default(),
    };
    cx.update(|_, cx| {
        FolderViewStore::global(cx)
            .update(cx, |s, cx| s.record(Path::new("c:/other//"), columns, cx));
    });
    go(&view, cx, r"C:\Other");
    assert_eq!(view_mode(&view, cx), ViewMode::Columns);
    assert_eq!(sort_of(&view, cx), (SortColumn::Type, true));
    assert_eq!(remembered_count(cx), 2);
}

/// Columns view browses: going into a subfolder and back up keeps the columns, and doesn't save
/// anything for the subfolder. Elsewhere, folders open their own way again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn columns_view_keeps_columns_while_browsing(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("one"), dir("two")]);
    fs.insert_dir(r"C:\m\one", vec![dir("inner"), file("x.txt", 1)]);
    fs.insert_many(r"C:\m\one\inner", 1);
    fs.insert_many(r"C:\m\two", 1);
    fs.insert_many(r"C:\elsewhere", 1);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m\one");
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.dispatch_action(crate::explorer::ViewColumns);
    cx.simulate_keystrokes("down right");
    wait_until(cx, &view, "into inner", loaded(r"C:\m\one\inner"));
    assert_eq!(view_mode(&view, cx), ViewMode::Columns);
    cx.simulate_keystrokes("left");
    wait_until(cx, &view, "back up", loaded(r"C:\m\one"));
    // Sideways, as clicking a folder in the parent column does
    go(&view, cx, r"C:\m\two");
    assert_eq!(view_mode(&view, cx), ViewMode::Columns);
    assert_eq!(remembered(cx, r"C:\m\one\inner"), None);
    assert_eq!(remembered(cx, r"C:\m\two"), None);
    assert_eq!(remembered_count(cx), 1);

    go(&view, cx, r"C:\elsewhere");
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
}

/// Search results aren't a folder: changing the view there records nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_results_record_nothing(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\proj", vec![dir("docs"), file("notes.txt", 1)]);
    fs.insert_dir(r"C:\proj\docs", vec![file("report.md", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\proj");
    wait_until(cx, &view, "load", loaded(r"C:\proj"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 1);
    assert!(view.update(cx, |v, _| v.search.mode));
    view.update(cx, |v, cx| v.set_sort(by_size_descending(), cx));
    assert_eq!(remembered_count(cx), 0);
}

/// A view picked while the folder is still opening belongs to that folder; a folder that fails to
/// open leaves the tab showing the previous folder its own way.
#[gpui::test]
fn picks_while_opening_and_failed_opens(cx: &mut TestAppContext) {
    let fs = two_folders();
    fs.hang(r"C:\b");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    view.update(cx, |v, cx| v.set_sort(by_size_descending(), cx));

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), NavKind::New, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        sort_of(&view, cx),
        (SortColumn::Name, true),
        "B's defaults show at once"
    );
    cx.simulate_keystrokes("ctrl-shift-2");
    fs.release_all();
    wait_until(cx, &view, "b opened", loaded(r"C:\b"));
    assert_eq!(
        remembered(cx, r"C:\b").map(|v| v.view),
        Some(ViewMode::Icons)
    );
    assert_eq!(
        remembered(cx, r"C:\a").map(|v| v.view),
        Some(ViewMode::Details),
        "A keeps what was picked there"
    );

    // Back in A (Details, by size), a folder that doesn't exist fails: A stays as it was
    go(&view, cx, r"C:\a");
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\missing"), NavKind::New, cx);
    });
    wait_until(cx, &view, "error shown", |v| v.error.is_some());
    wait_until(cx, &view, "a again", loaded(r"C:\a"));
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
    assert_eq!(sort_of(&view, cx), (SortColumn::Size, false));
}

/// Saved to `folder_views.json` in the background and read back at the next start.
#[gpui::test]
fn remembered_views_survive_a_restart(cx: &mut TestAppContext) {
    // The "restart" below puts a new list in the same window: the old one, with the keyboard,
    // is simply gone, which a real restart never shows.
    crate::workspace::allow_focus_loss();
    let tmp_dir = tempfile::tempdir().unwrap();
    let file = tmp_dir.path().join("folder_views.json");
    cx.update(|cx| {
        FolderViewStore::init(Some(file.clone()), cx);
    });
    let (view, cx) = setup(cx, two_folders(), Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    cx.simulate_keystrokes("ctrl-shift-2");
    // Past the save delay; the writer thread then writes the file
    cx.executor().advance_clock(Duration::from_secs(1));
    let deadline = Instant::now() + Duration::from_secs(20);
    while crate::folder_views::load(&file).map_or(true, |v| v.is_empty()) {
        assert!(Instant::now() < deadline, "folder views were not saved");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }

    // "Restart": a fresh store reads the file, a new window opens A the remembered way
    cx.update(|_, cx| {
        FolderViewStore::init(Some(file.clone()), cx);
    });
    let services = Services {
        fs: two_folders(),
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let again = cx.update(|window, cx| {
        cx.new(|cx| {
            Explorer::new(
                services,
                PathBuf::from(r"C:\a"),
                None,
                Instant::now(),
                window,
                cx,
            )
        })
    });
    wait_until(cx, &again, "load a after restart", loaded(r"C:\a"));
    assert_eq!(view_mode(&again, cx), ViewMode::Icons);
}

fn downloads_shell() -> Arc<FakeShell> {
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Downloads".into(),
        path: PathBuf::from(r"C:\Users\me\Downloads"),
        kind: PlaceKind::Folder(KnownFolder::Downloads),
    });
    shell
}

fn downloads_fs() -> Arc<FakeFs> {
    let fs = two_folders();
    fs.insert_dir(r"C:\Users\me\Downloads", vec![file("a.zip", 1)]);
    fs.insert_dir(r"C:\Other\Downloads", vec![file("b.zip", 1)]);
    fs
}

fn places_loaded(v: &Explorer) -> bool {
    v.places
        .iter()
        .any(|p| matches!(p.kind, PlaceKind::Folder(KnownFolder::Downloads)))
}

/// #248: Downloads (the known folder) opens newest first when it has no remembered view; any other
/// folder, even one named Downloads, keeps the defaults.
#[gpui::test]
fn downloads_opens_by_date_modified_newest_first(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, downloads_fs(), downloads_shell(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    wait_until(cx, &view, "places", places_loaded);

    go(&view, cx, r"C:\Users\me\Downloads");
    assert_eq!(sort_of(&view, cx), (SortColumn::Modified, false));
    assert_eq!(remembered(cx, r"C:\Users\me\Downloads"), None, "not saved");
    go(&view, cx, r"C:\Other\Downloads");
    assert_eq!(
        sort_of(&view, cx),
        (SortColumn::Name, true),
        "not the known folder"
    );
    go(&view, cx, r"C:\a");
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, true));
}

/// A view picked in Downloads is remembered and wins over its default.
#[gpui::test]
fn a_remembered_downloads_view_wins(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, downloads_fs(), downloads_shell(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    wait_until(cx, &view, "places", places_loaded);

    go(&view, cx, r"C:\Users\me\Downloads");
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Name, true, false), cx);
    });
    assert!(remembered(cx, r"C:\Users\me\Downloads").is_some());
    go(&view, cx, r"C:\a");
    go(&view, cx, r"C:\Users\me\Downloads");
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, true));
}

/// Starting in Downloads, before the places have arrived: the default is applied when they do.
#[gpui::test]
fn downloads_default_applies_when_the_places_arrive(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        downloads_fs(),
        downloads_shell(),
        r"C:\Users\me\Downloads",
    );
    wait_until(cx, &view, "load", loaded(r"C:\Users\me\Downloads"));
    wait_until(cx, &view, "places", places_loaded);
    wait_until(cx, &view, "newest first", |v| {
        v.sort.column == SortColumn::Modified && !v.sort.ascending
    });
}

fn grouped(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.group_choice().on)
}

/// #905, #478: a folder never set takes the view and sort of the nearest folder above it that
/// was, and the grouping of the nearest one that picked it; nothing is recorded for it. Once it
/// picks a view of its own, the folders inside it follow that one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folders_inside_take_the_view_of_the_folder_above(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\top", vec![dir("mid"), file("t.txt", 1)]);
    fs.insert_dir(
        r"C:\top\mid",
        vec![dir("deep"), file("small.txt", 1), file("big.txt", 9)],
    );
    fs.insert_dir(r"C:\top\mid\deep", vec![file("x.txt", 1)]);
    fs.insert_dir(r"C:\elsewhere", vec![file("y.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\top");
    wait_until(cx, &view, "top", loaded(r"C:\top"));
    cx.simulate_keystrokes("ctrl-shift-2");
    view.update(cx, |v, cx| v.set_sort(by_size_descending(), cx));
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::GroupBy(None));
    assert!(grouped(&view, cx));

    go(&view, cx, r"C:\top\mid");
    assert_eq!(view_mode(&view, cx), ViewMode::Icons, "the view from above");
    assert_eq!(sort_of(&view, cx), (SortColumn::Size, false));
    assert!(grouped(&view, cx), "the grouping from above");
    assert_eq!(remembered(cx, r"C:\top\mid"), None, "nothing recorded");

    // Mid picks Details: deep takes mid's view and sort, and still top's grouping.
    cx.simulate_keystrokes("ctrl-shift-6");
    assert_eq!(
        remembered(cx, r"C:\top\mid").and_then(|v| v.picked.group),
        None,
        "the grouping stays top's"
    );
    go(&view, cx, r"C:\top\mid\deep");
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
    assert_eq!(sort_of(&view, cx), (SortColumn::Size, false));
    assert!(grouped(&view, cx));

    go(&view, cx, r"C:\elsewhere");
    assert_eq!(view_mode(&view, cx), ViewMode::Details);
    assert_eq!(sort_of(&view, cx), (SortColumn::Name, true));
    assert!(!grouped(&view, cx), "the setting's default elsewhere");
}

/// #916: a folder that is mostly pictures and videos opens in Icons when nothing of its own is
/// remembered there, decided from its listing and recorded nowhere. A view picked there wins, and
/// other folders keep the defaults.
#[gpui::test]
fn picture_folders_open_in_icons(cx: &mut TestAppContext) {
    let pictures: Vec<Entry> = (0..6)
        .map(|i| file(&format!("IMG_{i:04}.jpg"), 10))
        .chain([file("notes.txt", 1)])
        .collect();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\photos", pictures.clone());
    fs.insert_dir(r"C:\mine", pictures);
    fs.insert_dir(r"C:\docs", vec![file("a.txt", 1), file("b.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\docs");
    wait_until(cx, &view, "docs", loaded(r"C:\docs"));
    assert_eq!(view_mode(&view, cx), ViewMode::Details);

    go(&view, cx, r"C:\photos");
    wait_until(cx, &view, "icons for pictures", |v| {
        v.view_mode == ViewMode::Icons
    });
    assert_eq!(remembered(cx, r"C:\photos"), None, "decided, not recorded");
    go(&view, cx, r"C:\docs");
    assert_eq!(view_mode(&view, cx), ViewMode::Details);

    go(&view, cx, r"C:\mine");
    wait_until(cx, &view, "icons", |v| v.view_mode == ViewMode::Icons);
    cx.simulate_keystrokes("ctrl-shift-6");
    assert_eq!(
        remembered(cx, r"C:\mine").map(|v| v.view),
        Some(ViewMode::Details)
    );
    go(&view, cx, r"C:\docs");
    go(&view, cx, r"C:\mine");
    cx.run_until_parked();
    assert_eq!(
        view_mode(&view, cx),
        ViewMode::Details,
        "the view picked there wins"
    );
}

/// #1020: with folder views remembered, a column switched on in a folder is the folder's own: the
/// setting stays as it was and another folder keeps the app-wide columns; the folder gets it back.
#[gpui::test]
fn columns_are_remembered_per_folder(cx: &mut TestAppContext) {
    use crate::prefs::Col;
    let (view, cx) = setup(cx, two_folders(), Arc::default(), r"C:\a");
    wait_until(cx, &view, "load a", loaded(r"C:\a"));
    cx.update(|_, cx| {
        crate::prefs::apply(&SettingsStore::global(cx).read(cx).settings.clone(), cx);
    });
    let shows = |view: &Entity<Explorer>, cx: &mut VisualTestContext, col: Col| {
        view.update(cx, |v, _| {
            v.header_columns_for_test().iter().any(|(c, ..)| *c == col)
        })
    };
    assert!(!shows(&view, cx, Col::Attributes));
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_header_menu(gpui::point(gpui::px(300.), gpui::px(60.)), window, cx);
        });
    });
    run_command(&view, cx, MenuCommand::ToggleColumn(Col::Attributes));
    assert!(shows(&view, cx, Col::Attributes), "shown in this folder");
    assert!(
        !cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.show_attributes),
        "not app-wide"
    );
    assert!(
        remembered(cx, r"C:\a")
            .and_then(|v| v.picked.columns)
            .is_some_and(|c| c.shown(Col::Attributes)),
        "remembered for the folder"
    );

    go(&view, cx, r"C:\b");
    assert!(
        !shows(&view, cx, Col::Attributes),
        "another folder keeps the app-wide columns"
    );
    go(&view, cx, r"C:\a");
    assert!(shows(&view, cx, Col::Attributes), "back with its folder");
}

/// #489: every group collapses and expands at once, from the commands (no key by default) and
/// from a group header's menu.
#[gpui::test]
fn every_group_collapses_and_expands_at_once(cx: &mut TestAppContext) {
    use crate::explorer::groups::Row;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![dir("docs"), file("apple.txt", 1), file("banana.txt", 1)],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\c");
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    change_settings(cx, |s| s.group_rows = true);
    wait_until(cx, &view, "grouped", |v| v.groups().is_some());
    let collapsed = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        view.update(cx, |v, _| {
            v.groups().map_or(0, |g| {
                g.rows
                    .iter()
                    .filter(|r| {
                        matches!(
                            r,
                            Row::Header {
                                collapsed: true,
                                ..
                            }
                        )
                    })
                    .count()
            })
        })
    };
    cx.dispatch_action(crate::explorer::CollapseAllGroups);
    cx.run_until_parked();
    assert_eq!(collapsed(&view, cx), 3, "the folder, A and B");

    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_group_menu(gpui::point(gpui::px(200.), gpui::px(120.)), window, cx);
        });
    });
    let labels = menu_labels(&view, cx).expect("the group menu");
    assert!(labels.contains(&t!("menu.expand_all_groups").into_owned()));
    assert!(labels.contains(&format!("{} ›", t!("menu.group_by"))));
    run_command(&view, cx, MenuCommand::ExpandAllGroups);
    assert_eq!(collapsed(&view, cx), 0);

    cx.dispatch_action(crate::explorer::CollapseAllGroups);
    cx.run_until_parked();
    cx.dispatch_action(crate::explorer::ExpandAllGroups);
    cx.run_until_parked();
    assert_eq!(collapsed(&view, cx), 0);
}
