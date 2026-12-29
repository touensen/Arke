// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for renaming mapped network drives and network places (`place_names.rs`,
//! `workspace/place_rename.rs`): the menu entry, the box in the sidebar and on Home, F2, and the
//! name showing wherever the drive's name does.

use std::sync::Arc;

use super::kit::{change, refresh};
use super::*;
use crate::settings::SettingsStore;
use crate::shell::{Place, PlaceKind};

const DRIVE: &str = r"Z:\";
const SHARE: &str = r"\\nas\docs";
/// The names the sidebar gives their rows by default.
const DRIVE_ROW: &str = r"docs (\\nas) (Z:)";
const SHARE_ROW: &str = "docs (nas)";

/// "Remove from the list" on the share, as the sidebar's menu does.
fn forget(cx: &mut VisualTestContext, share: &str) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.forget_share(Path::new(share), cx));
    });
    cx.run_until_parked();
}

fn names(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .place_names
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

/// A window on `C:\a`, with a mapped drive `Z:` (default name `docs (\\nas)`), a local drive and
/// the share `\\nas\docs` among the recent network places.
fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    window_with(cx, Vec::new())
}

/// [`window`], with `more` among the places the shell lists too.
fn window_with(
    cx: &mut TestAppContext,
    more: Vec<Place>,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    window_on(cx, Arc::new(FakeShell::default()), more)
}

/// [`window_with`] on `shell`.
fn window_on(
    cx: &mut TestAppContext,
    shell: Arc<FakeShell>,
    more: Vec<Place>,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_dir(DRIVE, Vec::new());
    fs.insert_dir(SHARE, Vec::new());
    shell.extra_places.lock().extend([
        Place {
            label: "Local Disk (C:)".into(),
            path: PathBuf::from(r"C:\"),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        },
        Place {
            label: r"docs (\\nas) (Z:)".into(),
            path: PathBuf::from(DRIVE),
            kind: PlaceKind::Drive {
                remote: true,
                space: None,
            },
        },
    ]);
    shell.extra_places.lock().extend(more);
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\a")(v) && v.places.len() > 2
    });
    change_shares(cx, |shares| *shares = vec![PathBuf::from(SHARE)]);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    refresh(cx);
    (ws, cx)
}

/// The sidebar draws a row with this label.
fn sidebar_shows(cx: &mut VisualTestContext, label: &str) -> bool {
    refresh(cx);
    let id: &'static str = Box::leak(format!("sidebar {label}").into_boxed_str());
    cx.debug_bounds(id).is_some()
}

/// Opens the menu of what is drawn as `selector` with a right click on it.
fn open_menu(cx: &mut VisualTestContext, selector: &str) {
    side_menus::right_click(cx, selector);
    // A menu still open from before may take the press to close.
    if side_menus::labels(cx).is_none() {
        side_menus::right_click(cx, selector);
    }
}

/// The labels of the menu of the sidebar row named `row`.
fn row_menu(cx: &mut VisualTestContext, row: &str) -> Vec<String> {
    open_menu(cx, &format!("sidebar {row}"));
    side_menus::labels(cx).expect("the row's menu opens")
}

/// The menu of the sidebar row named `row`, as drawn ([`side_menus::drawn`]).
fn row_menu_drawn(cx: &mut VisualTestContext, row: &str) -> Vec<String> {
    open_menu(cx, &format!("sidebar {row}"));
    side_menus::drawn(cx).expect("the row's menu opens")
}

/// Picks "Rename" in the menu of the sidebar row named `row`.
fn rename_from_menu(cx: &mut VisualTestContext, row: &str) {
    open_menu(cx, &format!("sidebar {row}"));
    side_menus::pick(cx, &t!("menu.rename"));
}

/// Opens This PC's drive `C:` with its chevron, so its folders have rows.
fn open_drive_c(cx: &mut VisualTestContext) {
    click_drawn(cx, r"chev-0-C:\");
    wait(cx, "C: never listed its folders", |cx| {
        sidebar_shows(cx, "a")
    });
}

/// Starts renaming the place at `path` from the menu of its sidebar row (named `row`), types
/// `name` and presses Enter.
fn rename(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str, row: &str, name: &str) {
    rename_from_menu(cx, row);
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).place_rename_input(Path::new(path))
        })
        .expect("the box is open");
    input.update(cx, |input, cx| input.set_text(name.to_owned(), cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

/// The rows of a tree folder's menu without its row of buttons, which is first or last with the
/// way the menu opens.
fn without_buttons(rows: &[String]) -> Vec<String> {
    let buttons = ["menu.cut", "menu.copy", "menu.rename", "menu.delete"].map(|key| t!(key));
    rows.iter()
        .filter(|row| !buttons.iter().any(|button| button == *row))
        .cloned()
        .collect()
}

/// Mapped drives and network places have "Rename" in their menu, for the name Arke shows, and a
/// folder of the tree for its own; a local drive doesn't.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_local_drive_cannot_be_renamed(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    let rename = t!("menu.rename").to_string();
    let has = |cx: &mut VisualTestContext, row: &str| row_menu(cx, row).contains(&rename);
    // Before any menu is open, which would take the click.
    open_drive_c(cx);
    assert!(has(cx, DRIVE_ROW), "mapped drive");
    assert!(has(cx, SHARE_ROW), "recent network place");
    assert!(!has(cx, "Local Disk (C:)"), "local drive");
    assert!(has(cx, "a"), "folder");
}

/// The box starts with the drive's own name (without its letter); the new name shows in the
/// sidebar with the letter, and Windows is not asked to change anything.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_mapped_drive_is_renamed_in_the_sidebar(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    assert!(sidebar_shows(cx, r"docs (\\nas) (Z:)"));
    rename_from_menu(cx, DRIVE_ROW);
    refresh(cx);
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).place_rename_input(Path::new(DRIVE))
        })
        .expect("the box is open");
    assert_eq!(
        input.read_with(cx, |i, _| i.text().to_owned()),
        r"docs (\\nas)"
    );
    assert!(
        cx.debug_bounds("place-rename-box").is_some(),
        "the sidebar row turned into a box"
    );
    input.update(cx, |input, cx| input.set_text("Backup", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        names(cx),
        vec![("z:".to_owned(), "Backup".to_owned())],
        "kept in Arke's settings"
    );
    assert!(ws.update(cx, |ws, cx| {
        ws.sidebar()
            .read(cx)
            .place_rename_input(Path::new(DRIVE))
            .is_none()
    }));
    assert!(sidebar_shows(cx, "Backup (Z:)"));
    assert!(!sidebar_shows(cx, r"docs (\\nas) (Z:)"));
}

