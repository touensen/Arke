// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a folder in an archive, and what is in it, at every way into and out of the app.
//!
//! Phones came to each of these places one bug report at a time. [`ENTRIES`] lists them all with
//! what each does with a place in an archive, so what is still missing is a line to read, not
//! something to find out; what works and what is refused is tested below, in a zip and in an
//! archive Arke can't write. In all of them the system ([`FakeShell`], behind the same
//! [`RemoteShell`] the app has) must never be told a place in an archive: to it that is no path.

use super::*;
use crate::explorer::drop_policy::{Role, Target};
use crate::explorer::{MenuEntryForTest, PreviewBody};
use crate::remote_shell::RemoteShell;
use crate::settings::SettingsStore;
use crate::shelf::ShelfStore;
use arke_core::archive::{ArchiveKind, Unchangeable};
use arke_core::archive_fs::fake::FakeArchives;
use arke_core::archive_fs::{FolderFacts, ItemFacts, not_available};

/// A way to get at a folder or an item.
struct EntryPoint {
    /// What the user does, or what asks.
    what: &'static str,
    /// What it does in a zip once archives are folders.
    zip: &'static str,
    /// The same in an archive Arke can read but not write (7z, RAR, tar).
    read_only: &'static str,
    /// What of that is missing: until then it isn't offered, or says it isn't available.
    open: Option<&'static str>,
    /// The test that holds it to what it does now, here or beside the code.
    test: &'static str,
}

/// Where both kinds of archive do the same, and all of it is there.
const fn works(what: &'static str, does: &'static str, test: &'static str) -> EntryPoint {
    EntryPoint {
        what,
        zip: does,
        read_only: does,
        open: None,
        test,
    }
}

/// Where both kinds of archive do the same, and some of it is missing.
const fn partly(
    what: &'static str,
    does: &'static str,
    open: &'static str,
    test: &'static str,
) -> EntryPoint {
    EntryPoint {
        what,
        zip: does,
        read_only: does,
        open: Some(open),
        test,
    }
}

/// What changes an archive: done in a zip, refused in any other.
const fn changes(what: &'static str, does: &'static str, test: &'static str) -> EntryPoint {
    EntryPoint {
        what,
        zip: does,
        read_only: "not offered, and its key says why not",
        open: None,
        test,
    }
}

const ENTRIES: &[EntryPoint] = &[
    works(
        "opening a folder",
        "lists it",
        "folders_open_and_lead_back_out",
    ),
    works(
        "opening the archive: a double click, Enter, Open, its path typed",
        "goes into it, or to the program chosen for its type",
        "an_archive_opens_as_its_type_does",
    ),
    works(
        "opening the archive in a new tab or the other pane",
        "the same, and nothing when a program has the type",
        "archives_open_in_tabs_and_the_other_pane",
    ),
    works(
        "\"Open as a folder\" in the menus",
        "goes into it whatever the program is",
        "open_as_a_folder_goes_in_either_way",
    ),
    works(
        "a path through it from another program",
        "leads into it",
        "a_path_through_an_archive_leads_into_it",
    ),
    partly(
        "opening a file",
        "unpacks it and opens the copy, told once that it is one",
        "changes to the copy aren't saved back",
        "files_open_as_copies",
    ),
    partly(
        "opening a file with a program",
        "the ones added in the settings, and the system's dialog for another one",
        "those the system has for the type aren't listed",
        "the_menus_offer_only_what_works",
    ),
    works(
        "opening an archive in the archive",
        "goes into it, or opens a copy with the program chosen for its type",
        "an_archive_in_an_archive_opens_as_a_folder",
    ),
    works(
        "compressing",
        "makes a zip in the folder the archive is in",
        "compressing_in_an_archive_makes_the_zip_beside_it",
    ),
    works(
        "a password",
        "is asked for when something is taken out, or on entering if the names are encrypted",
        "a_password_is_asked_for_when_something_is_taken_out",
    ),
    works(
        "Up, Back and Forward",
        "Up from the top goes to the folder the archive is in, with it selected",
        "folders_open_and_lead_back_out",
    ),
    works(
        "the archive changed on disk",
        "lists it again",
        "a_changed_archive_is_listed_again",
    ),
    works(
        "the archive, or a folder it is in, was renamed",
        "tabs and favorites go along",
        "what_is_in_a_renamed_archive_goes_along",
    ),
    works(
        "tabs",
        "open on it and are named after it",
        "tabs_panes_and_windows",
    ),
    works(
        "the split, comparing and synchronized panes",
        "as anywhere; synchronized panes stay in the archive",
        "tabs_panes_and_windows",
    ),
    works(
        "a new window",
        "starts where any new window does, as on a server",
        "tabs_panes_and_windows",
    ),
    works(
        "the path bar: typing",
        "takes names, `..` and paths through the archive",
        "the_path_bar_reads_as_a_path_through_the_archive",
    ),
    works(
        "the path bar: levels, their lists and suggestions",
        "the archive is one level among the folders, and is in the list of its folder",
        "the_path_bar_looks_into_archives",
    ),
    works(
        "copying the address and paths",
        "gives the path through the archive",
        "the_path_bar_reads_as_a_path_through_the_archive",
    ),
    works(
        "the menus of an item and of the folder",
        "only what can be done there",
        "the_menus_offer_only_what_works",
    ),
    works(
        "the menu of a folder in the sidebar, on Home and in the path bar",
        "only what can be done there",
        "the_menu_of_a_place_offers_only_what_works",
    ),
    works(
        "copying to the clipboard",
        "other programs get the files unpacked",
        "other_programs_read_files_out_of_an_archive",
    ),
    changes(
        "cutting",
        "moves out of it",
        "a_zip_takes_and_gives_what_is_pasted",
    ),
    changes(
        "pasting",
        "adds to it, asking about names that are taken",
        "a_zip_takes_and_gives_what_is_pasted",
    ),
    changes("renaming", "renames in it", "the_keys_change_a_zip"),
    changes(
        "deleting",
        "deletes for good, after asking",
        "the_keys_change_a_zip",
    ),
    changes("a new folder or file", "makes it", "the_keys_change_a_zip"),
    changes(
        "undo and redo",
        "puts it back, while nobody else changed the zip",
        "changes_are_undone_while_nobody_else_changed_the_zip",
    ),
    changes(
        "a key for any of these",
        "does it",
        "keys_say_why_an_archive_stays_as_it_is",
    ),
    works(
        "Properties",
        "shows what the archive says of the item, with nothing to change",
        "properties_show_what_the_archive_says",
    ),
    works(
        "\"Extract\" in the background menu and the toolbar",
        "extracts all of it beside the archive",
        "an_archive_is_extracted_from_inside",
    ),
    works(
        "dragging out, in Arke and to another program",
        "copies out of it",
        "items_are_copied_out_of_an_archive",
    ),
    changes(
        "dragging out to move",
        "moves out of it in Arke; another program gets a copy",
        "items_move_out_of_a_zip_and_back",
    ),
    changes("dropping in it", "adds to it", "what_is_dragged_in_and_out"),
    changes(
        "dropping on its icon",
        "adds to it",
        "files_are_dropped_on_the_icon_of_a_zip",
    ),
    changes(
        "dropping on it among the sidebar's favorites",
        "adds to it",
        "files_are_dropped_on_a_zip_among_the_favorites",
    ),
    works(
        "the shelf",
        "takes its items, and copies them from there",
        "the_shelf_copies_out_of_an_archive",
    ),
    works(
        "favorites, Home and the recent folders",
        "take it and show its name and the icon of an archive",
        "favorites_the_shelf_and_home",
    ),
    works(
        "the sidebar's folder tree",
        "stays on the folder the archive is in",
        "the_tree_marks_the_folder_an_archive_is_in",
    ),
    works(
        "an archive that is empty, broken, or hides its names",
        "says so",
        "an_archive_with_nothing_to_list_says_why",
    ),
    works(
        "the taskbar's jump list",
        "names it as its file",
        "the_jump_list_names_archives_as_their_files",
    ),
    partly(
        "the preview and Quick Look",
        "show it, unpacked first where the system needs a file",
        "no more than the start of a long text, and no file over 512 MB that has to be unpacked",
        "previews_that_need_a_file_unpack_it",
    ),
    partly(
        "thumbnails and icons",
        "pictures have thumbnails once asked for",
        "the icon of the file's type",
        "previews_come_out_of_the_archive",
    ),
    EntryPoint {
        what: "columns, the lock and folder sizes",
        zip: "packed size and ratio as File Explorer has them, the rest as the others",
        read_only: "a lock on what needs the password, folder sizes without a walk",
        open: None,
        test: "an_archive_tells_more_of_its_items",
    },
    works(
        "the status row",
        "counts the items, and all that is below once asked",
        "the_status_row_counts_what_is_in_an_archive",
    ),
    partly(
        "searching names here and below",
        "finds them",
        "searching contents says it isn't available",
        "searching_sorting_and_views",
    ),
    works(
        "searching the whole PC",
        "leaves it out",
        "only_paths_on_the_disk_are_remembered_for_search",
    ),
    works(
        "sorting, grouping, filters and views",
        "as anywhere, without created times and picture sizes",
        "searching_sorting_and_views",
    ),
    works(
        "the last session and workspaces",
        "bring it back",
        "the_last_session_brings_it_back",
    ),
    works(
        "the JSON interface",
        "tells a tool the archive and the place in it, and opens both",
        "a_tool_is_told_the_archive",
    ),
    works(
        "`arke <path>`, \"Open with\" and a type that opens with Arke",
        "goes into it",
        "an_archive_on_the_command_line_is_gone_into",
    ),
    works(
        "an archive a program opens as a folder in File Explorer",
        "opens here with \"Open folders in Arke\" on",
        "takes_over_archives_shown_as_folders",
    ),
    works(
        "messages",
        "name it as it is shown",
        "what_is_dragged_in_and_out",
    ),
];

