// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for PDF and Office previews, cloud sync states and the shelf.

use super::kit::show_preview_pane;
use super::*;
use crate::explorer::drop_policy::{Role, Target};
use crate::explorer::{PreviewBody, ShelfDrag};
use crate::shelf::ShelfStore;
use arke_core::entry::CloudSync;
use arke_core::filetype::FileKind;
use std::sync::Arc;

/// Page and page count of the PDF on screen.
fn pdf_page(v: &Explorer, cx: &App) -> Option<(u32, u32)> {
    match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Pdf(view)) => Some((view.page, view.render.pages)),
        _ => None,
    }
}

fn wait_page(cx: &mut VisualTestContext, view: &Entity<Explorer>, page: u32) {
    wait_until_app(cx, view, &format!("page {page}"), |v, cx| {
        pdf_page(v, cx) == Some((page, 5))
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn quick_look_turns_pdf_pages(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100), file("b.txt", 5)]);
    fs.set_content(Path::new(r"C:\p\b.txt"), b"hello".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("down space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    wait_page(cx, &view, 0);
    // Left/Right, Page Up/Down, Home/End turn pages and stop at the ends.
    cx.simulate_keystrokes("right");
    wait_page(cx, &view, 1);
    cx.simulate_keystrokes("pagedown");
    wait_page(cx, &view, 2);
    cx.simulate_keystrokes("end");
    wait_page(cx, &view, 4);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, cx| pdf_page(v, cx)), Some((4, 5)));
    cx.simulate_keystrokes("home");
    wait_page(cx, &view, 0);
    cx.simulate_keystrokes("left pageup");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, cx| pdf_page(v, cx)), Some((0, 5)));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.pdf"]);
    // Every page was rendered off the UI thread for Quick Look's box; page 0 came from the cache
    // the second time.
    let renders = shell.pdf_renders.lock().clone();
    let pages: Vec<u32> = renders.iter().map(|(_, page, _)| *page).collect();
    assert_eq!(pages, [0, 1, 2, 4]);
    assert!(
        renders
            .iter()
            .all(|(path, _, (w, h))| { path == Path::new(r"C:\p\a.pdf") && *w > 100 && *h > 100 })
    );
    // Up and Down still move between files.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "text preview", |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| p.entry.name.as_ref() == "b.txt")
    });
    cx.simulate_keystrokes("right");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["b.txt"]);
    cx.simulate_keystrokes("up");
    wait_page(cx, &view, 0);
    assert_eq!(
        shell.pdf_renders.lock().len(),
        4,
        "the first page was cached"
    );
}

/// An online-only PDF is never rendered (that would download it).
#[gpui::test]
fn online_only_pdfs_are_not_rendered(cx: &mut TestAppContext) {
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![Entry::new(
            "cloud.pdf",
            EntryKind::File,
            100,
            None,
            RECALL_ON_DATA_ACCESS,
        )],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "cloud body", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Cloud)
        )
    });
    assert!(shell.pdf_renders.lock().is_empty());
}

/// What Quick Look says of a PDF the system failed to draw with `code`, and no program has a
/// thumbnail for.
fn pdf_failure(cx: &mut TestAppContext, code: i32) -> String {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("broken.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    *shell.pdf_fails_with.lock() = Some(code);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "the reason", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Unreadable(_))
        )
    });
    view.update(cx, |v, cx| {
        match v.preview.read(cx).shown().map(|p| &p.body) {
            Some(PreviewBody::Unreadable(reason)) => reason.to_string(),
            _ => String::new(),
        }
    })
}

/// A Windows without its PDF component (a slimmed-down one answers "Class not registered") says
/// so, not that the file may be protected or damaged (#1729); any other failure keeps its text.
#[gpui::test]
fn a_windows_without_the_pdf_component_says_so(cx: &mut TestAppContext) {
    const CLASS_NOT_REGISTERED: i32 = -2_147_221_164;
    let text = pdf_failure(cx, CLASS_NOT_REGISTERED);
    assert!(text.contains("no PDF preview component"), "{text}");
    assert!(!text.contains("damaged"), "{text}");
}

/// #2608: without Windows' PDF component, the first page as the PDF program's thumbnail provider
/// makes it stands in for the text.
#[gpui::test]
fn a_pdf_windows_cant_draw_shows_a_programs_picture(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    *shell.pdf_fails_with.lock() = Some(-2_147_221_164);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "the picture", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        )
    });
}

#[gpui::test]
fn a_pdf_that_cant_be_opened_keeps_its_text(cx: &mut TestAppContext) {
    const ACCESS_DENIED: i32 = -2_147_024_891;
    assert_eq!(
        pdf_failure(cx, ACCESS_DENIED),
        t!("preview.pdf_unreadable").into_owned()
    );
}