/// An empty name, or the default one, brings the default name back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn an_empty_name_restores_the_default(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    rename(&ws, cx, DRIVE, DRIVE_ROW, "Backup");
    assert!(sidebar_shows(cx, "Backup (Z:)"));
    // The box starts with the custom name.
    rename_from_menu(cx, "Backup (Z:)");
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).place_rename_input(Path::new(DRIVE))
        })
        .unwrap();
    assert_eq!(input.read_with(cx, |i, _| i.text().to_owned()), "Backup");
    input.update(cx, |input, cx| input.set_text("   ", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(names(cx).is_empty());
    assert!(sidebar_shows(cx, r"docs (\\nas) (Z:)"));
    assert!(!sidebar_shows(cx, "Backup (Z:)"));

    rename(&ws, cx, SHARE, SHARE_ROW, "Team");
    assert_eq!(names(cx).len(), 1);
    rename(&ws, cx, SHARE, "Team", "docs (nas)");
    assert!(names(cx).is_empty(), "typing the default name restores it");
}

/// Escape leaves the name as it was.
#[gpui::test]
fn escape_keeps_the_old_name(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    rename_from_menu(cx, DRIVE_ROW);
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).place_rename_input(Path::new(DRIVE))
        })
        .unwrap();
    input.update(cx, |input, cx| input.set_text("Nope", cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(names(cx).is_empty());
    assert!(ws.update(cx, |ws, cx| {
        ws.sidebar()
            .read(cx)
            .place_rename_input(Path::new(DRIVE))
            .is_none()
    }));
    assert!(sidebar_shows(cx, r"docs (\\nas) (Z:)"));
}

/// A recent network place takes the name as it is; forgetting the place forgets the name.
#[gpui::test]
fn a_network_place_is_renamed_and_forgotten_with_its_name(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    assert!(sidebar_shows(cx, "docs (nas)"));
    rename(&ws, cx, SHARE, SHARE_ROW, "Team files");
    assert_eq!(
        names(cx),
        vec![(r"\\nas\docs".to_owned(), "Team files".to_owned())]
    );
    assert!(sidebar_shows(cx, "Team files"));
    forget(cx, SHARE);
    assert!(names(cx).is_empty());
}

/// A Windows network location shortcut and a remembered visit to the same share are one place in
/// the Network list, not two.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_share_with_a_network_shortcut_is_listed_once(cx: &mut TestAppContext) {
    let shortcut = Place {
        label: "Team files".into(),
        path: PathBuf::from(r"\\NAS\Docs"),
        kind: PlaceKind::Drive {
            remote: true,
            space: None,
        },
    };
    let (_ws, cx) = window_with(cx, vec![shortcut]);
    assert!(sidebar_shows(cx, "Team files"), "the shortcut is listed");
    assert!(
        !sidebar_shows(cx, SHARE_ROW),
        "the visited share is the same place and is not listed again"
    );
}

/// A share the user removed stays removed when it is opened again.
#[gpui::test]
fn a_removed_share_stays_removed_when_visited(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    assert!(sidebar_shows(cx, SHARE_ROW));
    forget(cx, SHARE);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.remember_share(Path::new(r"\\nas\docs\sub"), cx);
        });
    });
    cx.run_until_parked();
    assert!(!sidebar_shows(cx, SHARE_ROW));
}

/// #250: typing a removed share in the path bar is asking for it, so it is listed again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_removed_share_comes_back_when_typed(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    forget(cx, SHARE);
    refresh(cx);
    assert!(!sidebar_shows(cx, SHARE_ROW));
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input(SHARE);
    cx.simulate_keystrokes("enter");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "the share", loaded(SHARE));
    refresh(cx);
    assert!(sidebar_shows(cx, SHARE_ROW));
}