/// The list above is only worth something while its tests are there.
#[test]
fn every_entry_point_has_its_test() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let sources: Vec<String> = rust_sources(&crates)
        .into_iter()
        .map(|(_, path)| std::fs::read_to_string(path).unwrap())
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    for entry in ENTRIES {
        assert!(seen.insert(entry.what), "{} is listed twice", entry.what);
        assert!(!entry.zip.is_empty() && !entry.read_only.is_empty());
        assert_ne!(entry.open, Some(""), "{}", entry.what);
        let test = format!("fn {}(", entry.test);
        assert!(
            sources.iter().any(|source| source.contains(&test)),
            "{}: there is no test {}",
            entry.what,
            entry.test
        );
    }
}

/// A folder row of the list, as a place to let go on.
const ROW: Target = Target::Folder(Role::ListRow);

/// The top of a zip and of an archive Arke can't write, both in `C:\t`, with the same in them:
/// `photos` (`c.txt` in it), `a.txt` and `b.jpg`, in the list's order.
const ROOTS: [&str; 2] = ["archive://C:/t/pack.zip!", "archive://C:/t/pack.7z!"];

/// What `root` is shown as.
fn shown(root: &str) -> String {
    arke_core::path::shown_text(Path::new(root))
}

struct World {
    disk: Arc<FakeFs>,
    archives: Arc<FakeArchives>,
    shell: Arc<FakeShell>,
}

impl World {
    fn new() -> Self {
        let disk = FakeFs::new();
        disk.insert_dir(
            r"C:\t",
            vec![dir("docs"), file("pack.7z", 900), file("pack.zip", 900)],
        );
        disk.insert_dir(r"C:\t\docs", vec![file("out.txt", 1)]);
        let archives = FakeArchives::new();
        for root in ROOTS {
            let entries = vec![dir("photos"), file("a.txt", 3), file("b.jpg", 5)];
            archives.insert(root, entries);
            archives.insert(&format!("{root}/photos"), vec![file("c.txt", 1)]);
            let text = Path::new(root).join("a.txt");
            archives.files().set_content(text, b"abc".to_vec());
        }
        Self {
            disk,
            archives,
            shell: Arc::default(),
        }
    }

    /// What the app has: the disk, servers and archives behind one file system, and the shell
    /// behind what keeps it from seeing the last two.
    fn services(&self) -> Services {
        let remotes = crate::remote_shell::test_remotes();
        let disk: Arc<FakeFs> = Arc::clone(&self.disk);
        let archives: Arc<FakeArchives> = Arc::clone(&self.archives);
        let shell: Arc<FakeShell> = Arc::clone(&self.shell);
        let fs = arke_remote::RoutingFs::new(disk, Arc::clone(&remotes)).with_archives(archives);
        Services {
            fs: Arc::new(fs),
            shell: Arc::new(RemoteShell::new(shell, Arc::clone(&remotes))),
            remotes,
        }
    }