/// Sync states come from the shell's scan (placeholders not in sync) and from attributes (plain
/// files inside a sync root). The folder counts as a cloud folder even though no sidebar place
/// lists it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cloud_states_come_from_the_scan(cx: &mut TestAppContext) {
    const REPARSE: u32 = 0x400;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\sync",
        vec![
            Entry::new("busy.txt", EntryKind::File, 1, None, REPARSE),
            Entry::new("done.txt", EntryKind::File, 1, None, REPARSE),
            Entry::new(
                "online.txt",
                EntryKind::File,
                1,
                None,
                REPARSE | RECALL_ON_DATA_ACCESS,
            ),
            Entry::new("fresh.txt", EntryKind::File, 1, None, 0),
        ],
    );
    fs.insert_dir(r"C:\plain", vec![file("x.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        syncing: vec![Arc::from("busy.txt")],
        not_synced: Vec::new(),
    };
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\sync");
    wait_until(cx, &view, "load", loaded(r"C:\sync"));
    wait_until(cx, &view, "states", |v| {
        v.cloud.sync_of("busy.txt") == Some(CloudSync::Syncing)
    });
    view.update(cx, |v, _| {
        assert_eq!(v.cloud.sync_of("fresh.txt"), Some(CloudSync::NotSynced));
        assert_eq!(v.cloud.sync_of("done.txt"), None);
        assert_eq!(v.cloud.sync_of("online.txt"), None);
        assert!(v.in_cloud(Path::new(r"C:\sync\done.txt")));
        assert!(!v.in_cloud(Path::new(r"C:\plain\x.txt")));
    });
    // Only local placeholders were opened; the online-only one was left alone.
    let scans = std::mem::take(&mut *shell.cloud_scans.lock());
    assert!(scans.iter().all(|(dir, _)| dir == Path::new(r"C:\sync")));
    let mut items: Vec<String> = (scans.iter())
        .flat_map(|(_, items)| items.iter().map(ToString::to_string))
        .collect();
    items.sort();
    items.dedup();
    assert_eq!(items, ["busy.txt", "done.txt"]);

    // Another folder outside any sync root: no states.
    *shell.cloud.lock() = crate::shell::CloudScan::default();
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "plain", loaded(r"C:\plain"));
    wait_shell("second scan", || {
        let scans = shell.cloud_scans.lock();
        scans.iter().any(|(dir, _)| dir == Path::new(r"C:\plain"))
    });
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.cloud.sync_of("x.txt")), None);
}

/// Only the rows on screen and near it are asked about, in a folder of any size: the last of 25,000
/// has its state once it is scrolled to (past the 20,000th none had), and most are never asked
/// about.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_big_cloud_folder_is_asked_about_as_it_is_looked_at(cx: &mut TestAppContext) {
    const REPARSE: u32 = 0x400;
    const ITEMS: usize = 25_000;
    let fs = FakeFs::new();
    let item = |n: usize| {
        let attributes = if n.is_multiple_of(2) { REPARSE } else { 0 };
        Entry::new(format!("{n:05}"), EntryKind::File, 1, None, attributes)
    };
    fs.insert_dir(r"C:\sync", (0..ITEMS).map(item).collect());
    let last = format!("{:05}", ITEMS - 1);
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\sync");
    wait_until(cx, &view, "load", loaded(r"C:\sync"));
    wait_until(cx, &view, "the first states", |v| {
        v.cloud.sync_of("00001") == Some(CloudSync::NotSynced)
    });
    assert_eq!(view.update(cx, |v, _| v.cloud.sync_of(&last)), None);

    cx.simulate_keystrokes("end");
    wait_until(cx, &view, "the last one's state", |v| {
        v.cloud.sync_of(&last) == Some(CloudSync::NotSynced)
    });
    let asked: usize = (shell.cloud_scans.lock().iter())
        .map(|(_, items)| items.len())
        .sum();
    assert!(asked < ITEMS / 10, "asked about {asked}");
    // What was asked about before is still known.
    assert_eq!(
        view.update(cx, |v, _| v.cloud.sync_of("00001")),
        Some(CloudSync::NotSynced)
    );
}

/// A folder inside a sync root is announced to the shell while the pane shows it (some sync
/// clients only fill a folder when a shell window shows it, #319); one outside isn't. A hint that
/// its items changed shows items added without a watcher event, without F5; F5 tells the shell of
/// the visit again on the same announcement; a "Show in folder" caller that found the
/// announcement selects in the pane.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cloud_folders_are_announced_and_rechecked(cx: &mut TestAppContext) {
    const ONLINE_ONLY: u32 = 0x400 | 0x40_0000;
    let fs = FakeFs::new();
    let cloud = Path::new(r"C:\Cloud");
    fs.insert_dir(cloud, vec![file("local.txt", 2)]);
    fs.insert_dir(r"C:\plain", vec![file("x.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\Cloud");
    wait_until(cx, &view, "load", loaded(r"C:\Cloud"));
    wait_shell_in(cx, "announced", || !shell.folder_visits.lock().is_empty());
    let slot = view.entity_id().as_u64();
    let announced = (slot, Some(PathBuf::from(r"C:\Cloud")));
    assert_eq!(
        *shell.folder_visits.lock(),
        std::slice::from_ref(&announced)
    );

    // The sync client adds an online-only placeholder, and no watcher event comes.
    fs.add_entry(
        cloud,
        Entry::new("remote.txt", EntryKind::File, 12, None, ONLINE_ONLY),
    );
    let changed = shell.visit_changed.lock().take().expect("the visit's hint");
    changed();
    wait_until(cx, &view, "the client's item", |v| {
        names(v) == ["local.txt", "remote.txt"]
    });
    // The list changed, so the folder was scanned again, but it isn't announced twice.
    cx.run_until_parked();
    assert_eq!(
        *shell.folder_visits.lock(),
        std::slice::from_ref(&announced)
    );

    // F5 tells the shell of the visit again, on the same announcement.
    view.update_in(cx, |v, window, cx| {
        v.refresh(&crate::explorer::Refresh, window, cx);
    });
    wait_until(cx, &view, "refreshed", loaded(r"C:\Cloud"));
    cx.run_until_parked();
    assert_eq!(*shell.folder_revisits.lock(), [slot]);
    assert_eq!(
        *shell.folder_visits.lock(),
        std::slice::from_ref(&announced)
    );

    // "Show in folder" through the announcement selects in the pane, item by item.
    let select = shell
        .visit_select
        .lock()
        .take()
        .expect("the visit's selection");
    select(vec![Arc::from("remote.txt")]);
    wait_until(cx, &view, "one selected", |v| {
        selected_names(v) == ["remote.txt"]
    });
    select(vec![Arc::from("remote.txt"), Arc::from("local.txt")]);
    wait_until(cx, &view, "both selected", |v| {
        let mut names = selected_names(v);
        names.sort();
        names == ["local.txt", "remote.txt"]
    });

    // Leaving ends the visit; a folder outside a sync root isn't announced.
    *shell.cloud.lock() = crate::shell::CloudScan::default();
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "plain", loaded(r"C:\plain"));
    wait_shell_in(cx, "plain scanned", || {
        shell
            .cloud_scans
            .lock()
            .iter()
            .any(|(dir, _)| dir == Path::new(r"C:\plain"))
    });
    cx.run_until_parked();
    assert_eq!(*shell.folder_visits.lock(), [announced, (slot, None)]);
}