/// The name is the drive's name everywhere: tab title, window title, breadcrumb root, and the
/// search scope chip.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_name_shows_wherever_the_drive_does(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    rename(&ws, cx, DRIVE, DRIVE_ROW, "Backup");
    // "Search in this folder" on the drive, from C:\a: the search box names the drive. Wide
    // enough for the box to show its whole placeholder, which a screen reader reads as its name.
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    let search_in_drive = |cx: &mut VisualTestContext| {
        view.update_in(cx, |v, window, cx| {
            v.search_in_folder(PathBuf::from(DRIVE), window, cx);
        });
        super::search::search_box_name(cx)
    };
    assert_eq!(
        search_in_drive(cx),
        t!("filter.search_in_placeholder", name = "Backup (Z:)")
    );
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(DRIVE), NavKind::New, cx);
    });
    wait_until(cx, &view, "drive", loaded(DRIVE));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| v.tab_title().to_string()),
        "Backup (Z:)"
    );
    assert_eq!(cx.window_title().as_deref(), Some("Backup (Z:) - Arke"));
    let crumbs = super::path_bar::crumbs(cx);
    assert_eq!(crumbs, ["Backup (Z:)"]);

    // Back to the default everywhere.
    rename(&ws, cx, DRIVE, "Backup (Z:)", "");
    assert_eq!(view.read_with(cx, |v, _| v.tab_title().to_string()), r"Z:\");
    assert_eq!(cx.window_title().as_deref(), Some(r"Z:\ - Arke"));
    let crumbs = super::path_bar::crumbs(cx);
    assert_eq!(crumbs, ["Z:"]);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\a"), NavKind::New, cx);
    });
    wait_until(cx, &view, "back", loaded(r"C:\a"));
    assert_eq!(
        search_in_drive(cx),
        t!("filter.search_in_placeholder", name = r"Z:\")
    );

    // A network place: its share name becomes the name, folders below it keep theirs.
    rename(&ws, cx, SHARE, SHARE_ROW, "Team files");
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(SHARE), NavKind::New, cx);
    });
    wait_until(cx, &view, "share", loaded(SHARE));
    assert_eq!(
        view.read_with(cx, |v, _| v.tab_title().to_string()),
        "Team files"
    );
    let crumbs = super::path_bar::crumbs(cx);
    assert_eq!(crumbs, ["nas", "Team files"]);
}

/// F2 with nothing to rename in the list renames the mapped drive that is open; in an ordinary
/// folder it does nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn f2_renames_the_open_mapped_drive(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    assert!(
        ws.update(cx, |ws, cx| ws
            .sidebar()
            .read(cx)
            .place_rename_input(Path::new(r"C:\a"))
            .is_none()),
        "a plain folder has nothing to rename"
    );

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(DRIVE), NavKind::New, cx);
    });
    wait_until(cx, &view, "drive", loaded(DRIVE));
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).place_rename_input(Path::new(DRIVE))
        })
        .expect("F2 opened the box");
    input.update(cx, |input, cx| input.set_text("Backup", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(names(cx), vec![("z:".to_owned(), "Backup".to_owned())]);
}

/// On Home the drive's card is the box, and it shows the new name afterwards.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_mapped_drive_is_renamed_on_home(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    open_home(cx, false);
    refresh(cx);
    assert!(cx.debug_bounds(r"home-card docs (\\nas) (Z:)").is_some());
    // The card's menu, from a right click on it.
    open_menu(cx, r"home-card docs (\\nas) (Z:)");
    side_menus::pick(cx, &t!("menu.rename"));
    refresh(cx);
    assert!(
        cx.debug_bounds("place-rename-box").is_some(),
        "the card is the box"
    );
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).place_rename_input(Path::new(DRIVE))
        })
        .unwrap();
    input.update(cx, |input, cx| input.set_text("Backup", cx));
    cx.simulate_keystrokes("enter");
    refresh(cx);
    assert!(cx.debug_bounds("home-card Backup (Z:)").is_some());
    assert!(cx.debug_bounds("place-rename-box").is_none());
}

/// The collapsed sidebar names the drive too.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_collapsed_sidebar_uses_the_name(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    rename(&ws, cx, DRIVE, DRIVE_ROW, "Backup");
    change(cx, |st| st.sidebar_collapsed = true);
    refresh(cx);
    assert!(cx.debug_bounds("rail Backup (Z:)").is_some());
}

/// The collapsed sidebar lists every place the full one lists under This PC: a Linux distribution
/// and a phone too, not only the drives (#2270).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_collapsed_sidebar_lists_the_distributions_and_phones(cx: &mut TestAppContext) {
    let (_ws, cx) = window_with(
        cx,
        vec![
            Place {
                label: "Ubuntu".into(),
                path: PathBuf::from(r"\\wsl.localhost\Ubuntu"),
                kind: PlaceKind::Wsl,
            },
            Place {
                label: "GFY-AL00".into(),
                path: PathBuf::from("mtp://phone1"),
                kind: PlaceKind::Phone,
            },
        ],
    );
    // Both are in the full sidebar's This PC.
    assert!(sidebar_shows(cx, "Ubuntu"));
    assert!(sidebar_shows(cx, "GFY-AL00"));
    change(cx, |st| st.sidebar_collapsed = true);
    refresh(cx);
    assert!(cx.debug_bounds("rail Ubuntu").is_some());
    assert!(cx.debug_bounds("rail GFY-AL00").is_some());
    // The drives are still there.
    assert!(cx.debug_bounds("rail Local Disk (C:)").is_some());
}

