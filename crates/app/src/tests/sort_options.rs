//! GPUI tests for the Sort button's flyout and the background menu's "Sort by" submenu
//! (`explorer/sortopts.rs`, #179): both sort the list as a header click does, in every view.

use gpui::Modifiers;

use super::*;
use crate::explorer::ViewMode;
use crate::folder_views::FolderViewStore;

/// Sizes 5, 9 and 1: by name a, b, c; largest first b, a, c; smallest first c, a, b.
fn sized_folder(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\s",
        vec![file("a.txt", 5), file("b.txt", 9), file("c.jpg", 1)],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    assert_eq!(
        view.update(cx, |v, _| names(v)),
        ["a.txt", "b.txt", "c.jpg"]
    );
    (view, cx)
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

fn is_open(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.sort_options.is_open())
}

/// Opens the background menu and its "Sort by" submenu (right after "View").
fn open_sort_submenu(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    right_click(view, cx, None);
    let labels = menu_labels(view, cx).expect("background menu");
    let sort_by = format!("{} ›", t!("settings.sort_by"));
    let ix = labels
        .iter()
        .position(|l| *l == sort_by)
        .unwrap_or_else(|| panic!("no Sort by in {labels:?}"));
    assert_eq!(labels[ix - 1], format!("{} ›", t!("menu.view")));
    super::popup_menus::highlight_row(cx, &t!("settings.sort_by"));
    cx.simulate_keystrokes("right");
}

fn submenu_checks(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map_or_default(|m| m.checked_labels_at(1))
    })
}

/// The flyout lists the columns with the current one checked, then the directions. Picking a
/// column sorts as its header would (sizes start largest first), the flyout stays open for a
/// direction, the choice is remembered for the folder, and Esc closes it.
#[gpui::test]
fn the_sort_flyout_sorts_the_list(cx: &mut TestAppContext) {
    let (view, cx) = sized_folder(cx);
    click(cx, "sort-options");
    assert!(is_open(&view, cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    for id in [
        "sort-by-name",
        "sort-by-modified",
        "sort-by-type",
        "sort-by-size",
        "sort-by-created",
        "sort-by-extension",
        "sort-by-attributes",
        "sort-ascending",
        "sort-descending",
    ] {
        assert!(cx.debug_bounds(id).is_some(), "{id} in the flyout");
    }

    click(cx, "sort-by-size");
    wait_until(cx, &view, "largest first", |v| {
        names(v) == ["b.txt", "a.txt", "c.jpg"]
    });
    let sort = view.update(cx, |v, _| v.sort);
    assert_eq!(
        (sort.column, sort.ascending, sort.key_count()),
        (SortColumn::Size, false, 1),
        "the same as a click on the Size header"
    );
    assert!(is_open(&view, cx), "stays open");
    // The column already sorted by keeps its direction.
    click(cx, "sort-by-size");
    assert!(!view.update(cx, |v, _| v.sort.ascending));

    click(cx, "sort-ascending");
    wait_until(cx, &view, "smallest first", |v| {
        names(v) == ["c.jpg", "a.txt", "b.txt"]
    });
    let remembered = cx.update(|_, cx| {
        FolderViewStore::global(cx)
            .read(cx)
            .peek(Path::new(r"C:\s"))
    });
    assert_eq!(
        remembered.map(|v| (v.column, v.ascending)),
        Some((SortColumn::Size, true)),
        "remembered for the folder"
    );

    cx.simulate_keystrokes("escape");
    assert!(!is_open(&view, cx));
}

/// Icons have no headers: the flyout sorts them, and Details shows the same sort afterwards.
#[gpui::test]
fn the_sort_flyout_works_in_icons_view(cx: &mut TestAppContext) {
    let (view, cx) = sized_folder(cx);
    cx.dispatch_action(crate::explorer::ViewIcons);
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::Icons);
    click(cx, "sort-options");
    click(cx, "sort-descending");
    wait_until(cx, &view, "name, Z to A", |v| {
        names(v) == ["c.jpg", "b.txt", "a.txt"]
    });
    click(cx, "sort-by-size");
    wait_until(cx, &view, "largest first", |v| {
        names(v) == ["b.txt", "a.txt", "c.jpg"]
    });
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::Icons);
    assert_eq!(
        view.update(cx, |v, _| view_names(v)),
        ["b.txt", "a.txt", "c.jpg"]
    );

    cx.simulate_keystrokes("escape");
    assert!(!is_open(&view, cx));
    cx.dispatch_action(crate::explorer::ViewDetails);
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::Details);
    // The default columns, Size among them (the workspace applies them in the app).
    cx.update(|_, cx| {
        crate::prefs::apply(
            &crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .clone(),
            cx,
        );
    });
    let size = crate::prefs::Col::Size;
    assert!(
        super::tests_columns::header_read(cx).contains(&size.label().into_owned()),
        "the Size header is shown"
    );
    assert_eq!(
        view.update(cx, |v, _| v.sort.key_of(arke_core::SortColumn::Size)),
        Some((0, false)),
        "the Size header shows the sort"
    );
}