/// A folder whose files are online-only looks like any folder by its attributes: it shows the
/// cloud, as the sync client says, not the check of a folder that is all here. The sync client is
/// asked once per folder drawn, as before.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_of_online_only_files_shows_the_cloud(cx: &mut TestAppContext) {
    use arke_core::entry::CloudStatus;
    let fs = FakeFs::new();
    let folder = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0x410);
    fs.insert_dir(
        Path::new(r"C:\Cloud"),
        vec![folder("here"), folder("online")],
    );
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    *shell.holding_online_only.lock() = vec![Arc::from("online")];
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\Cloud");
    wait_until(cx, &view, "load", loaded(r"C:\Cloud"));
    let status = |v: &Explorer, name: &str| {
        let sync = v.cloud.sync_of(name);
        folder(name).cloud_status(true, sync)
    };
    wait_until(cx, &view, "the cloud", |v| {
        status(v, "online") == Some(CloudStatus::OnlineOnly)
    });
    view.update(cx, |v, _| {
        assert_eq!(status(v, "here"), Some(CloudStatus::Local));
    });
    let asked = shell.provider_reads.lock().concat();
    assert_eq!(asked.iter().filter(|n| &***n == "online").count(), 1);
}

/// #1059: a hint that changed nothing reads again only the items still uploading, not every drawn
/// item (each read asks the sync client, which may answer with another hint); a file written is
/// read again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_hint_that_changes_nothing_reads_only_the_uploads_again(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let cloud = Path::new(r"C:\Cloud");
    fs.insert_dir(cloud, vec![file("a.txt", 1), file("up.bin", 2)]);
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    *shell.uploading.lock() = vec![Arc::from("up.bin")];
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\Cloud");
    wait_until(cx, &view, "load", loaded(r"C:\Cloud"));
    wait_shell_in(cx, "announced", || !shell.folder_visits.lock().is_empty());
    let read_a = |shell: &FakeShell, from: usize| {
        shell.provider_reads.lock()[from..]
            .iter()
            .flatten()
            .any(|n| &**n == "a.txt")
    };
    wait_shell_in(cx, "first reads", || read_a(&shell, 0));
    cx.run_until_parked();

    let before = (shell.provider_reads.lock().len(), fs.read_dir_calls());
    let changed = shell.visit_changed.lock().take().expect("the visit's hint");
    for _ in 0..3 {
        changed();
        wait_shell_in(cx, "the recheck", || {
            shell.provider_reads.lock().len() > before.0 && fs.read_dir_calls() > before.1
        });
        cx.run_until_parked();
    }
    assert!(
        !read_a(&shell, before.0),
        "{:?}",
        shell.provider_reads.lock()
    );

    // A file written (saved, so its upload starts) is read again.
    let before = shell.provider_reads.lock().len();
    fs.add_entry(cloud, file("a.txt", 5));
    fs.emit_changed(cloud, &["a.txt"]);
    // The drawn rows ask for the reads.
    for _ in 0..200 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        if read_a(&shell, before) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("not read again: {:?}", shell.provider_reads.lock());
}

/// A recheck that finds the sync client's items while the list changes under it (a watcher
/// delta for another item) doesn't drop them: it runs once more against the new list and
/// reloads, so they show without F5 (#319).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_recheck_racing_a_watcher_delta_still_shows_the_items(cx: &mut TestAppContext) {
    const ONLINE_ONLY: u32 = 0x400 | 0x40_0000;
    let fs = FakeFs::new();
    let cloud = Path::new(r"C:\Cloud");
    fs.insert_dir(cloud, vec![file("local.txt", 2)]);
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\Cloud");
    wait_until(cx, &view, "load", loaded(r"C:\Cloud"));
    wait_shell_in(cx, "announced", || !shell.folder_visits.lock().is_empty());

    // The recheck's listing waits while the client fills the folder without a watcher event.
    fs.hang(cloud);
    let before = fs.read_dir_calls();
    let changed = shell.visit_changed.lock().take().expect("the visit's hint");
    changed();
    wait_shell_in(cx, "the recheck listing", || fs.read_dir_calls() > before);
    fs.add_entry(
        cloud,
        Entry::new("remote.txt", EntryKind::File, 12, None, ONLINE_ONLY),
    );
    // Meanwhile the watcher reports another item, so the list moves on.
    fs.add_entry(cloud, file("other.txt", 1));
    fs.emit_changed(cloud, &["other.txt"]);
    wait_until(cx, &view, "the watched item", |v| {
        names(v) == ["local.txt", "other.txt"]
    });
    fs.release(cloud);
    wait_until(cx, &view, "the client's item", |v| {
        names(v) == ["local.txt", "other.txt", "remote.txt"]
    });
}

/// Items that list as plain ones next to placeholders are not synced only if the items themselves
/// say they aren't placeholders: a sync client's in-sync folders and files listed without their
/// reparse point attribute and showed a red mark, File Explorer a green check (#319).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn placeholders_listed_as_plain_items_are_not_marked_not_synced(cx: &mut TestAppContext) {
    const REPARSE: u32 = 0x400;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\Cloud",
        vec![
            Entry::new(
                "online.docx",
                EntryKind::File,
                1,
                None,
                REPARSE | RECALL_ON_DATA_ACCESS,
            ),
            Entry::new("sub1", EntryKind::Dir, 0, None, 0x10),
            Entry::new("top.txt", EntryKind::File, 1, None, 0x20),
            Entry::new("fresh.txt", EntryKind::File, 1, None, 0x20),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    *shell.cloud_placeholders.lock() = vec![Arc::from("sub1"), Arc::from("top.txt")];
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\Cloud");
    wait_until(cx, &view, "load", loaded(r"C:\Cloud"));
    wait_until(cx, &view, "states", |v| {
        v.cloud.sync_of("fresh.txt") == Some(CloudSync::NotSynced)
    });
    view.update(cx, |v, _| {
        assert_eq!(v.cloud.sync_of("sub1"), None);
        assert_eq!(v.cloud.sync_of("top.txt"), None);
        assert_eq!(v.cloud.sync_of("online.docx"), None);
    });
}