    /// A window on `start`.
    fn window<'a>(
        &self,
        cx: &'a mut TestAppContext,
        start: &str,
    ) -> (
        Entity<Workspace>,
        Entity<Explorer>,
        &'a mut VisualTestContext,
    ) {
        let (ws, cx) = setup_workspace_services(cx, self.services(), PathBuf::from(start));
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, start, loaded(start));
        (ws, view, cx)
    }

    /// Every call that told the system a place in an archive.
    fn told(&self) -> Vec<String> {
        let shell = &self.shell;
        let settled = |ops: &Mutex<Vec<crate::shell::SettledOp>>| -> Vec<FileOp> {
            ops.lock().iter().map(|op| op.op.clone()).collect()
        };
        [
            ("open", format!("{:?}", shell.opened.lock())),
            ("file_op", format!("{:?}", shell.ops())),
            ("file_op_settled", format!("{:?}", settled(&shell.settled))),
            (
                "file_op_elevated",
                format!("{:?}", settled(&shell.elevated)),
            ),
            ("clipboard", format!("{:?}", shell.clipboard())),
            ("icons", format!("{:?}", shell.icons.lock())),
            ("video", format!("{:?}", shell.video_thumbs.lock())),
            ("cloud", format!("{:?}", shell.cloud_thumbs.lock())),
            ("details", format!("{:?}", shell.detail_reads.lock())),
            ("resources", format!("{:?}", shell.resource_icons.lock())),
            ("menus", format!("{:?}", shell.system_menus.lock())),
            ("folders", format!("{:?}", shell.background_menus.lock())),
            ("drops", format!("{:?}", shell.drop_menus_read.lock())),
            ("share", format!("{:?}", shell.shared.lock())),
            ("reveal", format!("{:?}", shell.revealed.lock())),
            ("drag", format!("{:?}", shell.dragged_out.lock())),
            ("run", format!("{:?}", shell.programs_run.lock())),
            ("preview", format!("{:?}", shell.program_runs.lock())),
            ("command", format!("{:?}", shell.ran.lock())),
            ("terminal", format!("{:?}", shell.terminals.lock())),
            ("pin", format!("{:?}", shell.cloud_pins.lock())),
            ("shortcut", format!("{:?}", shell.shortcuts_made.lock())),
            ("pdf", format!("{:?}", shell.pdf_renders.lock())),
            ("scan", format!("{:?}", shell.cloud_scans.lock())),
            ("visit", format!("{:?}", shell.folder_visits.lock())),
            ("choose", format!("{:?}", shell.chose_app.lock())),
            ("open with", format!("{:?}", shell.opened_with.lock())),
            ("attributes", format!("{:?}", shell.attribute_calls.lock())),
            ("unblock", format!("{:?}", shell.unblocked.lock())),
            ("sheet", format!("{:?}", shell.native_properties.lock())),
        ]
        .into_iter()
        .filter(|(_, paths)| paths.contains("archive:"))
        .map(|(call, paths)| format!("{call}: {paths}"))
        .collect()
    }

    /// Nothing the pane did so far reached the system. Work it started in the background has a
    /// moment to.
    fn assert_kept_in(&self, cx: &mut VisualTestContext) {
        for _ in 0..10 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(self.told(), Vec::<String>::new());
    }
}

/// Goes to `place` in the pane.
fn go(view: &Entity<Explorer>, cx: &mut VisualTestContext, place: &str) {
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(place), NavKind::New, cx);
    });
    wait_until(cx, view, place, loaded(place));
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folders_open_and_lead_back_out(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    for (root, name) in ROOTS.into_iter().zip(["pack.zip", "pack.7z"]) {
        let photos = format!("{root}/photos");
        go(&view, cx, root);
        assert_eq!(
            view.update(cx, |v, _| view_names(v)),
            ["photos", "a.txt", "b.jpg"]
        );
        click_drawn(cx, "name:photos");
        cx.simulate_keystrokes("enter");
        wait_until(cx, &view, "the folder opens", loaded(&photos));
        assert_eq!(view.update(cx, |v, _| view_names(v)), ["c.txt"]);

        cx.simulate_keystrokes("alt-up");
        wait_until(cx, &view, "up in the archive", |v| {
            loaded(root)(v) && selected_names(v) == ["photos"]
        });
        cx.simulate_keystrokes("alt-up");
        wait_until(cx, &view, "up out of the archive", |v| {
            loaded(r"C:\t")(v) && selected_names(v) == [name]
        });
        cx.simulate_keystrokes("alt-left");
        wait_until(cx, &view, "back into it", loaded(root));
    }
    world.assert_kept_in(cx);
}

/// Waits until a tab behind or in front shows `place`.
fn wait_tab(ws: &Entity<Workspace>, cx: &mut VisualTestContext, what: &str, place: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let place = Some(PathBuf::from(place));
    loop {
        cx.run_until_parked();
        if ws.update(cx, |ws, cx| tab_paths(ws, cx)).contains(&place) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Enter, Open and a path typed go into an archive the system shows as a folder itself, and hand
/// it to its program when there is one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_archive_opens_as_its_type_does(cx: &mut TestAppContext) {
    let world = World::new();
    world.shell.folder_types.lock().push("zip");
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    let opened = || world.shell.opened.lock().clone();

    click_drawn(cx, "name:pack.zip");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "into the zip", loaded(ROOTS[0]));
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back out of it", loaded(r"C:\t"));
    right_click(&view, cx, Some(2));
    run_command(&view, cx, MenuCommand::Open);
    wait_until(cx, &view, "Open does the same", loaded(ROOTS[0]));
    type_path(cx, r"C:\t\docs");
    wait_until(cx, &view, "elsewhere", loaded(r"C:\t\docs"));
    type_path(cx, r"C:\t\pack.zip");
    wait_until(cx, &view, "typed", loaded(ROOTS[0]));
    assert_eq!(opened(), Vec::<PathBuf>::new());

    // Back is the folder before it: its own path was no step of its own.
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "one step back", loaded(r"C:\t\docs"));

    let other = PathBuf::from(r"C:\t\pack.7z");
    go(&view, cx, r"C:\t");
    click_drawn(cx, "name:pack.7z");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "its program has it", || opened() == [other.clone()]);
    view.update(cx, |v, _| assert!(loaded(r"C:\t")(v)));
    go(&view, cx, r"C:\t\docs");
    type_path(cx, r"C:\t\pack.7z");
    wait_shell_in(cx, "typed, too", || opened().len() == 2);
    wait_until(cx, &view, "beside it", |v| {
        loaded(r"C:\t")(v) && selected_names(v) == ["pack.7z"]
    });

    // With a separator at its end the path asks for a folder, whatever opens the file.
    type_path(cx, r"C:\t\pack.7z\");
    wait_until(cx, &view, "typed as a folder", loaded(ROOTS[1]));
    // Set to open with Arke (#1063): into it, not back to Windows, which would start Arke again.
    world.shell.arke_types.lock().push("7z".to_owned());
    type_path(cx, r"C:\t\docs");
    wait_until(cx, &view, "elsewhere again", loaded(r"C:\t\docs"));
    type_path(cx, r"C:\t\pack.7z");
    wait_until(cx, &view, "Arke's own type", loaded(ROOTS[1]));
    assert_eq!(opened().len(), 2);
    world.assert_kept_in(cx);
}

/// With Settings' "Open archives as folders" (#2069) the program chosen for the type is passed
/// over, and only then.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_setting_goes_into_every_archive(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    let opened = || world.shell.opened.lock().clone();
    click_drawn(cx, "name:pack.7z");
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "its program has it", || opened().len() == 1);

    super::favorites::change(cx, |st| st.archives_as_folders = true);
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "into it", loaded(ROOTS[1]));
    assert_eq!(opened().len(), 1);
}