/// The collapsed sidebar shows a drive as its letter, and a network place that has none as its
/// icon, not as its whole path (#2548).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_collapsed_sidebar_shows_a_place_without_a_letter_as_its_icon(cx: &mut TestAppContext) {
    let (_ws, cx) = window_with(
        cx,
        vec![Place {
            label: "Files".into(),
            path: PathBuf::from(r"\\cloud.example@SSL\DavWWWRoot"),
            kind: PlaceKind::Drive {
                remote: true,
                space: None,
            },
        }],
    );
    change(cx, |st| st.sidebar_collapsed = true);
    refresh(cx);
    assert!(cx.debug_bounds("rail-drive-icon Files None Fi").is_some());
    assert!(
        cx.debug_bounds("rail-drive-icon Local Disk (C:) Some('C')")
            .is_some()
    );
}

/// #2884: the collapsed sidebar has everything the full one lists under Network, under the drives
/// and in its order: the mapped drives as their letters, the shares and the saved locations with
/// the first two letters of their names. With Network hidden only the mapped drives stay, among This
/// PC's, as in the full sidebar.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_collapsed_sidebar_lists_the_network_places(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    change_shares(cx, |shares| {
        shares.insert(0, PathBuf::from(r"\\nas\照片備份"));
    });
    change(cx, |st| {
        st.remote_places.push(crate::settings::RemotePlace {
            url: "sftp://me@files/srv".into(),
            key_file: None,
            other: serde_json::Map::new(),
        });
    });
    refresh(cx);
    let site = "srv (files)";
    let rows = [SHARE_ROW, "照片備份 (nas)", site];
    for row in rows {
        assert!(sidebar_shows(cx, row), "{row} in the full sidebar");
    }
    change(cx, |st| st.sidebar_collapsed = true);
    refresh(cx);
    let top = |cx: &mut VisualTestContext, name: String| {
        let bounds = cx.debug_bounds(name.clone().leak());
        bounds.unwrap_or_else(|| panic!("{name} isn't there")).top()
    };
    let tops = [
        "Local Disk (C:) Some('C')".to_owned(),
        format!("{} Some('Z')", r"docs (\\nas) (Z:)"),
        format!("{SHARE_ROW} None do"),
        "照片備份 (nas) None 照片".to_owned(),
        format!("{site} None sr"),
    ]
    .map(|shown| top(cx, format!("rail-drive-icon {shown}")));
    assert!(tops.is_sorted(), "in the full sidebar's order: {tops:?}");
    // A click opens it, as a drive's does.
    let share = cx
        .debug_bounds(format!("rail {SHARE_ROW}").leak())
        .expect("drawn");
    cx.simulate_click(share.center(), gpui::Modifiers::none());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "the share", loaded(SHARE));

    change(cx, |st| {
        st.hidden_sections = vec![crate::settings::SidebarSection::Network];
    });
    refresh(cx);
    for row in rows {
        assert!(cx.debug_bounds(format!("rail {row}").leak()).is_none());
    }
    assert!(cx.debug_bounds(r"rail docs (\\nas) (Z:)").is_some());
}

/// A row that an edge of its list cut off is dimmed, and no longer once a taller window shows all of
/// it, without waiting for something else to draw the window again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_taller_window_shows_no_row_as_cut_off(cx: &mut TestAppContext) {
    use gpui::px;
    let (_ws, cx) = window(cx);
    change_shares(cx, |shares| {
        shares.extend((0..12).map(|n| PathBuf::from(format!(r"\\nas\share {n:02}"))));
    });
    for collapsed in [true, false] {
        change(cx, |st| st.sidebar_collapsed = collapsed);
        // Heights apart by less than a row, so that one of them cuts a row off.
        let cut = (0..4).any(|n| {
            cx.simulate_resize(gpui::size(px(1000.), px(500. + 9. * n as f32)));
            super::kit::come_to_rest(cx);
            cx.debug_bounds("cut-row").is_some()
        });
        assert!(
            cut,
            "a short window cuts a row off (collapsed: {collapsed})"
        );
        cx.simulate_resize(gpui::size(px(1000.), px(1400.)));
        super::kit::come_to_rest(cx);
        assert!(
            cx.debug_bounds("cut-row").is_none(),
            "all in view (collapsed: {collapsed})"
        );
    }
}

/// The letters under a network place's icon stay in its button with the largest interface and text.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_network_places_letters_fit_their_buttons(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    change(cx, |st| {
        st.sidebar_collapsed = true;
        st.ui_scale = crate::theme::SCALES[crate::theme::SCALES.len() - 1];
        st.text_size = crate::theme::TEXT_SIZES.last().copied();
    });
    refresh(cx);
    let button = cx
        .debug_bounds(format!("rail {SHARE_ROW}").leak())
        .expect("drawn");
    let shown = cx
        .debug_bounds(format!("rail-drive-icon {SHARE_ROW} None do").leak())
        .expect("drawn");
    assert!(
        shown.top() >= button.top() && shown.bottom() <= button.bottom(),
        "{shown:?} in {button:?}"
    );
}