fn shelf_paths(cx: &mut VisualTestContext) -> Vec<(PathBuf, bool, bool)> {
    cx.update(|_, cx| {
        ShelfStore::global(cx)
            .read(cx)
            .shelf()
            .items()
            .iter()
            .map(|i| (i.path.clone(), i.is_dir, i.missing))
            .collect()
    })
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shelf_collects_items_and_copies_or_moves_them(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\one", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\two", vec![dir("sub"), file("c.txt", 1)]);
    fs.insert_dir(r"C:\two\sub", vec![]);
    fs.insert_dir(r"C:\dest", vec![]);
    let shell = Arc::new(FakeShell::default());
    // A move takes the items away from their folders.
    let moved_fs = Arc::clone(&fs);
    *shell.on_op.lock() = Some(Box::new(move |op| {
        if let FileOp::Move { sources, .. } = op {
            for p in sources {
                moved_fs.remove(
                    p.parent().unwrap(),
                    p.file_name().unwrap().to_str().unwrap(),
                );
            }
        }
    }));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\one");
    wait_until(cx, &view, "load", loaded(r"C:\one"));

    // Ctrl+Shift+A adds the selection; adding again says it's already there.
    cx.simulate_keystrokes("down ctrl-shift-a");
    assert_eq!(
        shelf_paths(cx),
        [(PathBuf::from(r"C:\one\a.txt"), false, false)]
    );
    assert_eq!(
        view.update(cx, |v, _| v.notice.text.clone()),
        Some(tn!("shelf.added", 1).into_owned())
    );
    cx.simulate_keystrokes("ctrl-shift-a");
    assert_eq!(
        view.update(cx, |v, _| v.notice.text.clone()),
        Some(tn!("shelf.already", 1).into_owned())
    );

    // Items from another folder join, folders included.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\two"), NavKind::New, cx);
    });
    wait_until(cx, &view, "two", loaded(r"C:\two"));
    cx.simulate_keystrokes("ctrl-a ctrl-shift-a");
    assert_eq!(
        shelf_paths(cx),
        [
            (PathBuf::from(r"C:\one\a.txt"), false, false),
            (PathBuf::from(r"C:\two\sub"), true, false),
            (PathBuf::from(r"C:\two\c.txt"), false, false),
        ]
    );

    // "Copy here" copies them all into the current folder and keeps them on the shelf.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\dest"), NavKind::New, cx);
    });
    wait_until(cx, &view, "dest", loaded(r"C:\dest"));
    view.update(cx, |v, cx| whole_shelf_to_here(v, false, cx));
    wait_shell("copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Copy {
            sources: vec![
                PathBuf::from(r"C:\one\a.txt"),
                PathBuf::from(r"C:\two\sub"),
                PathBuf::from(r"C:\two\c.txt"),
            ],
            dest: PathBuf::from(r"C:\dest"),
        }
    );
    cx.run_until_parked();
    assert_eq!(shelf_paths(cx).len(), 3);

    // Dragging a shelf item out copies even on the same drive; Shift would move.
    let dragged = crate::explorer::DraggedFiles::from_shelf(
        view.downgrade(),
        ShelfDrag {
            paths: Arc::new(vec![PathBuf::from(r"C:\one\a.txt")]),
            kind: FileKind::Text,
        },
    );
    cx.update(|window, cx| {
        crate::explorer::drop_for_test(
            &dragged,
            Target::Folder(Role::ListRow),
            Some(PathBuf::from(r"C:\two\sub")),
            window,
            cx,
        );
    });
    wait_shell("drag copy", || shell.ops().len() == 2);
    assert_eq!(
        shell.ops()[1],
        FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\one\a.txt")],
            dest: PathBuf::from(r"C:\two\sub"),
        }
    );

    // "Move here" moves them; once they're gone from their folders they leave the shelf.
    view.update(cx, |v, cx| whole_shelf_to_here(v, true, cx));
    wait_shell("move", || shell.ops().len() == 3);
    assert!(matches!(shell.ops()[2], FileOp::Move { .. }));
    wait(cx, "moved items still on the shelf", |cx| {
        shelf_paths(cx).is_empty()
    });
}