/// A tab for an archive Arke goes into, by the ways a folder gets one; none for the others.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn archives_open_in_tabs_and_the_other_pane(cx: &mut TestAppContext) {
    let world = World::new();
    world.shell.folder_types.lock().push("zip");
    let (ws, view, cx) = world.window(cx, r"C:\t");
    middle_click_drawn(cx, "name:pack.zip");
    wait_tab(&ws, cx, "a middle click", ROOTS[0]);
    assert!(view.update(cx, |v, _| loaded(r"C:\t")(v)));

    middle_click_drawn(cx, "name:pack.7z");
    world.assert_kept_in(cx);
    assert_eq!(ws.update(cx, |ws, cx| tab_paths(ws, cx)).len(), 2);
    assert!(world.shell.opened.lock().is_empty());

    click_drawn(cx, "name:pack.zip");
    cx.dispatch_action(crate::explorer::OpenInSplit);
    let deadline = Instant::now() + Duration::from_secs(20);
    while ws.update(cx, |ws, _| ws.pane_views().len()) < 2 {
        assert!(Instant::now() < deadline, "no second pane");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let panes = ws.update(cx, |ws, _| ws.pane_views());
    let pane = panes.iter().find(|pane| **pane != view).unwrap();
    wait_until(cx, pane, "in the other pane", loaded(ROOTS[0]));
}

/// "Open as a folder" goes in whatever the program for the type is; with several, each gets a tab.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn open_as_a_folder_goes_in_either_way(cx: &mut TestAppContext) {
    let world = World::new();
    let (ws, view, cx) = world.window(cx, r"C:\t");
    let label = t!("menu.open_as_folder").into_owned();
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(!labels.contains(&label), "a folder is one: {labels:?}");
    cx.simulate_keystrokes("escape");
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(labels.contains(&label), "{labels:?}");
    run_command(&view, cx, MenuCommand::OpenAsFolder);
    wait_until(cx, &view, "into it", loaded(ROOTS[1]));

    go(&view, cx, r"C:\t");
    click_drawn(cx, "name:pack.7z");
    cx.simulate_keystrokes("shift-down");
    right_click(&view, cx, Some(1));
    run_command(&view, cx, MenuCommand::OpenAsFolder);
    for root in ROOTS {
        wait_tab(&ws, cx, "a tab for each", root);
    }
    assert!(world.shell.opened.lock().is_empty());
    world.assert_kept_in(cx);
}

/// Typing a path through an archive suggests its folders, and the archive is in the › menu of the
/// folder it is in.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_path_bar_looks_into_archives(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t\docs");
    for root in ROOTS {
        cx.dispatch_action(FocusPathBar);
        cx.simulate_input(&format!(r"{}\ph", shown(root)));
        wait_until(cx, &view, "its folders are suggested", |v| {
            v.suggestion_names() == ["photos"]
        });
        cx.simulate_keystrokes("escape");

        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let current = Some(PathBuf::from(root));
                v.show_folders(r"C:\t".into(), current, gpui::px(50.), true, window, cx);
            });
        });
        let name = arke_core::path::shown_name(Path::new(root));
        let docs = String::from("docs");
        let rows = [(docs, None::<String>, false), (name, None, true)];
        wait_until(cx, &view, "the archive is listed", |v| {
            v.path_popup_rows_for_test()
                .is_some_and(|found| found == rows)
        });
        cx.simulate_keystrokes("escape");
    }
    world.assert_kept_in(cx);
}

/// A path through an archive from another program leads into it, and is one step to go back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_path_through_an_archive_leads_into_it(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t\docs");
    for root in ROOTS {
        let photos = format!("{root}/photos");
        type_path(cx, &shown(&photos));
        wait_until(cx, &view, "into it", loaded(&photos));
        cx.simulate_keystrokes("alt-left");
        wait_until(cx, &view, "back", loaded(r"C:\t\docs"));
    }
    world.assert_kept_in(cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_changed_archive_is_listed_again(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, ROOTS[0]);
    let folder = Path::new(r"C:\t");
    settle_watcher(&world.disk, folder);
    world
        .archives
        .files()
        .add_file(Path::new(ROOTS[0]), "new.txt", 1);
    world.disk.emit_changed(folder, &["pack.zip"]);
    wait_until(cx, &view, "the new file shows", |v| {
        names(v).contains(&"new.txt".to_owned())
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tabs_panes_and_windows(cx: &mut TestAppContext) {
    let world = World::new();
    let (ws, view, cx) = world.window(cx, r"C:\t");
    for root in ROOTS {
        go(&view, cx, root);
        let photos = PathBuf::from(format!("{root}/photos"));
        view.update(cx, |_, cx| {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path: photos.clone(),
                activate: false,
            });
        });
        cx.run_until_parked();
        let tabs = ws.update(cx, |ws, cx| tab_paths(ws, cx));
        assert!(tabs.contains(&Some(photos)), "{tabs:?}");

        view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
        cx.run_until_parked();
        let panes = ws.update(cx, |ws, _| ws.pane_views());
        assert_eq!(panes.len(), 2);
        for pane in &panes {
            wait_until(cx, pane, "both panes show it", loaded(root));
        }
        cx.dispatch_action(crate::workspace::CompareFolders);
        cx.dispatch_action(crate::workspace::ToggleSyncBrowsing);
        cx.run_until_parked();
        view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
        cx.run_until_parked();

        // Nothing left over from other tests on this thread.
        crate::instance::take_new_windows();
        cx.dispatch_action(crate::workspace::NewWindow);
        cx.run_until_parked();
        assert_eq!(crate::instance::take_new_windows(), [None]);
    }
    world.assert_kept_in(cx);
}

/// Types `text` in the path bar and goes there.
fn type_path(cx: &mut VisualTestContext, text: &str) {
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(text);
    cx.simulate_keystrokes("enter");
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_path_bar_reads_as_a_path_through_the_archive(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    let copied = || world.shell.clipboard_text.lock().take();
    for root in ROOTS {
        let shown = shown(root);
        let photos = format!("{root}/photos");
        go(&view, cx, root);
        let crumbs = super::path_bar::crumbs(cx);
        assert_eq!(
            crumbs.last().map(String::as_str),
            shown.rsplit('\\').next(),
            "{crumbs:?}"
        );

        cx.dispatch_action(FocusPathBar);
        assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), shown);
        cx.simulate_input("ph");
        wait_until(cx, &view, "its folders are suggested", |v| {
            v.suggestion_names() == ["photos"]
        });
        cx.simulate_keystrokes("escape");
        type_path(cx, "photos");
        wait_until(cx, &view, "a name in it", loaded(&photos));
        type_path(cx, "..");
        wait_until(cx, &view, "one level up", loaded(root));
        type_path(cx, &format!(r"{shown}\photos"));
        wait_until(cx, &view, "the path as shown", loaded(&photos));

        cx.update(|window, cx| {
            let at = gpui::point(gpui::px(300.), gpui::px(20.));
            view.update(cx, |v, cx| v.open_path_menu(at, window, cx));
        });
        run_command(&view, cx, MenuCommand::CopyAddress);
        wait_shell_in(cx, "the address is copied", || {
            copied() == Some(format!(r"{shown}\photos"))
        });
        go(&view, cx, root);
        right_click(&view, cx, Some(1));
        run_command(&view, cx, MenuCommand::CopyPath);
        wait_shell_in(cx, "the path is copied", || {
            copied().is_some_and(|text| text.contains(&format!(r"{shown}\a.txt")))
        });
        type_path(cx, r"C:\t\docs");
        wait_until(cx, &view, "out of it", loaded(r"C:\t\docs"));
    }
    world.assert_kept_in(cx);
}