/// What the submenu of a place's menu shows once Windows' menu is in, waiting for it.
fn windows_rows(cx: &mut VisualTestContext) -> Vec<String> {
    let loading = t!("menu.loading").to_string();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.executor().advance_clock(Duration::from_millis(500));
        refresh(cx);
        let rows = side_menus::labels(cx).expect("the submenu is open");
        if !rows.contains(&loading) {
            return rows;
        }
        assert!(Instant::now() < deadline, "never read: {rows:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A drive's menu ends with "More options", a submenu with Windows' items for the drive (#1056),
/// which the keys walk: Right opens it on its first row, Left goes back. It has none of the rows
/// the menu has, nor the ones that would act on the files picked in the list (Delete took those,
/// not the drive).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drives_more_options_opens_the_windows_menu(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    open_drive_c(cx);
    let more = t!("menu.more_options").to_string();
    let drive = row_menu(cx, "Local Disk (C:)");
    assert_eq!(drive.last(), Some(&more), "{drive:?}");
    side_menus::pick(cx, &more);
    let rows = windows_rows(cx);
    assert!(!rows.is_empty() && !rows.contains(&more), "{rows:?}");
    for key in [
        "menu.open",
        "menu.copy_path",
        "menu.delete",
        "menu.rename",
        "menu.cut",
    ] {
        assert!(!rows.contains(&t!(key).to_string()), "{key}: {rows:?}");
    }
    assert_eq!(side_menus::first_level_labels(cx), Some(drive.clone()));

    cx.simulate_keystrokes("left");
    cx.executor().advance_clock(Duration::from_millis(500));
    assert_eq!(side_menus::labels(cx), Some(drive), "back to the menu");
    let on = screen::Screen::read(cx)
        .focused()
        .map(|n| n.label().to_owned());
    assert_eq!(on.as_ref(), Some(&more), "on the row it came from");
    cx.simulate_keystrokes("right");
    assert_eq!(windows_rows(cx), rows, "and in again");
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("escape");
    cx.executor().advance_clock(Duration::from_millis(500));
    refresh(cx);
    assert_eq!(side_menus::labels(cx), None, "both closed");
}

/// The submenu works over a page too, which covers the file list (Settings): its windows are the
/// window's.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn more_options_opens_over_the_settings_page(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    open_drive_c(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    refresh(cx);
    let more = t!("menu.more_options").to_string();
    let drive = row_menu(cx, "Local Disk (C:)");
    assert_eq!(drive.last(), Some(&more), "{drive:?}");
    side_menus::pick(cx, &more);
    assert!(!windows_rows(cx).contains(&more));
}

/// "Copy path" in the sidebar writes the path in the style set in Settings › Context menu, as the
/// file list's does: in quotes unless changed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn copy_path_in_the_sidebar_follows_the_setting(cx: &mut TestAppContext) {
    use crate::settings::CopyPathStyle;
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = window_on(cx, Arc::clone(&shell), Vec::new());
    open_drive_c(cx);
    for (style, text) in [
        (CopyPathStyle::Quoted, r#""C:\a""#),
        (CopyPathStyle::Plain, r"C:\a"),
        (CopyPathStyle::Slash, "C:/a"),
    ] {
        change(cx, move |st| st.copy_path_style = style);
        *shell.clipboard_text.lock() = None;
        row_menu(cx, "a");
        side_menus::pick(cx, &t!("menu.copy_path"));
        wait_shell("copy path", || shell.clipboard_text.lock().is_some());
        assert_eq!(shell.clipboard_text.lock().as_deref(), Some(text));
    }
}

/// A local drive's menu has the drive things (copy path, Terminal, File Explorer, Format, Disk
/// Cleanup, Properties); the drive Windows runs from can't be formatted; a folder has the folder
/// things too, but none of a drive's own.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_menu_has_drive_things(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    // Before any menu is open, which would take the click.
    open_drive_c(cx);
    let drive = row_menu(cx, "Local Disk (C:)");
    for key in [
        "menu.copy_path",
        "menu.open_terminal",
        "menu.open_in_explorer",
        "menu.disk_cleanup",
        "menu.properties",
    ] {
        assert!(drive.contains(&t!(key).to_string()), "{key}: {drive:?}");
    }
    let format = t!("menu.format_drive").to_string();
    let system = std::env::var("SystemDrive").unwrap_or_default();
    assert_eq!(
        drive.contains(&format),
        !system.eq_ignore_ascii_case("C:"),
        "no Format for the system drive"
    );
    let folder = row_menu(cx, "a");
    assert!(
        folder.contains(&t!("menu.properties").to_string()),
        "{folder:?}"
    );
    assert!(
        !folder.contains(&t!("menu.disk_cleanup").to_string()),
        "{folder:?}"
    );
    assert!(!folder.contains(&format), "{folder:?}");
}