/// #2203: the shelf's buttons as commands, for the keyboard: "Show shelf" opens it with the
/// keyboard on its first item (over the content while the sidebar is collapsed), and copying and clearing say what they did, on a page too.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_shelf_works_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::workspace::{ClearShelf, OpenSettings, ShelfCopyHere, ShowShelf};
    let focused = |cx: &mut VisualTestContext| {
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        let screen = super::screen::Screen::read(cx);
        screen.focused().map(|n| n.label().to_owned())
    };
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\one", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\dest", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\one");
    super::screen::connect(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\one"));
    let notice = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.notice.text.clone());

    // Nothing on it: said, not silent.
    cx.dispatch_action(ShelfCopyHere);
    cx.run_until_parked();
    assert_eq!(notice(cx), Some(t!("shelf.nothing_held").into_owned()));

    cx.simulate_keystrokes("ctrl-a ctrl-shift-a");
    for collapsed in [false, true] {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(move |st| st.sidebar_collapsed = collapsed, cx);
            });
        });
        cx.run_until_parked();
        cx.dispatch_action(ShowShelf);
        let item = focused(cx).expect("an item");
        assert!(item.starts_with("a.txt"), "{item}");
        // Enter opens it, and Escape gives the keyboard back to the list.
        shell.opened.lock().clear();
        cx.simulate_keystrokes("down enter");
        wait_shell_in(cx, "opened", || !shell.opened.lock().is_empty());
        assert_eq!(*shell.opened.lock(), [PathBuf::from(r"C:\one\b.txt")]);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("shelf-row").is_none(),
            collapsed,
            "the sidebar opened for the keyboard goes with it"
        );
    }

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\dest"), NavKind::New, cx);
    });
    wait_until(cx, &view, "dest", loaded(r"C:\dest"));
    cx.dispatch_action(ShelfCopyHere);
    wait_shell("copy", || shell.ops().len() == 1);
    wait_until(cx, &view, "copied", |v| v.running.count() == 0);
    // However short, that it is done is said, and of what (the fake shell counts no items).
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let screen = super::screen::Screen::read(cx);
    let said = screen.labels("Status");
    let done = t!("ops.state_done_other", count = 0, time = "").into_owned();
    let done = done.trim_end_matches([' ', '·']);
    assert!(
        said.iter().any(|s| s.contains("a.txt") && s.contains(done)),
        "{said:?}"
    );

    // On a page there is no folder to copy into, and no notice to say it in.
    cx.dispatch_action(OpenSettings);
    cx.run_until_parked();
    cx.dispatch_action(ShelfCopyHere);
    cx.run_until_parked();
    let screen = super::screen::Screen::read(cx);
    let no_folder = t!("shelf.no_folder").into_owned();
    assert!(
        screen.with_role("Status").any(|n| n.label() == no_folder),
        "said on the page"
    );
    assert_eq!(shell.ops().len(), 1);
    cx.dispatch_action(ClearShelf);
    cx.run_until_parked();
    assert!(shelf_paths(cx).is_empty());
}

/// Items that disappear stay on the shelf, marked missing, and aren't copied.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn missing_shelf_items_are_marked_and_skipped(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\one", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\dest", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\one");
    wait_until(cx, &view, "load", loaded(r"C:\one"));
    cx.simulate_keystrokes("ctrl-a ctrl-shift-a");
    assert_eq!(shelf_paths(cx).len(), 2);
    fs.remove(Path::new(r"C:\one"), "b.txt");
    view.update(cx, |v, cx| {
        let fs: Arc<dyn arke_core::Fs> = Arc::clone(&v.services.fs);
        ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
    });
    wait(cx, "not marked missing", |cx| {
        shelf_paths(cx).iter().any(|(_, _, missing)| *missing)
    });
    assert_eq!(
        shelf_paths(cx),
        [
            (PathBuf::from(r"C:\one\a.txt"), false, false),
            (PathBuf::from(r"C:\one\b.txt"), false, true),
        ]
    );
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\dest"), NavKind::New, cx);
    });
    wait_until(cx, &view, "dest", loaded(r"C:\dest"));
    view.update(cx, |v, cx| whole_shelf_to_here(v, false, cx));
    wait_shell("copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\one\a.txt")],
            dest: PathBuf::from(r"C:\dest"),
        }
    );
}

