// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the Sort button's flyout and the background menu's "Sort by" submenu
//! (`explorer/sortopts.rs`, #179): both sort the list as a header click does, in every view.

use gpui::{Bounds, Modifiers, Pixels, px};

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

/// The flyout has the columns and the directions. Picking a column sorts as its header would
/// (sizes start largest first), the flyout stays open for a direction, the choice is remembered
/// for the folder, and Esc closes it.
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
    // The column already sorted by turns the other way, and back.
    for ascending in [true, false] {
        click(cx, "sort-by-size");
        let sort = view.update(cx, |v, _| v.sort);
        assert_eq!((sort.column, sort.ascending), (SortColumn::Size, ascending));
    }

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
                t!("preview.duration").into_owned(),
                t!("preview.bitrate").into_owned(),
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
    for id in ["group-off", "group-by-sort", "group-other"] {
        assert_drawn(cx, id);
    }
    click(cx, "group-other");
    for id in ["group-by-type", "folders-own-group"] {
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
    close_flyout(&view, cx);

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
    close_flyout(&view, cx);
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

fn change_settings(cx: &mut VisualTestContext, f: impl FnOnce(&mut crate::settings::Settings)) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
    });
    cx.run_until_parked();
}

fn open_folder(view: &Entity<Explorer>, cx: &mut VisualTestContext, path: &'static str) {
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(path), NavKind::New, cx);
    });
    wait_until(cx, view, path, loaded(path));
}

/// #1748, #1749: the default grouping in Settings (here by Type) is the grouping of a folder
/// that has none of its own, in Details, Icons and List alike: the sections are drawn where the
/// view has them, and the List view has none, as before.
#[gpui::test]
fn the_default_grouping_reaches_every_view(cx: &mut TestAppContext) {
    use crate::explorer::groups::{Grouping, Row};
    use crate::settings::SortBy;
    let (view, cx) = folder_with_dirs(cx);
    assert!(!view.update(cx, |v, _| v.group_choice().on));
    change_settings(cx, |s| {
        s.group_rows = true;
        s.group_by = Some(SortBy::Type);
    });
    let by_type = Grouping {
        on: true,
        by: Some(SortColumn::Type),
        folders_own: false,
    };
    let choice = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.group_choice());
    assert_eq!(choice(cx), by_type, "Details");
    wait_until(cx, &view, "sections", |v| v.groups().is_some());
    let headers = view.update(cx, |v, _| {
        v.groups().map_or_default(|g| {
            g.rows
                .iter()
                .filter(|r| matches!(r, Row::Header { .. }))
                .count()
        })
    });
    assert_eq!(headers, 3, "folder, JPEG and text groups");

    cx.simulate_keystrokes("ctrl-shift-2");
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::Icons);
    assert_eq!(choice(cx), by_type, "Icons");
    wait_until(cx, &view, "grid sections", |v| v.grid_groups().is_some());

    cx.simulate_keystrokes("ctrl-shift-5");
    assert_eq!(view.update(cx, |v, _| v.view_mode), ViewMode::List);
    assert_eq!(choice(cx), by_type, "List");
    assert!(
        view.update(cx, |v, _| v.groups().is_none() && v.grid_groups().is_none()),
        "the List view has no sections"
    );
    cx.simulate_keystrokes("ctrl-shift-6");
    wait_until(cx, &view, "sections again", |v| v.groups().is_some());
}

/// #1748: folders as a group of their own is part of the default grouping too, and reaches the
/// folders that have none of their own.
#[gpui::test]
fn the_default_grouping_can_keep_folders_apart(cx: &mut TestAppContext) {
    let (view, cx) = folder_with_dirs(cx);
    change_settings(cx, |s| {
        s.group_rows = true;
        s.group_folders_own = true;
    });
    let grouping = view.update(cx, |v, _| v.group_choice());
    assert!(grouping.on && grouping.by.is_none() && grouping.folders_own);
    change_settings(cx, |s| s.group_folders_own = false);
    assert!(!view.update(cx, |v, _| v.group_choice().folders_own));
}