/// What can't be opened or started from a place's menu says so on the error toast, as from the
/// file list's, instead of nothing happening. A file whose type opens with Arke isn't handed to
/// the system, which would only start Arke with it again (#913).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_place_says_what_could_not_be_opened(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.refuse_programs.store(true, Ordering::Relaxed);
    shell.arke_types.lock().push("txt".into());
    let data = Place {
        label: "Data (E:)".into(),
        path: PathBuf::from(r"E:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    };
    let (ws, cx) = window_on(cx, Arc::clone(&shell), vec![data]);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    change(cx, |st| {
        let file = PathBuf::from(r"C:\a\notes.txt");
        st.favorites = Some(Vec::new());
        st.pinned = vec![file.clone()];
        st.favorite_files = vec![file];
    });
    refresh(cx);
    for (place, row) in [
        ("pin-row-0", "menu.open"),
        ("sidebar Data (E:)", "menu.open_terminal"),
        ("sidebar Data (E:)", "menu.open_in_explorer"),
        ("sidebar Data (E:)", "menu.format_drive"),
        ("sidebar Data (E:)", "menu.disk_cleanup"),
    ] {
        open_menu(cx, place);
        side_menus::pick(cx, &t!(row));
        wait_until(cx, &view, &format!("{row} says it failed"), |v| {
            v.error.is_some()
        });
        view.update(cx, |v, cx| {
            v.error = None;
            cx.notify();
        });
        refresh(cx);
    }
    assert!(shell.opened.lock().is_empty(), "handed to the system");
}

/// A folder of the tree ends with "More options" too, as a drive does, with Windows' items for that
/// folder, with no need to open its parent first; a row picked there runs for it, and both menus
/// close.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_tree_folders_more_options_opens_the_windows_menu(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = window_on(cx, Arc::clone(&shell), Vec::new());
    open_drive_c(cx);
    let more = t!("menu.more_options").to_string();
    let folder = row_menu(cx, "a");
    assert_eq!(without_buttons(&folder).last(), Some(&more), "{folder:?}");
    side_menus::pick(cx, &more);
    let rows = windows_rows(cx);
    let zip = "Compress with 7-Zip";
    assert!(rows.iter().any(|r| r == zip), "{rows:?}");
    assert_eq!(
        shell.system_menus.lock().last(),
        Some(&vec![PathBuf::from(r"C:\a")])
    );
    side_menus::pick(cx, zip);
    cx.executor().advance_clock(Duration::from_millis(500));
    refresh(cx);
    assert_eq!(side_menus::labels(cx), None, "both closed");
}

/// What the open menu shows once Windows' menu is in, waiting for it.
fn whole_rows(cx: &mut VisualTestContext) -> Vec<String> {
    let reading = t!("menu.reading_others").to_string();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.executor().advance_clock(Duration::from_millis(500));
        refresh(cx);
        let rows = side_menus::labels(cx).expect("the menu is open");
        if !rows.contains(&reading) && rows.iter().any(|r| r == "Compress with 7-Zip") {
            return rows;
        }
        assert!(Instant::now() < deadline, "never read: {rows:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// With Settings › Context menu set to show the items of "More options" in the menu itself, a
/// folder's menu in the sidebar has them too (#885, #1538): after its own rows, with none that
/// repeat them, and no "More options". Its own rows still run, and so do Windows' items, for that
/// folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folders_menu_has_the_windows_items_in_it(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    // Windows Terminal's own "Open in Terminal", read on its own as a packaged command: the menu
    // has Arke's.
    let terminal = "{9F156763-7844-4DC4-B2B1-901F640F5155}";
    // (The fake shell says every item's kind is `.txt`.)
    *shell.packaged_types.lock() = vec![(terminal.into(), vec![".txt".into()])];
    shell.extensions.lock().push((
        crate::shell::MenuHandler::command(terminal),
        vec![crate::shell::ShellMenuEntry::Item {
            access: None,
            id: 1,
            verb: Some(terminal.into()),
            label: "Open in Terminal".into(),
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        }],
    ));
    let (ws, cx) = window_on(cx, Arc::clone(&shell), Vec::new());
    open_drive_c(cx);
    let own = row_menu(cx, "a");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    change(cx, |st| {
        st.expand_more_options = true;
        st.pin_hint_seen = true;
    });
    open_menu(cx, "sidebar a");
    whole_rows(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "the packaged command read", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.parts_read() == 1)
    });
    refresh(cx);
    let rows = side_menus::labels(cx).expect("the menu is open");
    let more = t!("menu.more_options").to_string();
    assert!(!rows.contains(&more), "{rows:?}");
    let mut own = without_buttons(&own);
    own.retain(|row| *row != more);
    assert_eq!(
        without_buttons(&rows)[..own.len()],
        own,
        "its own rows first"
    );
    assert_eq!(
        shell.system_menus.lock().last(),
        Some(&vec![PathBuf::from(r"C:\a")])
    );
    for key in [
        "menu.copy_path",
        "menu.properties",
        "menu.open",
        "menu.open_terminal",
    ] {
        let label = t!(key).to_string();
        let times = rows.iter().filter(|r| **r == label).count();
        assert!(times <= 1, "{key} once at most: {rows:?}");
    }

    // An own row runs as from the window's menu.
    *shell.clipboard_text.lock() = None;
    side_menus::pick(cx, &t!("menu.copy_path"));
    wait_shell("copy path", || shell.clipboard_text.lock().is_some());
    assert_eq!(shell.clipboard_text.lock().as_deref(), Some(r#""C:\a""#));
    refresh(cx);
    assert_eq!(side_menus::labels(cx), None, "closed");

    // And a Windows item runs for the folder: it is there from the last time, and runs once it is
    // read.
    open_menu(cx, "sidebar a");
    whole_rows(cx);
    side_menus::pick(cx, "Compress with 7-Zip");
    let deadline = Instant::now() + Duration::from_secs(20);
    while side_menus::labels(cx).is_some() {
        assert!(Instant::now() < deadline, "never closed");
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(Duration::from_millis(500));
        refresh(cx);
    }
}

/// Shift held asks for the items in the menu itself, with the setting off, as in the file list
/// (#885).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shift_shows_a_folders_windows_items_in_its_menu(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    open_drive_c(cx);
    refresh(cx);
    let at = cx.debug_bounds("sidebar a").expect("drawn").center();
    cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::shift());
    cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::shift());
    cx.simulate_modifiers_change(gpui::Modifiers::none());
    cx.run_until_parked();
    let rows = whole_rows(cx);
    assert!(
        !rows.contains(&t!("menu.more_options").to_string()),
        "{rows:?}"
    );
    cx.simulate_keystrokes("escape");
    refresh(cx);
    let rows = row_menu(cx, "a");
    assert_eq!(
        without_buttons(&rows).last(),
        Some(&t!("menu.more_options").to_string()),
        "without Shift, as before: {rows:?}"
    );
}