/// Dragging the preview pane's left edge resizes it (and its PDF page) and saves the width for
/// every window; double clicking the edge goes back to the automatic width.
#[gpui::test]
fn dragging_the_preview_edge_resizes_and_saves_it(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1500.), px(800.)));
    // Through settings, like the toolbar button: saving the width writes settings too, which
    // would turn a preview switched on only in the view back off.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.preview_pane = true, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    wait_page(cx, &view, 0);
    // The pane's width, checking it is on screen.
    let width = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        let (shown, width) = view.update(cx, |v, _| v.fit_for_test());
        assert!(shown, "the preview pane is shown");
        px(width)
    };
    let saved = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .preview_width
        })
    };
    // Automatic: 22 % of the window.
    assert_eq!(width(&view, cx), px(330.));
    let first = shell.pdf_renders.lock().last().map(|(_, _, size)| *size);

    // The edge is where the list ends. Grab it 3 px in and drag 100 px to the left.
    let edge = view.update(cx, |v, _| v.list_bounds_for_test()).right();
    let y = px(400.);
    let grab = point(edge + px(3.), y);
    cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(grab.x - px(20.), y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(
        point(grab.x - px(100.), y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(width(&view, cx), px(430.), "the edge follows the cursor");
    assert_eq!(saved(cx), None, "saved on release, not on every move");
    cx.simulate_mouse_up(
        point(grab.x - px(100.), y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(saved(cx), Some(430));
    assert_eq!(crate::prefs::preview_width(), Some(px(430.)));
    // The PDF page is rendered again for the wider frame.
    wait_until(cx, &view, "pdf re-rendered", |_| {
        shell.pdf_renders.lock().last().map(|(_, _, size)| *size) != first
    });
    let wider = shell.pdf_renders.lock().last().map(|(_, _, size)| size.0);
    assert!(wider > first.map(|size| size.0), "{first:?} → {wider:?}");

    // Way past what the list can give: the list keeps its minimum (its columns scroll).
    let edge = view.update(cx, |v, _| v.list_bounds_for_test()).right();
    let grab = point(edge + px(3.), y);
    cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(grab.x - px(20.), y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(point(px(10.), y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point(px(10.), y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let room = view.update(cx, |v, _| v.preview_room_for_test());
    assert_eq!(width(&view, cx), px(room));
    assert!(room > 400., "{room}");
    let (list, bare) = view.update(cx, |v, _| {
        (v.list_bounds_for_test().size.width, v.bare_list_width())
    });
    assert!(list >= bare - px(1.), "{list:?} keeps {bare:?}");

    // Double click on the edge: automatic again.
    let edge = view.update(cx, |v, _| v.list_bounds_for_test()).right();
    let at = point(edge + px(3.), y);
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
        });
    }
    cx.run_until_parked();
    assert_eq!(saved(cx), None);
    assert_eq!(width(&view, cx), px(330.));
}

/// Slide on screen and slide count in Quick Look.
fn slide(v: &Explorer, cx: &App) -> Option<(usize, usize)> {
    match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Slides(view)) => Some((view.page, view.deck.slides.len())),
        _ => None,
    }
}

/// In a view whose items sit side by side, Left and Right in Quick Look go to the next file also
/// from a presentation; Page Up and Page Down turn its slides there, as they do in Details (#2416).
#[gpui::test]
fn arrows_leave_a_presentation_where_items_are_side_by_side(cx: &mut TestAppContext) {
    use crate::explorer::ViewMode;
    use arke_core::office::fixtures;
    let fs = FakeFs::new();
    let deck = fixtures::pptx(&[("One", &["a"]), ("Two", &[]), ("Three", &["b"])], None);
    let names = ["a.txt", "b.pptx", "c.txt"];
    let size = deck.len() as u64;
    fs.insert_dir(
        r"C:\o",
        vec![file(names[0], 1), file(names[1], size), file(names[2], 1)],
    );
    for (name, bytes) in names.into_iter().zip([b"a".to_vec(), deck, b"c".to_vec()]) {
        fs.set_content(Path::new(r"C:\o").join(name), bytes);
    }
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\o");
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    for mode in [ViewMode::Icons, ViewMode::Photos, ViewMode::List] {
        view.update(cx, |v, cx| {
            v.pick_view_mode(mode, cx);
            v.select_index(1, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        wait_until_app(cx, &view, "slides", |v, cx| slide(v, cx) == Some((0, 3)));
        cx.simulate_keystrokes("pagedown");
        wait_until_app(cx, &view, "slide 2", |v, cx| slide(v, cx) == Some((1, 3)));
        cx.simulate_keystrokes("pageup");
        wait_until_app(cx, &view, "slide 1", |v, cx| slide(v, cx) == Some((0, 3)));
        assert_eq!(view.update(cx, |v, _| selected_names(v)), [names[1]]);
        cx.simulate_keystrokes("right");
        assert_eq!(
            view.update(cx, |v, _| selected_names(v)),
            [names[2]],
            "{mode:?}"
        );
        cx.simulate_keystrokes("left left");
        assert_eq!(
            view.update(cx, |v, _| selected_names(v)),
            [names[0]],
            "{mode:?}: past the presentation"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

/// However long a language's words for Quick Look's keys, where the file is in the folder and the
/// buttons beside it stay on the narrowest card that shows them.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn key_hints_leave_room_for_the_position(cx: &mut TestAppContext) {
    use arke_core::office::fixtures;
    use gpui::px;
    let fs = FakeFs::new();
    let deck = fixtures::pptx(&[("One", &["a"]), ("Two", &[])], None);
    fs.insert_dir(
        r"C:\o",
        vec![file("b.pptx", deck.len() as u64), file("c.txt", 1)],
    );
    fs.set_content(r"C:\o\b.pptx", deck);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\o");
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(px(730.), px(600.)));
    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.simulate_keystrokes("space");
    wait_until_app(cx, &view, "slides", |v, cx| slide(v, cx) == Some((0, 2)));
    let mut at = None;
    for locale in arke_lang::codes() {
        rust_i18n::set_locale(locale);
        view.update(cx, |_, cx| cx.notify());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let hints = cx.debug_bounds("ql-hints").expect("the hints");
        let next = cx.debug_bounds("ql-next-item").expect("the button");
        assert!(hints.size.width > px(0.), "{locale}");
        // The longer words of one language would push it out from where it is in another.
        if let Some(before) = at.replace(next.right()) {
            assert_eq!(next.right(), before, "{locale}");
        }
    }
}

/// Office files are parsed off the UI thread: slides turn with the page keys, workbooks switch
/// sheets, documents show their blocks, and protected or old binary files don't pretend.
#[gpui::test]
fn quick_look_previews_office_files(cx: &mut TestAppContext) {
    use arke_core::office::fixtures;
    let fs = FakeFs::new();
    let deck = fixtures::pptx(&[("One", &["a"]), ("Two", &[]), ("Three", &["b"])], None);
    let book = fixtures::xlsx(
        &[
            ("Data", r#"<row r="1"><c r="A1"><v>1</v></c></row>"#),
            ("More", r#"<row r="2"><c r="B2"><v>2</v></c></row>"#),
        ],
        &[],
        "",
    );
    let doc = fixtures::docx(
        r#"<w:p><w:pPr><w:pStyle w:val="h1"/></w:pPr><w:r><w:t>Hi</w:t></w:r></w:p>"#,
    );
    let mut locked = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    locked.resize(1024, 0);
    let files = [
        ("a.pptx", deck),
        ("b.xlsx", book),
        ("c.docx", doc),
        ("d.docx", locked),
        ("e.doc", b"old".to_vec()),
    ];
    fs.insert_dir(
        r"C:\o",
        files
            .iter()
            .map(|(name, bytes)| file(name, bytes.len() as u64))
            .collect(),
    );
    for (name, bytes) in files {
        fs.set_content(Path::new(r"C:\o").join(name), bytes);
    }
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\o");
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "slides", |v, cx| slide(v, cx) == Some((0, 3)));
    cx.simulate_keystrokes("right");
    wait_until_app(cx, &view, "slide 2", |v, cx| slide(v, cx) == Some((1, 3)));
    cx.simulate_keystrokes("end");
    wait_until_app(cx, &view, "last slide", |v, cx| {
        slide(v, cx) == Some((2, 3))
    });
    cx.simulate_keystrokes("right home");
    wait_until_app(cx, &view, "first slide", |v, cx| {
        slide(v, cx) == Some((0, 3))
    });
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.pptx"]);

    cx.simulate_keystrokes("down");
    let sheet = |v: &Explorer, cx: &App| match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Workbook(w)) => Some((w.book.index, w.book.sheet.rows.len())),
        _ => None,
    };
    wait_until_app(cx, &view, "first sheet", |v, cx| {
        sheet(v, cx) == Some((0, 1))
    });
    let preview = view.read_with(cx, |v, _| v.preview.clone());
    preview.update(cx, |p, cx| p.select_sheet(1, cx));
    wait_until_app(cx, &view, "second sheet", |v, cx| {
        sheet(v, cx) == Some((1, 2))
    });

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "document", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Document(doc)) if matches!(
                doc.blocks.first(),
                Some(arke_core::office::Block::Heading { level: 1, .. })
            )
        )
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "protected", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Unreadable(reason)) if reason.contains("password")
        )
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "old binary format", |v, cx| {
        matches!(
            v.preview
                .read(cx)
                .shown()
                .map(|p| (p.entry.name.as_ref(), &p.body)),
            Some(("e.doc", PreviewBody::Nothing))
        )
    });
}

/// The preview pane scrolls through every page of a PDF, not just the first: pages render as
/// they come near the view, at the pane's width, and the ones scrolled away are freed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_pane_scrolls_through_every_pdf_page(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    show_preview_pane(cx);
    cx.simulate_keystrokes("down");
    wait_page(cx, &view, 0);
    // The first page and the one after it, for the slot the pane draws them in.
    wait_until_app(cx, &view, "first pages", |v, cx| {
        v.preview
            .read(cx)
            .pane_pdf_pages_for_test()
            .is_some_and(|p| p.contains(&0) && p.contains(&1))
    });
    let pane_w = shell.pdf_renders.lock()[0].2.0;
    let list = cx
        .debug_bounds("pane-pdf-pages")
        .expect("the page list is drawn");
    let wheel = |cx: &mut VisualTestContext, dy: f32| {
        cx.simulate_event(ScrollEvent {
            position: list.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
    };

    // Down to the end: the last page renders, the first ones are freed.
    wheel(cx, -5000.);
    wait_until_app(cx, &view, "last page", |v, cx| {
        v.preview
            .read(cx)
            .pane_pdf_pages_for_test()
            .is_some_and(|p| p.contains(&4) && p.iter().all(|&page| page >= 2))
    });
    assert!(cx.debug_bounds("pane-pdf-page-5").is_some());
    assert!(cx.debug_bounds("pane-pdf-page-1").is_none());
    let renders = shell.pdf_renders.lock().clone();
    assert!(
        renders.iter().any(|(path, page, (w, _))| {
            path == Path::new(r"C:\p\a.pdf") && *page == 4 && *w == pane_w
        }),
        "{renders:?}"
    );
    // Quick Look's page stays where it was.
    assert_eq!(view.update(cx, |v, cx| pdf_page(v, cx)), Some((0, 5)));

    // Back to the top: the first page again, the last ones freed.
    wheel(cx, 5000.);
    wait_until_app(cx, &view, "first page again", |v, cx| {
        v.preview
            .read(cx)
            .pane_pdf_pages_for_test()
            .is_some_and(|p| p.contains(&0) && p.iter().all(|&page| page <= 2))
    });
    assert!(cx.debug_bounds("pane-pdf-page-1").is_some());
}

/// A presentation in the preview pane lists every slide: the embedded thumbnail as the first, the
/// others as their text.
#[gpui::test]
fn the_pane_lists_every_slide(cx: &mut TestAppContext) {
    use arke_core::office::fixtures;
    let thumb = png_bytes(32, 18);
    let decks = [
        (
            "a.pptx",
            fixtures::pptx(
                &[("One", &["a"]), ("Two", &["b"]), ("Three", &["c"])],
                Some(&thumb),
            ),
        ),
        (
            "b.pptx",
            fixtures::pptx(&[("Uno", &[]), ("Dos", &["x"])], None),
        ),
    ];
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\o",
        decks
            .iter()
            .map(|(name, bytes)| file(name, bytes.len() as u64))
            .collect(),
    );
    for (name, bytes) in decks {
        fs.set_content(Path::new(r"C:\o").join(name), bytes);
    }
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\o");
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    show_preview_pane(cx);
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "slides", |v, cx| slide(v, cx) == Some((0, 3)));
    cx.run_until_parked();
    for selector in ["pane-slide-1", "pane-slide-2", "pane-slide-3"] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector} is drawn");
    }
    // The thumbnail stands for the first slide; the second is a card under it.
    let first = cx.debug_bounds("pane-slide-1").expect("drawn");
    let second = cx.debug_bounds("pane-slide-2").expect("drawn");
    assert!(second.top() >= first.bottom());
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Slides(s)) if s.has_thumb()
    )));

    // Without a thumbnail every slide is a card.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "second deck", |v, cx| {
        slide(v, cx) == Some((0, 2))
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("pane-slide-2").is_some());
    assert!(cx.debug_bounds("pane-slide-3").is_none());
}