/// Every command in `entries`, in submenus and among the icon buttons too.
fn commands_in(entries: &[MenuEntryForTest], found: &mut Vec<MenuCommand>) {
    for entry in entries {
        match entry {
            MenuEntryForTest::Item(item) => found.push(item.command),
            MenuEntryForTest::Actions(items) => found.extend(items.iter().map(|i| i.command)),
            MenuEntryForTest::Submenu { children, .. } => commands_in(children, found),
            MenuEntryForTest::Separator => {}
        }
    }
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_menus_offer_only_what_works(cx: &mut TestAppContext) {
    use MenuCommand as C;
    /// Changes what is in the archive: what a folder, a file and the background have of it.
    const CHANGES: [&[MenuCommand]; 3] = [
        &[
            C::Cut,
            C::Rename,
            C::Delete,
            C::NewFolderIn,
            C::NewFileIn,
            C::PasteInto,
        ],
        &[C::Cut, C::Rename, C::Delete, C::MoveToNewFolder],
        &[C::NewFolder, C::NewTextFile, C::Paste],
    ];
    /// Takes a path on the disk.
    const NOT_THERE: &[MenuCommand] = &[
        C::ExtractHere,
        C::ExtractToFolder,
        C::OpenTerminal,
        C::RevealInExplorer,
        C::OpenInNewWindow,
        C::SetBackground,
    ];
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    let menu = |cx: &mut VisualTestContext, row: Option<usize>| {
        right_click(&view, cx, row);
        let found = view.update(cx, |v, _| {
            let mut found = Vec::new();
            let open = v.context_menu.open.as_ref().expect("the menu opens");
            commands_in(&open.entries, &mut found);
            found
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        found
    };
    for root in ROOTS {
        go(&view, cx, root);
        for row in [Some(0), Some(1), None] {
            let found = menu(cx, row);
            let wrong: Vec<_> = found.iter().filter(|c| NOT_THERE.contains(c)).collect();
            assert!(wrong.is_empty(), "{root} {row:?}: {wrong:?}");
        }
        // With something to paste.
        let files = ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\t\docs\out.txt")],
            cut: false,
        };
        *world.shell.clipboard.lock() = Some((files, 0));
        for (row, changes) in [Some(0), Some(1), None].into_iter().zip(CHANGES) {
            let found = menu(cx, row);
            for command in changes {
                let there = found.contains(command);
                assert_eq!(there, root == ROOTS[0], "{root} {row:?}: {command:?}");
            }
        }
        *world.shell.clipboard.lock() = None;
        for row in [Some(0), Some(1), None] {
            assert!(menu(cx, row).contains(&C::Properties), "{root} {row:?}");
        }
        assert!(menu(cx, None).contains(&C::ExtractAll), "the background");
        assert!(menu(cx, Some(0)).contains(&C::OpenInNewTab), "a folder");
        let found = menu(cx, Some(1));
        for command in [C::CopyPath, C::Copy, C::Compress, C::ChooseApp] {
            assert!(found.contains(&command), "a file: {command:?}");
        }
    }
    world.assert_kept_in(cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_menu_of_a_place_offers_only_what_works(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    for root in ROOTS {
        go(&view, cx, root);
        for place in [root.to_owned(), format!("{root}/photos")] {
            view.update(cx, |_, cx| {
                cx.emit(ExplorerEvent::FolderMenu {
                    path: PathBuf::from(&place),
                    position: gpui::point(gpui::px(300.), gpui::px(60.)),
                });
            });
            cx.run_until_parked();
            let labels = super::side_menus::labels(cx).expect("the menu opens");
            let has = |label: &str| labels.iter().any(|l| l == label);
            assert!(has(&t!("menu.copy_path")), "{labels:?}");
            assert!(has(&t!("menu.properties")), "{labels:?}");
            for wrong in [
                t!("menu.open_terminal"),
                t!("menu.copy"),
                t!("menu.cut"),
                t!("menu.paste"),
                t!("menu.rename"),
                t!("menu.delete"),
                t!("menu.more_options"),
                t!("menu.open_in_explorer"),
            ] {
                assert!(!has(&wrong), "{place}: {wrong} in {labels:?}");
            }
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
    }
    world.assert_kept_in(cx);
}

/// In an archive that can't be changed, a key that would says why right away: no question first,
/// nothing half begun, and nothing on the clipboard that a paste elsewhere would fail on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn keys_say_why_an_archive_stays_as_it_is(cx: &mut TestAppContext) {
    let world = World::new();
    let why = Some(Unchangeable::Format.to_string());
    let on_clipboard = ClipboardFiles {
        paths: vec![PathBuf::from(r"C:\t\docs\out.txt")],
        cut: false,
    };
    *world.shell.clipboard.lock() = Some((on_clipboard.clone(), 0));
    let (_ws, view, cx) = world.window(cx, ROOTS[1]);
    click_drawn(cx, "name:a.txt");
    for keys in [
        "ctrl-x",
        "ctrl-v",
        "delete",
        "shift-delete",
        "f2",
        "ctrl-shift-n",
    ] {
        view.update(cx, |v, cx| {
            v.error = None;
            v.select_index(1, cx);
        });
        cx.simulate_keystrokes(keys);
        for _ in 0..10 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        view.update(cx, |v, _| {
            assert_eq!(v.error, why, "{keys}");
            assert!(v.confirm_title().is_none(), "{keys} asks nothing");
            assert!(v.renaming.is_none(), "{keys} opens no name box");
        });
    }
    assert_eq!(world.shell.clipboard(), Some(on_clipboard));
    assert!(world.shell.ops().is_empty());
    world.assert_kept_in(cx);
}

/// A zip says why it can't be changed, too, when that is in it: it is signed, say.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_zip_that_stays_as_it_is_says_why(cx: &mut TestAppContext) {
    let world = World::new();
    let mut facts = FolderFacts::empty(ArchiveKind::Zip);
    facts.fixed = Some(Unchangeable::Signed);
    world.archives.set_facts(ROOTS[0], facts);
    let (_ws, view, cx) = world.window(cx, ROOTS[0]);
    click_drawn(cx, "name:a.txt");
    let inside = Path::new(ROOTS[0]).join("photos");
    wait_until(cx, &view, "it is known", |v| {
        v.fixed_archive(&inside) == Some(Unchangeable::Signed)
    });
    cx.simulate_keystrokes("delete");
    view.update(cx, |v, _| {
        assert_eq!(v.error, Some(Unchangeable::Signed.to_string()));
        assert!(v.confirm_title().is_none());
    });
    let other = Path::new("archive://C:/t/docs/other.zip!");
    assert_eq!(view.update(cx, |v, _| v.fixed_archive(other)), None);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn what_is_dragged_in_and_out(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    for root in ROOTS {
        // Into it: a folder and an archive beside it, and itself. Only a zip takes anything.
        go(&view, cx, r"C:\t");
        for (row, name) in [(0, "docs"), (1, "pack.7z"), (2, "pack.zip")] {
            let dragged = crate::explorer::DraggedFiles::from_list(view.downgrade(), row);
            let takes = cx.update(|window, cx| {
                let dest = Some(Path::new(root));
                crate::explorer::decide_for_test(&dragged, ROW, dest, window, cx)
                    .is_some_and(|decision| decision.accepts)
            });
            let should = root == ROOTS[0] && name != "pack.zip";
            assert_eq!(takes, should, "{root}: {name}");
        }

        // Out of it, where nothing takes items out (no service here): told in the pane, with
        // nothing done.
        go(&view, cx, root);
        view.update(cx, |v, cx| {
            v.error = None;
            v.select_index(1, cx);
        });
        let dragged = crate::explorer::DraggedFiles::from_list(view.downgrade(), 1);
        let dest = PathBuf::from(r"C:\t\docs");
        cx.update(|window, cx| {
            crate::explorer::drop_for_test(&dragged, ROW, Some(dest), window, cx);
        });
        wait_until(cx, &view, "the drop says so", |v| {
            v.error
                .as_ref()
                .is_some_and(|text| text.contains(&not_available()))
        });
        assert!(world.shell.ops().is_empty());
        assert!(world.shell.settled.lock().is_empty());
    }
    world.assert_kept_in(cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn favorites_the_shelf_and_home(cx: &mut TestAppContext) {
    use crate::assets::Icon;
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    for root in ROOTS {
        go(&view, cx, root);
        let item = Path::new(root).join("a.txt");
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|s| s.pinned.push(PathBuf::from(root)), cx);
            });
            ShelfStore::global(cx).update(cx, |shelf, cx| {
                shelf.clear(cx);
                shelf.add([(item, false)], cx);
            });
        });
        let recent = session_state(cx).recent;
        assert!(recent.iter().any(|p| p == Path::new(root)), "{recent:?}");
        let glyph = |place: &str| crate::assets::folder_glyph(Path::new(place));
        assert!(glyph(root) == Icon::Zip, "{root}");
        assert_eq!(glyph(&format!("{root}/photos")), Icon::Folder);

        go(&view, cx, r"C:\t\docs");
        view.update(cx, |v, cx| {
            v.error = None;
            whole_shelf_to_here(v, false, cx);
        });
        wait_until(cx, &view, "the shelf says so", |v| {
            v.error
                .as_ref()
                .is_some_and(|text| text.contains(&not_available()))
        });
        assert!(world.shell.settled.lock().is_empty());
    }
    open_home(cx, false);
    world.assert_kept_in(cx);
}

/// An archive opened as a folder shows the icon its file has in the list, in its tab, among the
/// favorites, on Home and in the path bar.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_archive_has_the_same_icon_as_a_folder_and_as_a_file() {
    let archive = |path: &str| crate::assets::archive_type(Path::new(path));
    assert_eq!(archive(ROOTS[0]).as_deref(), Some("zip"));
    assert_eq!(archive(ROOTS[1]).as_deref(), Some("7z"));
    for folder in [format!("{}/photos", ROOTS[0]), r"C:\t\docs".to_owned()] {
        assert_eq!(archive(&folder), None, "{folder}");
    }
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn previews_come_out_of_the_archive(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    cx.simulate_resize(gpui::size(gpui::px(1500.), gpui::px(800.)));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    s.preview_pane = true;
                    s.folder_sizes = true;
                },
                cx,
            );
        });
    });
    for root in ROOTS {
        go(&view, cx, root);
        view.update(cx, |v, cx| v.select_index(1, cx));
        wait_until_app(cx, &view, "the text shows", |v, cx| {
            v.preview.read(cx).shown().is_some_and(|preview| {
                preview.path == Path::new(root).join("a.txt")
                    && matches!(preview.body, PreviewBody::Text { .. })
            })
        });
        // A picture and a folder: neither is asked of the system, and the photo view has no
        // blank tile waiting for a thumbnail.
        for row in [2, 0] {
            view.update(cx, |v, cx| v.select_index(row, cx));
            world.assert_kept_in(cx);
        }
        assert!(view.update(cx, |v, cx| v.network_unread(Path::new(root), cx)));
    }
}