/// The user's folder under This PC has the Windows menu too, as drives and the folders in the
/// tree do: it is a folder of this PC, not a share.
#[gpui::test]
fn the_users_folder_has_more_options(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_dir(r"C:\Users\me", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "me".into(),
        path: PathBuf::from(r"C:\Users\me"),
        kind: PlaceKind::Folder(crate::shell::KnownFolder::Profile),
    });
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\a")(v) && v.places.len() > 1
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    refresh(cx);
    let menu = row_menu(cx, "me");
    assert_eq!(
        menu.last(),
        Some(&t!("menu.more_options").to_string()),
        "{menu:?}"
    );
}

/// An optical drive (a disc or a mounted image) has no Format or Disk Cleanup, as in File
/// Explorer.
#[gpui::test]
fn a_disc_menu_has_no_format_or_disk_cleanup(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 1);
    fs.insert_dir(r"E:\", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "DVD Drive (E:)".into(),
        path: PathBuf::from(r"E:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    shell.blank_discs.lock().push(PathBuf::from(r"E:\"));
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\a")(v) && v.places.len() > 1
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    refresh(cx);
    let disc = row_menu(cx, "DVD Drive (E:)");
    assert!(
        disc.contains(&t!("menu.properties").to_string()),
        "{disc:?}"
    );
    assert!(
        !disc.contains(&t!("menu.format_drive").to_string()),
        "{disc:?}"
    );
    assert!(
        !disc.contains(&t!("menu.disk_cleanup").to_string()),
        "{disc:?}"
    );
}

/// A mapped drive and a network place: the same rows as any folder, in the same order, with
/// their own (rename, disconnect, search, forget) in between, and lines between the groups.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn network_menus_keep_the_folder_order(cx: &mut TestAppContext) {
    let (_ws, cx) = window(cx);
    // Not added to PC search by themselves: whether a mapped drive is would depend on the
    // drives this PC has mapped (`platform::sys::network_drive_roots`).
    change(cx, |st| st.search_network_auto = false);
    let drawn = row_menu_drawn;
    let rows = |keys: &[&str]| -> Vec<String> {
        keys.iter()
            .flat_map(|k| match *k {
                "-" => vec!["-".to_owned()],
                "open" => vec![
                    format!(
                        "{} [{}]",
                        t!("sidebar.open_in_new_tab"),
                        t!("menu.ctrl_click")
                    ),
                    t!("menu.open_new_window").into_owned(),
                    t!("menu.open_in_split").into_owned(),
                ],
                key => vec![t!(key).into_owned()],
            })
            .collect()
    };
    assert_eq!(
        drawn(cx, DRIVE_ROW),
        rows(&[
            "open",
            "-",
            "sidebar.add_favorite",
            "menu.rename",
            "sidebar.hide_place",
            "-",
            "sidebar.disconnect_drive",
            "sidebar.search_network",
            "-",
            "menu.open_terminal",
            "menu.open_in_explorer",
            "menu.copy_path",
            "menu.properties",
            "menu.more_options",
        ])
    );
    assert_eq!(
        drawn(cx, SHARE_ROW),
        rows(&[
            "open",
            "-",
            "sidebar.add_favorite",
            "menu.rename",
            "-",
            "sidebar.search_network",
            "sidebar.forget_share",
            "-",
            "menu.open_terminal",
            "menu.open_in_explorer",
            "menu.copy_path",
            "menu.properties",
        ])
    );

    // Added by themselves (the default): the recent network place is searched already, so its
    // row takes it out instead.
    change(cx, |st| st.search_network_auto = true);
    let share = drawn(cx, SHARE_ROW);
    assert!(
        share.contains(&t!("sidebar.unsearch_network").into_owned()),
        "{share:?}"
    );
    assert!(
        !share.contains(&t!("sidebar.search_network").into_owned()),
        "{share:?}"
    );
}