/// The pane's scroll position (x, y) and how far it can scroll (x, y).
fn pane_scroll(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> ((f32, f32), (f32, f32)) {
    view.update(cx, |v, cx| {
        let (at, max) = (
            v.preview.read(cx).previewer.scroll.offset(),
            v.preview.read(cx).previewer.scroll.max_offset(),
        );
        (
            (at.x.as_f32(), at.y.as_f32()),
            (max.x.as_f32(), max.y.as_f32()),
        )
    })
}

/// A sheet of `rows` rows and `cols` numeric columns, as `<sheetData>` content.
fn wide_sheet(rows: u32, cols: u32) -> String {
    use std::fmt::Write as _;
    let mut data = String::new();
    for r in 1..=rows {
        let _ = write!(data, r#"<row r="{r}">"#);
        for c in 0..cols {
            let name = arke_core::office::column_name(c);
            let _ = write!(data, r#"<c r="{name}{r}"><v>{}</v></c>"#, r * 1000 + c);
        }
        data.push_str("</row>");
    }
    data
}

/// Shift+wheel (what Windows sends as a horizontal wheel) over `at`.
fn shift_wheel(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, dx: f32) {
    use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, px};
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(dx), px(0.))),
        modifiers: Modifiers::shift(),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
}

fn plain_wheel(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, dy: f32) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
}