/// The sections' labels, in order.
fn section_names(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    use crate::explorer::groups::Row;
    view.update(cx, |v, _| {
        v.groups().map_or_default(|g| {
            g.rows
                .iter()
                .filter_map(|r| match r {
                    Row::Header { label, .. } => Some(label.to_string()),
                    Row::Item(_) => None,
                })
                .collect()
        })
    })
}

/// #1814: grouped by name, a folder goes into the group of its letter, and "Folders as their own
/// group" keeps it apart, from the Sort panel as from Settings. Within the group it goes where
/// "Folders" puts it.
#[gpui::test]
fn grouped_by_name_folders_join_their_letters(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\n",
        vec![
            file("a.txt", 1),
            file("b1.txt", 1),
            dir("beta"),
            file("z.txt", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\n");
    wait_until(cx, &view, "load", loaded(r"C:\n"));
    click(cx, "sort-options");
    click(cx, "group-other");
    click(cx, "group-by-name");
    wait_until(cx, &view, "in its letter, before the files", |v| {
        names(v) == ["a.txt", "beta", "b1.txt", "z.txt"]
    });
    assert_eq!(section_names(&view, cx), ["A", "B", "Z"]);

    click(cx, "folders-own-group");
    wait_until(cx, &view, "apart", |v| {
        names(v) == ["beta", "a.txt", "b1.txt", "z.txt"]
    });
    assert_eq!(
        section_names(&view, cx).len(),
        4,
        "the folders' and A, B, Z"
    );
    click(cx, "folders-own-group");
    wait_until(cx, &view, "in its letter again", |v| {
        names(v) == ["a.txt", "beta", "b1.txt", "z.txt"]
    });

    click(cx, "folder-order-mixed");
    wait_until(cx, &view, "among the files of its letter", |v| {
        names(v) == ["a.txt", "b1.txt", "beta", "z.txt"]
    });
    assert_eq!(section_names(&view, cx), ["A", "B", "Z"]);
}

/// #1814: the default grouping by name in Settings takes the folders in too, and keeps them apart
/// with its own "Folders as their own group".
#[gpui::test]
fn the_default_grouping_by_name_takes_folders_in(cx: &mut TestAppContext) {
    let (view, cx) = folder_with_dirs(cx);
    change_settings(cx, |s| s.group_rows = true);
    wait_until(cx, &view, "in its letter", |v| {
        names(v) == ["a.jpg", "b.txt", "c.txt", "zeta"]
    });
    assert_eq!(section_names(&view, cx), ["A", "B", "C", "Z"]);
    change_settings(cx, |s| s.group_folders_own = true);
    wait_until(cx, &view, "apart", |v| {
        names(v) == ["zeta", "a.jpg", "b.txt", "c.txt"]
    });
}

/// #1814: "Folders as their own group" is greyed out where it changes nothing (not grouped, or
/// grouped by type with folders before files): a click on it in the Sort panel does nothing, and
/// what was picked is kept for a grouping it counts in.
#[gpui::test]
fn folders_as_their_own_group_is_grey_where_it_does_nothing(cx: &mut TestAppContext) {
    let (view, cx) = folder_with_dirs(cx);
    let own = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.group_choice().folders_own);
    click(cx, "sort-options");
    click(cx, "group-other");
    click(cx, "folders-own-group");
    assert!(!own(cx), "not grouped");
    click(cx, "group-by-type");
    click(cx, "folders-own-group");
    assert!(!own(cx), "by type, folders are a group anyway");
    click(cx, "group-by-modified");
    click(cx, "folders-own-group");
    assert!(own(cx), "by a date it counts");
    click(cx, "group-by-type");
    click(cx, "folders-own-group");
    assert!(own(cx), "kept as it was, for a grouping it counts in");
}

/// #1748, #1749, #478: a folder that picked its own grouping keeps it when the default changes,
/// and the folders that didn't follow the default.
#[gpui::test]
fn a_folder_with_its_own_grouping_keeps_it(cx: &mut TestAppContext) {
    use crate::explorer::groups::Grouping;
    use crate::settings::SortBy;
    let (view, cx) = folder_with_dirs(cx);
    change_settings(cx, |s| {
        s.group_rows = true;
        s.group_by = Some(SortBy::Type);
    });
    click(cx, "sort-options");
    click(cx, "group-off");
    close_flyout(&view, cx);
    assert!(
        !view.update(cx, |v, _| v.group_choice().on),
        "its own: none"
    );

    change_settings(cx, |s| s.group_by = Some(SortBy::Size));
    assert!(
        !view.update(cx, |v, _| v.group_choice().on),
        "the default changed, its own stays"
    );
    open_folder(&view, cx, r"C:\other");
    assert_eq!(
        view.update(cx, |v, _| v.group_choice()),
        Grouping {
            on: true,
            by: Some(SortColumn::Size),
            folders_own: false,
        },
        "another folder follows the default"
    );
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back", loaded(r"C:\g"));
    assert!(!view.update(cx, |v, _| v.group_choice().on));
}

/// #1749: a folder never opened, with no folder above it remembered, takes the default sort and
/// the default grouping (by the sort's column), not Name.
#[gpui::test]
fn a_new_folder_takes_the_default_sort_and_grouping(cx: &mut TestAppContext) {
    use crate::explorer::groups::Grouping;
    use crate::settings::SortBy;
    let (view, cx) = folder_with_dirs(cx);
    change_settings(cx, |s| {
        s.sort_by = SortBy::Size;
        s.group_rows = true;
    });
    open_folder(&view, cx, r"C:\other");
    assert_eq!(
        view.update(cx, |v, _| (v.sort.column, v.group_choice())),
        (
            SortColumn::Size,
            Grouping {
                on: true,
                by: None,
                folders_own: false,
            }
        )
    );
}

/// `id` is drawn (the flyout is open), without clicking it.
fn assert_drawn(cx: &mut VisualTestContext, id: &'static str) {
    assert!(drawn(cx, id), "{id} in the flyout");
}

/// Whether `id` is drawn now.
fn drawn(cx: &mut VisualTestContext, id: &'static str) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(id).is_some()
}

/// Where `id` is drawn now.
fn bounds(cx: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"))
}

/// Esc until the flyout is closed: a submenu goes first.
fn close_flyout(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    for _ in 0..3 {
        if !is_open(view, cx) {
            return;
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    assert!(!is_open(view, cx), "Esc closes the flyout");
}

/// The pointer comes to rest on `id`, and `ms` go by.
fn hover(cx: &mut VisualTestContext, id: &'static str, ms: u64) {
    let at = bounds(cx, id).center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.run_until_parked();
    wait(cx, ms);
}

/// `ms` go by.
fn wait(cx: &mut VisualTestContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

/// What starts at the flyout's left edge, the heading's.
const ON_THE_EDGE: [&str; 6] = [
    "sort-columns",
    "group-heading",
    "group-by",
    "folders-heading",
    "folder-order",
    "for-subfolders-check",
];

/// The choices side by side in one row: their track, and each one's text, or itself for an arrow.
const SIDE_BY_SIDE: [(&str, &[&str]); 3] = [
    ("sort-direction", &["sort-ascending", "sort-descending"]),
    (
        "group-by",
        &["group-off-text", "group-by-sort-text", "group-other-text"],
    ),
    (
        "folder-order",
        &[
            "folder-order-first-text",
            "folder-order-always-first-text",
            "folder-order-mixed-text",
        ],
    ),
];

/// The columns in the flyout and its submenu, in rows of two: the first and the last of them.
const COLUMN_ROWS: [[&str; 2]; 2] = [
    ["sort-by-name-text", "sort-by-modified-text"],
    ["sort-by-length-text", "sort-by-bitrate-text"],
];
const SUBMENU_ROWS: [[&str; 2]; 2] = [
    ["group-by-name-text", "group-by-modified-text"],
    ["group-by-length-text", "group-by-bitrate-text"],
];

/// What starts as far into the submenu as the flyout's edge into it.
const IN_SUBMENU: [&str; 2] = ["group-columns", "folders-own-group-check"];

/// What isn't where it should be in a track of columns: each row on one line inside it, and the
/// rows under one another.
fn columns_misaligned(
    cx: &mut VisualTestContext,
    track: &'static str,
    rows: [[&'static str; 2]; 2],
) -> Vec<String> {
    let near = |a: Pixels, b: Pixels| (a - b).abs() <= px(0.5);
    let at = bounds(cx, track);
    let [top, bottom] = rows.map(|row| row.map(|id| bounds(cx, id)));
    let mut wrong = Vec::new();
    for [left, right] in [top, bottom] {
        let one_line = near(left.center().y, right.center().y)
            && left.size.height < crate::theme::h_ctl_sm() * 1.5;
        if !one_line || left.right() > right.left() || right.right() > at.right() {
            wrong.push(format!("{left:?} and {right:?} aren't a row in {at:?}"));
        }
    }
    if !near(top[0].left(), bottom[0].left()) || !near(top[1].left(), bottom[1].left()) {
        wrong.push(format!("{top:?} and {bottom:?} aren't under one another"));
    }
    wrong
}

/// What isn't where it should be in the open flyout ([`the_sort_flyout_lines_up`]).
fn flyout_misaligned(cx: &mut VisualTestContext) -> Vec<String> {
    let mut wrong = Vec::new();
    let near = |a: Pixels, b: Pixels| (a - b).abs() <= px(0.5);
    let heading = bounds(cx, "sort-heading");
    let edge = heading.left();
    for id in ON_THE_EDGE {
        let at = bounds(cx, id).left();
        if !near(at, edge) {
            wrong.push(format!("{id} starts at {at:?}, the heading at {edge:?}"));
        }
    }
    wrong.extend(columns_misaligned(cx, "sort-columns", COLUMN_ROWS));
    let end = bounds(cx, "sort-columns").right();
    // Less than two lines of a button's height.
    let row_h = crate::theme::h_ctl_md() * 1.5;
    for (track, texts) in SIDE_BY_SIDE {
        let at = bounds(cx, track);
        if !near(at.right(), end) || at.size.height >= row_h {
            wrong.push(format!("{track} {at:?} isn't one row that ends at {end:?}"));
        }
        let mut from = at.left();
        for &id in texts {
            let text = bounds(cx, id);
            if text.left() < from || text.right() > at.right() || text.size.height >= row_h {
                wrong.push(format!("{id} {text:?} runs over in {at:?}"));
            }
            from = text.right();
        }
    }
    let flyout = bounds(cx, "sort-flyout");
    let window = cx.update(|window, _| window.viewport_size());
    let inside = |b: Bounds<Pixels>| {
        b.left() >= px(0.) && b.right() <= window.width && b.bottom() <= window.height
    };
    if !inside(flyout) {
        wrong.push(format!(
            "the flyout {flyout:?} leaves the window {window:?}"
        ));
    }
    // The submenu opens beside the flyout, its first row level with what opened it.
    let inset = edge - flyout.left();
    click(cx, "group-other");
    let sub = bounds(cx, "sort-submenu");
    for id in IN_SUBMENU {
        let at = bounds(cx, id).left() - sub.left();
        if !near(at, inset) {
            wrong.push(format!(
                "{id} starts {at:?} into its submenu, not {inset:?}"
            ));
        }
    }
    // Overlapping the flyout by as much as a menu's submenu does its menu, no more.
    let overlap = px(2.5);
    let beside = sub.left() >= flyout.right() - overlap || sub.right() <= flyout.left() + overlap;
    if !beside || !inside(sub) {
        wrong.push(format!(
            "the submenu {sub:?} isn't beside the flyout {flyout:?} in {window:?}"
        ));
    }
    wrong.extend(columns_misaligned(cx, "group-columns", SUBMENU_ROWS));
    let first = bounds(cx, SUBMENU_ROWS[0][0]);
    let opener = bounds(cx, "group-other");
    if !near(first.center().y, opener.center().y) {
        wrong.push(format!(
            "the submenu starts at {first:?}, not level with {opener:?}"
        ));
    }
    wrong
}

/// The headings, the tracks and the subfolders' box start at one left edge; the tracks end at one
/// right edge, their texts clear of one another; the columns are in rows of two under one another;
/// no text takes two lines; the submenu's parts start as far into it. In every language, at 80%,
/// 100% and 150%.
#[gpui::test]
fn the_sort_flyout_lines_up(cx: &mut TestAppContext) {
    let (view, cx) = sized_folder(cx);
    // Tall enough for the "Group by" submenu to start on its row at 150%.
    cx.simulate_resize(gpui::size(px(1800.), px(1600.)));
    click(cx, "sort-options");
    assert!(is_open(&view, cx));
    let runs = arke_lang::codes().map(|locale| (locale, 100)).chain([
        ("en", 80),
        ("de", 150),
        ("ja", 150),
    ]);
    let mut wrong = Vec::new();
    for (locale, scale) in runs {
        rust_i18n::set_locale(locale);
        crate::theme::set_scale(scale);
        wrong.extend(
            flyout_misaligned(cx)
                .into_iter()
                .map(|w| format!("{locale} at {scale}%: {w}")),
        );
    }
    rust_i18n::set_locale("en");
    crate::theme::set_scale(100);
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The direction is one row of two buttons, not two rows: side by side, as tall as one another.
#[gpui::test]
fn ascending_and_descending_sit_side_by_side(cx: &mut TestAppContext) {
    let (view, cx) = sized_folder(cx);
    click(cx, "sort-options");
    let (up, down) = (bounds(cx, "sort-ascending"), bounds(cx, "sort-descending"));
    assert!(
        (up.top() - down.top()).abs() <= px(0.5) && up.right() <= down.left(),
        "{up:?} beside {down:?}"
    );
    click(cx, "sort-descending");
    wait_until(cx, &view, "name, Z to A", |v| {
        names(v) == ["c.jpg", "b.txt", "a.txt"]
    });
    assert!(is_open(&view, cx), "stays open");
    // The columns are listed once: the grouping's are in its submenu only.
    assert!(!drawn(cx, "group-by-type"));
}

/// The submenu opens as the background menu's do: once the pointer has rested on "Other" for a
/// moment, or at once on a click. Resting on another choice closes it; passing over one on the way
/// into it doesn't. A pick leaves it open, as the flyout stays open for a column; Esc closes the
/// submenu, then the flyout.
#[gpui::test]
fn the_sort_flyouts_submenu_opens_on_hover(cx: &mut TestAppContext) {
    let (view, cx) = folder_with_dirs(cx);
    click(cx, "sort-options");
    hover(cx, "group-other", 50);
    assert!(!drawn(cx, "sort-submenu"), "not at once");
    wait(cx, 300);
    assert!(drawn(cx, "sort-submenu"), "after a moment");
    // On its way into the submenu, the pointer crosses where folders go.
    hover(cx, "folder-order-mixed", 50);
    hover(cx, "group-by-type", 300);
    assert!(drawn(cx, "sort-submenu"), "the submenu stays");
    click(cx, "group-by-type");
    wait_until(cx, &view, "grouped by type", |v| {
        names(v) == ["zeta", "a.jpg", "b.txt", "c.txt"]
    });
    assert!(drawn(cx, "sort-submenu"), "a pick leaves it open");
    hover(cx, "sort-by-size", 300);
    assert!(!drawn(cx, "sort-submenu"), "resting on a column closes it");
    click(cx, "group-other");
    assert!(drawn(cx, "sort-submenu"), "a click opens it at once");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!drawn(cx, "sort-submenu"), "Esc closes the submenu");
    assert!(is_open(&view, cx), "and leaves the flyout");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!is_open(&view, cx), "Esc again closes the flyout");
}