/// #3074: one of Windows' network locations has no drive to disconnect. "Remove from this list" takes
/// it out of the network locations: its folder there goes to the Recycle Bin.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_network_location_is_removed_from_windows_list(cx: &mut TestAppContext) {
    const TARGET: &str = r"\\nas\config";
    let folder = PathBuf::from(r"C:\nethood\config (nas)");
    let shell = Arc::new(FakeShell::default());
    shell.location_folders.lock().extend([
        (folder.clone(), PathBuf::from(TARGET)),
        (
            PathBuf::from(r"C:\nethood\other"),
            PathBuf::from(r"\\nas\other"),
        ),
    ]);
    let location = Place {
        label: "config (nas)".into(),
        path: PathBuf::from(TARGET),
        kind: PlaceKind::Drive {
            remote: true,
            space: None,
        },
    };
    let (_ws, cx) = window_on(cx, Arc::clone(&shell), vec![location]);
    let menu = row_menu(cx, "config (nas)");
    assert!(
        !menu.contains(&t!("sidebar.disconnect_drive").to_string()),
        "{menu:?}"
    );
    side_menus::pick(cx, &t!("sidebar.forget_share"));
    let deadline = Instant::now() + Duration::from_secs(20);
    let deleted = |shell: &FakeShell| {
        shell.ops.lock().iter().any(|op| {
            matches!(op, FileOp::Delete { paths, recycle: true } if *paths == [folder.clone()])
        })
    };
    while !deleted(&shell) {
        assert!(Instant::now() < deadline, "its folder is recycled");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(shell.net_disconnects.lock().is_empty());
}

/// With Network hidden, a mapped drive stays in reach: it is listed under This PC, as File Explorer
/// lists it, and goes back under Network when Network shows again (#387).
#[gpui::test]
fn a_mapped_drive_moves_under_this_pc_while_network_is_hidden(cx: &mut TestAppContext) {
    use crate::settings::SidebarSection;
    let (_ws, cx) = window(cx);
    let label = r"docs (\\nas) (Z:)";
    let row = |cx: &mut VisualTestContext| {
        refresh(cx);
        let id: &'static str = Box::leak(format!("sidebar {label}").into_boxed_str());
        cx.debug_bounds(id).expect("the drive is listed")
    };
    let under_network = row(cx);
    let network = cx.debug_bounds("network-header").expect("Network is shown");
    assert!(under_network.top() > network.top(), "under Network");

    change(cx, |st| st.set_hidden(SidebarSection::Network, true));
    let under_this_pc = row(cx);
    assert!(
        cx.debug_bounds("network-header").is_none(),
        "Network hidden"
    );
    let this_pc = cx.debug_bounds("this-pc-header").expect("This PC is shown");
    assert!(under_this_pc.top() > this_pc.top(), "under This PC");
    assert!(
        sidebar_shows(cx, "Local Disk (C:)"),
        "the local drive stays too"
    );

    change(cx, |st| st.set_hidden(SidebarSection::Network, false));
    assert!(row(cx).top() > cx.debug_bounds("network-header").unwrap().top());
}

/// Hiding the sidebar's Network section takes Home's "Network locations" block with it (#584): the
/// recent share goes, and the mapped drive stays in reach among the drives, as the sidebar keeps it
/// under This PC. Showing the section again brings the block back.
#[gpui::test]
fn home_follows_hidden_network(cx: &mut TestAppContext) {
    use crate::settings::SidebarSection;
    let (_ws, cx) = window(cx);
    open_home(cx, false);
    refresh(cx);
    let share_drawn =
        |cx: &mut VisualTestContext| cx.debug_bounds(r"home-card \\nas\docs").is_some();
    let drive = r"home-card docs (\\nas) (Z:)";
    assert!(share_drawn(cx), "the recent share is listed");
    let under_network = cx.debug_bounds(drive).expect("the mapped drive is listed");

    change(cx, |st| st.set_hidden(SidebarSection::Network, true));
    refresh(cx);
    assert!(!share_drawn(cx), "hidden in the sidebar: no share on Home");
    let among_drives = cx.debug_bounds(drive).expect("the mapped drive stays");
    assert!(
        among_drives.top() < under_network.top(),
        "now among the drives, above where the network block was"
    );

    change(cx, |st| st.set_hidden(SidebarSection::Network, false));
    refresh(cx);
    assert!(share_drawn(cx), "shown again: the share is back");
}

/// #795: F2 on a mapped drive in the sidebar opens the same rename box as its menu's Rename.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn f2_renames_a_mapped_drive_in_the_sidebar(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let at = |cx: &mut VisualTestContext| ws.update(cx, |ws, cx| ws.sidebar().read(cx).cursor());
    cx.simulate_keystrokes("f6 home");
    cx.run_until_parked();
    let row = r"tree-0-Z:\";
    for _ in 0..40 {
        if at(cx).as_deref() == Some(row) {
            break;
        }
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
    }
    assert_eq!(at(cx).as_deref(), Some(row));
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    let input = ws
        .update(cx, |ws, cx| {
            ws.sidebar().read(cx).place_rename_input(Path::new(DRIVE))
        })
        .expect("F2 opened the rename box");
    input.update(cx, |input, cx| input.set_text("Backup".to_owned(), cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(sidebar_shows(cx, "Backup (Z:)"), "renamed");
}