/// The empty-area menu has "Sort by" after "View", with the same choices and checks; picking one
/// sorts the list, in Icons too.
#[gpui::test]
fn the_background_menu_sorts_the_list(cx: &mut TestAppContext) {
    let (view, cx) = sized_folder(cx);
    open_sort_submenu(&view, cx);
    let level = view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map(|m| (m.depth(), m.labels_at(1)))
    });
    assert_eq!(
        level,
        Some((
            1,
            vec![
                t!("col.name").into_owned(),
                t!("col.modified").into_owned(),
                t!("col.type").into_owned(),
                t!("col.size").into_owned(),
                t!("col.created").into_owned(),
                t!("col.extension").into_owned(),
                crate::prefs::attributes_title().into_owned(),
                t!("col.dimensions").into_owned(),
                "—".to_owned(),
                t!("settings.ascending").into_owned(),
                t!("settings.descending").into_owned(),
                "—".to_owned(),
                t!("settings.folders_first").into_owned(),
                t!("settings.folders_always_first").into_owned(),
                t!("settings.folders_mixed").into_owned(),
                "—".to_owned(),
                format!("{} ›", t!("menu.group_by")),
            ]
        ))
    );
    assert_eq!(
        submenu_checks(&view, cx),
        [
            t!("col.name").into_owned(),
            t!("settings.ascending").into_owned(),
            t!("settings.folders_first").into_owned()
        ]
    );
    // Name, Date modified, Type, Size.
    cx.simulate_keystrokes("down down down enter");
    assert!(menu_labels(&view, cx).is_none(), "the menu closed");
    wait_until(cx, &view, "largest first", |v| {
        names(v) == ["b.txt", "a.txt", "c.jpg"]
    });

    cx.dispatch_action(crate::explorer::ViewIcons);
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::Icons);
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::SortDirection(true));
    wait_until(cx, &view, "smallest first", |v| {
        names(v) == ["c.jpg", "a.txt", "b.txt"]
    });
    open_sort_submenu(&view, cx);
    assert_eq!(
        submenu_checks(&view, cx),
        [
            t!("col.size").into_owned(),
            t!("settings.ascending").into_owned(),
            t!("settings.folders_first").into_owned()
        ]
    );
}