/// What the archive says of `root`'s items: `photos` (300 bytes in two files), `a.txt`, which
/// needs the password, and `b.jpg`.
fn facts_of(root: &str) -> FolderFacts {
    let item = |size, packed, files, encrypted| ItemFacts {
        size,
        packed,
        files,
        encrypted,
        ..ItemFacts::default()
    };
    let zip = root == ROOTS[0];
    let packed = |bytes| zip.then_some(bytes);
    let kind = if zip {
        ArchiveKind::Zip
    } else {
        ArchiveKind::SevenZip
    };
    let mut facts = FolderFacts::empty(kind)
        .with("photos", item(300, packed(150), 2, false))
        .with("a.txt", item(4000, packed(1000), 0, true))
        .with("b.jpg", item(5, packed(5), 0, false));
    facts.folder = ItemFacts {
        dirs: 1,
        ..item(4305, packed(1155), 4, true)
    };
    facts
}

/// What is drawn of `name`'s row: its cells as a screen reader reads them.
fn row_text(cx: &mut VisualTestContext, name: &str) -> String {
    super::screen::connect(cx);
    let start = format!("{name}, ");
    super::screen::Screen::read(cx)
        .with_role("ListBoxOption")
        .map(|n| n.label().to_owned())
        .find(|label| label.starts_with(&start))
        .unwrap_or_default()
}

/// A zip has File Explorer's two columns more, every archive a lock on what needs the password,
/// and folders the size the archive says.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_archive_tells_more_of_its_items(cx: &mut TestAppContext) {
    use crate::prefs::Col;
    let world = World::new();
    for root in ROOTS {
        world.archives.set_facts(root, facts_of(root));
    }
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(800.)));
    // On unless turned off.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| s.folder_sizes = false, cx);
        });
    });
    let columns = |cx: &mut VisualTestContext| -> Vec<Col> {
        let header = view.update(cx, |v, _| v.header_columns_for_test());
        header.into_iter().map(|(col, ..)| col).collect()
    };
    assert!(!columns(cx).contains(&Col::Packed));
    for root in ROOTS {
        let zip = root == ROOTS[0];
        go(&view, cx, root);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            crate::explorer::drawn::take();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let drawn = crate::explorer::drawn::take();
            let locked = |name: &str| drawn.get(name).is_some_and(|m| m.contains("locked"));
            if locked("a.txt") {
                assert!(!locked("b.jpg") && !locked("photos"));
                break;
            }
            assert!(Instant::now() < deadline, "no lock: {drawn:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        let shown = columns(cx);
        assert_eq!(shown.ends_with(&Col::OF_ZIP), zip, "{shown:?}");
        assert_eq!(row_text(cx, "a.txt").ends_with("75%"), zip);
        if zip {
            // Their numbers are as large as the other details (#2752).
            let mut line = |cell| cx.debug_bounds(cell).expect("drawn").size.height;
            let other = line("cell-type");
            assert_eq!([line("cell-packed"), line("cell-ratio")], [other; 2]);
        }

        // A folder has one with "Calculate folder sizes" on, without a walk.
        let photos = row_text(cx, "photos");
        assert!(!photos.contains("300"), "{photos}");
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|s| s.folder_sizes = true, cx);
            });
        });
        wait_until(cx, &view, "the folder has a size", |v| {
            v.folder_size("photos")
                == crate::explorer::FolderSize::Known {
                    bytes: 300,
                    fresh: true,
                }
        });
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|s| s.folder_sizes = false, cx);
            });
        });
    }
    go(&view, cx, r"C:\t");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(!columns(cx).contains(&Col::Packed));
    world.assert_kept_in(cx);
}