/// A spreadsheet wider than the pane scrolls sideways with Shift+wheel and a sideways swipe,
/// the plain wheel still scrolls it up and down, and its bottom scrollbar can be dragged.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_wide_spreadsheet_scrolls_sideways_in_the_pane(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    let book = arke_core::office::fixtures::xlsx(&[("Data", &wide_sheet(80, 30))], &[], "");
    fs.insert_dir(r"C:\w", vec![file("wide.xlsx", book.len() as u64)]);
    fs.set_content(Path::new(r"C:\w\wide.xlsx"), book);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    show_preview_pane(cx);
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "sheet", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Workbook(_))
        )
    });
    cx.run_until_parked();
    let sheet = cx.debug_bounds("preview-sheet").expect("the grid is drawn");
    let at = sheet.center();
    let (start, max) = pane_scroll(cx, &view);
    assert_eq!(start, (0., 0.));
    assert!(
        max.0 > 0. && max.1 > 0.,
        "wider and taller than the pane: {max:?}"
    );

    // The plain wheel goes down, not sideways.
    plain_wheel(cx, at, -100.);
    let (now, _) = pane_scroll(cx, &view);
    assert!(now.1 < 0. && now.0 == 0., "{now:?}");
    // Shift+wheel goes along, not down.
    let down = now.1;
    shift_wheel(cx, at, -100.);
    let (now, _) = pane_scroll(cx, &view);
    assert!(now.0 < 0. && (now.1 - down).abs() < 0.5, "{now:?}");
    // A touchpad's sideways swipe (no modifier) does the same, and swiping back returns.
    let along = now.0;
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(-60.), px(0.))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    let (now, _) = pane_scroll(cx, &view);
    assert!(now.0 < along && (now.1 - down).abs() < 0.5, "{now:?}");
    shift_wheel(cx, at, 5000.);
    assert_eq!(pane_scroll(cx, &view).0.0, 0.);

    // Dragging the thumb of the bottom bar moves the columns.
    let grab = point(sheet.left() + px(20.), sheet.bottom() - px(4.));
    cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        grab + point(px(60.), px(0.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(
        grab + point(px(60.), px(0.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    let (now, _) = pane_scroll(cx, &view);
    assert!(
        now.0 < -50.,
        "the thumb dragged right scrolls the columns: {now:?}"
    );
}

/// #2534: turning the wheel past the end of a spreadsheet leaves the row numbers beside their rows
/// and the column letters over their columns.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_spreadsheets_numbers_stay_with_their_rows_at_the_end(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let book = arke_core::office::fixtures::xlsx(&[("Data", &wide_sheet(80, 30))], &[], "");
    fs.insert_dir(r"C:\w", vec![file("wide.xlsx", book.len() as u64)]);
    fs.set_content(Path::new(r"C:\w\wide.xlsx"), book);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    show_preview_pane(cx);
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "sheet", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Workbook(_))
        )
    });
    cx.run_until_parked();
    let sheet = cx.debug_bounds("preview-sheet").expect("the grid is drawn");
    // Close to the end first, then a turn that reaches past it.
    let (_, max) = pane_scroll(cx, &view);
    plain_wheel(cx, sheet.center(), 20. - max.1);
    plain_wheel(cx, sheet.center(), -100.);
    shift_wheel(cx, sheet.center(), 20. - max.0);
    shift_wheel(cx, sheet.center(), -100.);

    let row = cx.debug_bounds("sheet-row-80").expect("the last row");
    let number = cx.debug_bounds("sheet-number-80").expect("its number");
    assert!(
        (row.top() - number.top()).abs() < gpui::px(2.),
        "{number:?} beside {row:?}"
    );
    let letter = cx.debug_bounds("sheet-column-30").expect("its letter");
    assert!(
        (row.right() - letter.right()).abs() < gpui::px(2.),
        "{letter:?} over the end of {row:?}"
    );
}

/// CSV and TSV keep each row on one line and scroll sideways; other text still wraps.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_wide_csv_scrolls_sideways_while_code_still_wraps(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let row = (0..60)
        .map(|c| format!("column_{c}"))
        .collect::<Vec<_>>()
        .join(",");
    let body = vec![row; 100].join("\n");
    fs.insert_dir(
        r"C:\c",
        vec![
            file("a.csv", body.len() as u64),
            file("b.txt", body.len() as u64),
        ],
    );
    fs.set_content(Path::new(r"C:\c\a.csv"), body.clone().into_bytes());
    fs.set_content(Path::new(r"C:\c\b.txt"), body.into_bytes());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\c");
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    show_preview_pane(cx);
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "csv", |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| {
            p.entry.name.as_ref() == "a.csv" && matches!(p.body, PreviewBody::Text { .. })
        })
    });
    cx.run_until_parked();
    let at = cx
        .debug_bounds("preview-text")
        .expect("text is drawn")
        .center();
    let (_, max) = pane_scroll(cx, &view);
    assert!(max.0 > 0. && max.1 > 0., "{max:?}");
    plain_wheel(cx, at, -100.);
    let (now, _) = pane_scroll(cx, &view);
    assert!(now.1 < 0. && now.0 == 0., "{now:?}");
    shift_wheel(cx, at, -100.);
    let (now, _) = pane_scroll(cx, &view);
    assert!(now.0 < 0., "{now:?}");

    // The same lines in a .txt wrap: nothing to scroll sideways.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "txt", |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| {
            p.entry.name.as_ref() == "b.txt" && matches!(p.body, PreviewBody::Text { .. })
        })
    });
    cx.run_until_parked();
    let (_, max) = pane_scroll(cx, &view);
    assert_eq!(max.0, 0., "{max:?}");
    assert!(max.1 > 0.);
}