fn folder_with_dirs(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\g",
        vec![
            file("b.txt", 5),
            dir("zeta"),
            file("a.jpg", 9),
            file("c.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\g\zeta", vec![file("inner.txt", 1)]);
    fs.insert_dir(r"C:\other", vec![file("x.txt", 1), dir("sub")]);
    fs.insert_dir(r"C:\other\sub", vec![]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\g");
    wait_until(cx, &view, "load", loaded(r"C:\g"));
    (view, cx)
}

/// #402: the flyout's "Group by" groups by another column than the sort's: the groups follow
/// that column and the sort orders each. Picked for this folder only (#478), and remembered.
#[gpui::test]
fn the_sort_flyout_groups_by_another_column(cx: &mut TestAppContext) {
    let (view, cx) = folder_with_dirs(cx);
    click(cx, "sort-options");
    for id in [
        "group-off",
        "group-by-sort",
        "group-by-type",
        "folders-own-group",
    ] {
        assert_drawn(cx, id);
    }
    click(cx, "group-by-type");
    // By Type (the folder's group first), each by name.
    wait_until(cx, &view, "grouped by type", |v| {
        names(v) == ["zeta", "a.jpg", "b.txt", "c.txt"]
    });
    let grouping = view.update(cx, |v, _| v.group_choice());
    assert!(grouping.on && grouping.by == Some(SortColumn::Type));
    assert_eq!(
        view.update(cx, |v, _| (v.sort.column, v.sort.ascending)),
        (SortColumn::Name, true),
        "the sort stays"
    );
    let headers = view.update(cx, |v, _| {
        v.groups().map_or_default(|g| {
            g.rows
                .iter()
                .filter(|r| matches!(r, crate::explorer::groups::Row::Header { .. }))
                .count()
        })
    });
    assert_eq!(headers, 3, "folder, JPEG and text groups");
    let remembered = cx.update(|_, cx| {
        FolderViewStore::global(cx)
            .read(cx)
            .peek(Path::new(r"C:\g"))
    });
    assert_eq!(
        remembered.and_then(|v| v.picked.group),
        Some(grouping),
        "remembered for the folder"
    );
    cx.simulate_keystrokes("escape");

    // Another folder isn't grouped: the setting is still off.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\other"), NavKind::New, cx);
    });
    wait_until(cx, &view, "other", loaded(r"C:\other"));
    assert!(!view.update(cx, |v, _| v.group_choice().on));
    assert!(view.update(cx, |v, _| v.groups().is_none()));
    // Back: grouped by type again.
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back", loaded(r"C:\g"));
    wait_until(cx, &view, "grouped by type again", |v| {
        names(v) == ["zeta", "a.jpg", "b.txt", "c.txt"]
    });
}

/// #309: where folders go is picked per folder in the flyout and remembered; the setting stays
/// the default of the other folders.
#[gpui::test]
fn folder_order_is_picked_per_folder(cx: &mut TestAppContext) {
    let (view, cx) = folder_with_dirs(cx);
    assert_eq!(
        view.update(cx, |v, _| names(v)),
        ["zeta", "a.jpg", "b.txt", "c.txt"]
    );
    click(cx, "sort-options");
    click(cx, "folder-order-mixed");
    wait_until(cx, &view, "mixed with files", |v| {
        names(v) == ["a.jpg", "b.txt", "c.txt", "zeta"]
    });
    let remembered = cx.update(|_, cx| {
        FolderViewStore::global(cx)
            .read(cx)
            .peek(Path::new(r"C:\g"))
    });
    assert_eq!(
        remembered.and_then(|v| v.picked.folders),
        Some(crate::settings::FolderOrder::Mixed)
    );
    cx.simulate_keystrokes("escape");
    // A new default reaches other folders, not this one.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.folders = crate::settings::FolderOrder::AlwaysFirst,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.sort.mixed),
        "this folder keeps its own"
    );
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\other"), NavKind::New, cx);
    });
    wait_until(cx, &view, "other", loaded(r"C:\other"));
    assert_eq!(
        view.update(cx, |v, _| (v.sort.mixed, v.sort.always_first)),
        (false, true),
        "another folder takes the new default"
    );
}

/// `id` is drawn (the flyout is open), without clicking it.
fn assert_drawn(cx: &mut VisualTestContext, id: &'static str) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds(id).is_some(), "{id} in the flyout");
}