/// An empty archive is told from an empty folder, and from one whose items Arke leaves out; one
/// that can't be read leaves the pane where it was with the reason, or has the error page.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_archive_with_nothing_to_list_says_why(cx: &mut TestAppContext) {
    let world = World::new();
    let root = "archive://C:/t/empty.7z!";
    world.archives.insert(root, vec![dir("in")]);
    world.archives.insert(&format!("{root}/in"), Vec::new());
    let mut facts = FolderFacts::empty(ArchiveKind::SevenZip);
    facts.left_out.links = 2;
    let links = "archive://C:/t/links.7z!";
    world.archives.set_facts(links, facts);
    world.archives.insert(links, Vec::new());
    let (_ws, view, cx) = world.window(cx, &format!("{root}/in"));
    let texts = |cx: &mut VisualTestContext| view.update(cx, |v, cx| v.empty_archive_texts(cx));
    assert_eq!(texts(cx), (t!("list.empty").into_owned(), None));

    go(&view, cx, links);
    let title = t!("list.empty_archive").into_owned();
    let hint = t!("list.archive_left_out").into_owned();
    let said = (title, Some(hint));
    wait_until_app(cx, &view, "what is left out is said", |v, cx| {
        v.empty_archive_texts(cx) == said
    });

    let broken = Path::new(ROOTS[0]);
    let files = world.archives.files();
    files.fail(broken, std::io::ErrorKind::InvalidData);
    view.update(cx, |v, cx| {
        v.navigate(broken.to_path_buf(), NavKind::New, cx);
    });
    wait_until(cx, &view, "the reason is told", |v| {
        v.error.as_ref().is_some_and(|e| e.contains("pack.zip"))
    });
    wait_until(cx, &view, "the pane stays", loaded(links));
}

/// Properties reads the archive's index alone, of an item and of the archive, and has nothing to
/// change.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn properties_show_what_the_archive_says(cx: &mut TestAppContext) {
    use super::properties_window::{info, props_with, ready, texts};
    let world = World::new();
    for root in ROOTS {
        let zip = root == ROOTS[0];
        world.archives.set_facts(root, facts_of(root));
        let item = format!("{root}/a.txt");
        let (view, cx) = props_with(cx, world.services(), &[(item.as_str(), false)]);
        ready(cx, &view);
        assert_eq!(info(cx, &t!("col.location")), Some(shown(root)));
        let packed = info(cx, &t!("col.packed"));
        assert_eq!(packed.is_some(), zip, "{packed:?}");
        let locked = t!("archive.locked").into_owned();
        assert!(texts(cx).iter().any(|text| text.contains(&locked)));
        for there in ["props-name", "props-native", "props-app", "props-ondisk"] {
            assert!(cx.debug_bounds(there).is_none(), "{there}");
        }

        let (view, cx) = props_with(cx, world.services(), &[(root, true)]);
        ready(cx, &view);
        assert_eq!(info(cx, &t!("col.location")).as_deref(), Some(r"C:\t"));
        let contains = info(cx, &t!("props.contains_label"));
        assert!(contains.is_some_and(|text| text.contains('4')));
        assert_eq!(cx.debug_bounds("props-fixed").is_some(), !zip);
    }
    assert_eq!(world.told(), Vec::<String>::new());
}

/// "Extract" inside an archive makes a new folder beside it, with a number when the name is taken,
/// though the folder it goes in isn't the one listed. The archive is a real one, on the disk.
#[gpui::test]
fn an_archive_is_extracted_from_inside(cx: &mut TestAppContext) {
    use std::io::Write as _;
    let disk = tempfile::tempdir().unwrap();
    let archive = disk.path().join("one.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    for name in ["a.txt", "sub/b.txt"] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"extracted").unwrap();
    }
    zip.finish().unwrap();
    std::fs::create_dir(disk.path().join("One")).unwrap();

    let world = World::new();
    let root = arke_core::archive_path::ArchivePath::new(&archive, "").unwrap();
    let root = root.to_path().to_string_lossy().into_owned();
    let items = vec![dir("sub"), file("a.txt", 9)];
    world.archives.insert(&root, items);
    let (_ws, view, cx) = world.window(cx, &root);
    super::screen::connect(cx);
    let screen = super::screen::Screen::read(cx);
    assert!(screen.find(&t!("ctx.extract")).is_some(), "the toolbar");
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::ExtractAll);
    wait_until(cx, &view, "extracted", |v| v.archives.jobs.is_empty());
    let made = disk.path().join("one (2)");
    assert_eq!(std::fs::read(made.join("a.txt")).unwrap(), b"extracted");
    assert!(made.join("sub").join("b.txt").exists());
    let here = view.update(cx, |v, _| (v.error.clone(), v.notice.text.is_some()));
    assert_eq!(here, (None, true), "the pane stays, and says it is done");
    assert!(view.update(cx, |v, _| loaded(&root)(v)));
}

/// The status row's size of the folder comes from the archive, without a walk.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_status_row_counts_what_is_in_an_archive(cx: &mut TestAppContext) {
    use super::status_chip::row_text as status;
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| s.status_chip = true, cx);
        });
    });
    let size = arke_core::format::format_size(4305);
    let total = t!("info.size_total", size = size).into_owned();
    for root in ROOTS {
        world.archives.set_facts(root, facts_of(root));
        go(&view, cx, root);
        cx.update(|window, _| window.refresh());
        click_drawn(cx, "status-row-info");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !status(cx).is_some_and(|text| text.contains(&total)) {
            assert!(Instant::now() < deadline, "no size: {:?}", status(cx));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    world.assert_kept_in(cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn searching_sorting_and_views(cx: &mut TestAppContext) {
    use MenuCommand as C;
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, r"C:\t");
    for root in ROOTS {
        go(&view, cx, root);
        let columns = view.update(cx, |v, _| v.sort_columns());
        assert!(columns.contains(&SortColumn::Size));
        for unread in [
            SortColumn::Created,
            SortColumn::Dimensions,
            SortColumn::Bitrate,
        ] {
            assert!(!columns.contains(&unread), "{unread:?} is not offered");
        }
        for command in [
            C::SortBy(SortColumn::Size),
            C::GroupBy(Some(SortColumn::Type)),
            C::ViewIcons,
            C::ViewColumns,
            C::ViewList,
            C::GroupOff,
            C::SortBy(SortColumn::Name),
            C::ViewDetails,
        ] {
            run_command(&view, cx, command);
            assert_eq!(view.update(cx, |v, _| names(v)).len(), 3, "{command:?}");
        }
        world.assert_kept_in(cx);

        cx.dispatch_action(FocusSearch);
        cx.simulate_input("c.txt");
        wait_until(cx, &view, "what is below is found", |v| {
            final_hits(v).iter().any(|hit| hit.ends_with("c.txt"))
        });
        assert!(
            !view.update(cx, |v, _| v.contents_usable()),
            "nothing is unpacked to search it"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    world.assert_kept_in(cx);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_last_session_brings_it_back(cx: &mut TestAppContext) {
    let world = World::new();
    let session = {
        let (ws, view, cx) = world.window(cx, ROOTS[0]);
        go(&view, cx, &format!("{}/photos", ROOTS[1]));
        ws.update(cx, |ws, cx| ws.session_snapshot(cx))
    };
    let text = serde_json::to_string(&session).unwrap();
    let saved: crate::settings::Session = serde_json::from_str(&text).unwrap();
    assert_eq!(saved, session);

    let place = format!("{}/photos", ROOTS[1]);
    let (services, start) = (world.services(), PathBuf::from(&place));
    let (ws, cx) = cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            start,
            false,
            Some(saved),
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "it is back", loaded(&place));
    world.assert_kept_in(cx);
}

/// A launcher or a script is told the archive file and the place in it, not a folder: it would
/// take that for one it can open.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_tool_is_told_the_archive(cx: &mut TestAppContext) {
    let world = World::new();
    let (ws, view, cx) = world.window(cx, r"C:\t");
    for root in ROOTS {
        let file = PathBuf::from(shown(root));
        let photos = format!("{root}/photos");
        for (place, inside) in [(root, ""), (photos.as_str(), "photos")] {
            go(&view, cx, place);
            view.update(cx, |v, cx| v.select_index(0, cx));
            let state = ws.update(cx, |ws, cx| ws.api_state_for_test(cx));
            let pane = &state.tabs[0].panes[0];
            let location = crate::api::Location::Archive {
                file: file.clone(),
                inside: inside.to_owned(),
            };
            assert_eq!(pane.location, location);
            assert_eq!(pane.selection, Vec::<String>::new(), "{root}");
        }
    }
}

/// Whatever asks, [`RemoteShell`] is where a place in an archive stops: here each call is made
/// with one, as code that forgot to ask would.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_system_is_never_told_a_place_in_an_archive() {
    let world = World::new();
    let system = world.services().shell;
    let disk = Path::new(r"C:\t\docs");
    let on_disk = [disk.join("out.txt")];
    for root in ROOTS {
        let folder = Path::new(root);
        let items = [folder.join("a.txt")];
        let item = items[0].as_path();
        let refused = |call: &str, result: Result<(), ShellError>| {
            let text = result.err().map(|e| e.to_string());
            assert_eq!(text, Some(not_available()), "{root}: {call}");
        };
        let files = ClipboardFiles {
            paths: items.to_vec(),
            cut: false,
        };
        refused("open", system.open(item, None));
        refused("clipboard", system.set_clipboard_files(&files).map(drop));
        refused("share", system.share(items.to_vec(), "", None));
        refused("reveal", system.reveal_in_explorer(item, true));
        refused("terminal", system.open_terminal(folder));
        refused("command", system.run_in("dir", folder));
        refused("menu", system.shell_menu(&items, false, false).map(drop));
        refused("run", system.run_with_files(&on_disk[0], &items));
        refused("run in it", system.run_with_files(item, &on_disk));
        refused("choose", system.choose_app(item, None));
        refused("default", system.set_default_app(item, None));
        refused("sheet", system.show_properties(&items, None));
        refused("attributes", system.set_attributes(&items, 1, 0));
        refused("unblock", system.unblock(item));
        refused("pdf", system.render_pdf(item, 0, (9, 9)).map(drop));
        refused("link", system.create_shortcuts(&items, disk).map(drop));
        refused(
            "restore",
            system.recycle_restore_to(&[], folder, None).map(drop),
        );
        let failed = system.open_many(&items, None);
        assert_eq!(failed.len(), 1, "{root}: open_many");

        assert!(system.file_icon(item, 32).is_none());
        assert!(system.shortcut_target(item).is_none());
        assert!(system.type_apps(item, 32).is_empty());
        assert!(!system.is_local_disk(folder) && !system.has_recycle_bin(item));
        assert!(!system.can_elevate(&items));
        assert!(matches!(system.video_thumbnail(item, 9), Ok(None)));
        assert!(matches!(system.media_details(item), Ok(None)));
    }
    assert_eq!(world.told(), Vec::<String>::new());
}

/// An operation with one place in an archive among its items does none of it: not the half the
/// system could.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn operations_on_archives_are_refused_whole() {
    let world = World::new();
    let system = world.services().shell;
    let disk = PathBuf::from(r"C:\t\docs");
    let on_disk = disk.join("out.txt");
    for root in ROOTS {
        let folder = PathBuf::from(root);
        let item = folder.join("a.txt");
        let both = vec![on_disk.clone(), item.clone()];
        let name = String::from("new");
        let (sources, dest) = (vec![on_disk.clone()], folder.clone());
        for op in [
            FileOp::Copy {
                sources: both.clone(),
                dest: disk.clone(),
            },
            FileOp::Move {
                sources: both.clone(),
                dest: disk.clone(),
            },
            FileOp::Copy { sources, dest },
            FileOp::Delete {
                paths: both.clone(),
                recycle: true,
            },
            FileOp::Rename {
                path: item,
                new_name: name.clone(),
            },
            FileOp::RenameMany {
                items: both.iter().map(|p| (p.clone(), name.clone())).collect(),
            },
            FileOp::NewFolder {
                parent: folder.clone(),
                name: name.clone(),
            },
            FileOp::NewFile {
                parent: folder,
                name,
            },
        ] {
            let progress = Arc::default();
            let settled = crate::shell::SettledOp::unchecked(op.clone());
            let answers = [
                system.file_op(&op, None),
                system.file_op_undoable(&op, None).0,
                system.file_op_tracked(&op, None, &progress).0,
                system.file_op_settled(&settled, None, &progress).0,
                system.file_op_elevated(&settled, None, &progress),
            ];
            for answer in answers {
                let text = answer.err().map(|e| e.to_string());
                assert_eq!(text, Some(not_available()), "{op:?}");
            }
        }
    }
    assert!(world.shell.ops().is_empty());
    assert_eq!(world.told(), Vec::<String>::new());
}
