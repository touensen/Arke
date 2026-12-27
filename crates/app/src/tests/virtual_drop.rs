// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for virtual files dropped from other programs (#206): Outlook attachments,
//! browser images, files in zip folders.

use super::*;
use crate::platform::windows::inject_drop as inject;
use crate::platform::windows::virtual_drop::tests::{FakeItem, FakeSource, pattern};
use crate::shell::Undo;
use gpui::{ExternalPaths, FileDropEvent, point, px};

/// A moved item's name and its (first) file's bytes.
type Moved = (String, Vec<u8>);

/// Drops `data` on the list's empty space, as the platform does for virtual files.
fn drop_virtual(
    cx: &mut VisualTestContext,
    view: &Entity<Explorer>,
    data: ::windows::Win32::System::Com::IDataObject,
) {
    inject(data);
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let at = point(bounds.left() + px(200.), bounds.top() + row * 6.);
    let marker = vec![PathBuf::from(gpui_windows::VIRTUAL_DROP_ROOT)];
    cx.simulate_event(FileDropEvent::Entered {
        position: at,
        paths: ExternalPaths(marker.into()),
    });
    cx.simulate_event(FileDropEvent::Submit { position: at });
}

/// Dropped virtual files are written to a folder of Arke's own, then moved into the folder
/// they were dropped on (so conflicts ask like any copy); undo removes them like a copy.
#[gpui::test]
fn virtual_files_dropped_on_a_folder_land_there(cx: &mut TestAppContext) {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    // What the move found where the drop was held.
    let moved: Arc<Mutex<Vec<Moved>>> = Arc::default();
    {
        let moved = Arc::clone(&moved);
        *shell.on_op.lock() = Some(Box::new(move |op| {
            if let FileOp::Move { sources, .. } = op {
                for source in sources {
                    let file = if source.is_dir() {
                        source.join("cat.jpg")
                    } else {
                        source.clone()
                    };
                    let name = source.file_name().unwrap().to_string_lossy().into_owned();
                    moved.lock().push((name, std::fs::read(file).unwrap()));
                }
            }
        }));
    }
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    let source = FakeSource::new(vec![
        FakeItem::memory("report.txt", b"hello"),
        FakeItem::folder("photos"),
        FakeItem::stream("photos\\cat.jpg", 2000),
    ]);
    drop_virtual(cx, &view, source.data());
    wait_until(cx, &view, "drop done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });

    let ops = shell.ops();
    let [FileOp::Move { sources, dest }] = ops.as_slice() else {
        panic!("one move expected: {:?}", shell.ops());
    };
    assert_eq!(dest, Path::new(r"C:\a"));
    let names: Vec<_> = sources
        .iter()
        .map(|s| s.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["report.txt", "photos"]);
    let held = sources[0].parent().unwrap();
    assert!(
        held.starts_with(std::env::temp_dir().join("Arke drops")),
        "{held:?}"
    );
    assert_eq!(
        *moved.lock(),
        [
            ("report.txt".to_owned(), b"hello".to_vec()),
            ("photos".to_owned(), (0..2000).map(pattern).collect()),
        ]
    );
    assert!(!held.exists(), "the folder holding the drop is removed");
    let (verb, undo) = cx.update(|_, cx| {
        let last = crate::explorer::UndoHistory::last(cx).unwrap();
        (last.verb, last.undo.clone())
    });
    assert_eq!(verb, "op.copy");
    assert_eq!(
        undo,
        Undo::Remove(vec![
            PathBuf::from(r"C:\a\report.txt"),
            PathBuf::from(r"C:\a\photos"),
        ])
    );
    view.update(cx, |v, _| assert_eq!(v.error, None));
}

/// Files an archive manager only extracts as they are dropped (#2596): it is asked for them on
/// another thread, they are held before the drop returns, and they land in the folder they were
/// dropped on. One that doesn't answer other threads is asked on this one.
#[gpui::test]
fn files_made_on_the_drop_are_asked_for_aside(cx: &mut TestAppContext) {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let (base, _guard) = crate::platform::windows::virtual_drop::tests::scratch("late");
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    for (count, bound) in [(1, false), (2, true)] {
        let made = base.join(format!("made-{count}.txt"));
        std::fs::write(&made, b"hello").unwrap();
        let source = FakeSource::denying(made);
        let source = if bound { source.bound_here() } else { source };
        inject(source.data());
        let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
        let at = point(bounds.left() + px(200.), bounds.top() + row * 6.);
        cx.simulate_event(FileDropEvent::Entered {
            position: at,
            paths: ExternalPaths(vec![base.join("not there yet")].into()),
        });
        cx.simulate_event(FileDropEvent::Submit { position: at });
        wait_until(cx, &view, "drop done", |v| {
            v.running.count() == 0 && shell.ops().len() == count
        });
        let ops = shell.ops();
        let Some(FileOp::Move { sources, dest }) = ops.last() else {
            panic!("a move expected: {ops:?}");
        };
        assert_eq!(dest, Path::new(r"C:\a"));
        let [held] = sources.as_slice() else {
            panic!("one file expected: {sources:?}");
        };
        assert!(held.ends_with(format!("made-{count}.txt")), "{held:?}");
        assert!(
            held.starts_with(std::env::temp_dir().join("Arke drops")),
            "{held:?}"
        );
        view.update(cx, |v, _| assert_eq!(v.error, None));
    }
}

/// Virtual files dropped on a folder's row (out of a zip folder onto a folder beside it) land
/// in that folder, as files on disk do, not in the folder shown.
#[gpui::test]
fn virtual_files_dropped_on_a_folder_row_land_in_it(cx: &mut TestAppContext) {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("sub")]);
    fs.insert_dir(r"C:\a\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    let source = FakeSource::new(vec![FakeItem::memory("report.txt", b"hello")]);
    inject(source.data());
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // The first row, `sub`.
    let at = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    let marker = vec![PathBuf::from(gpui_windows::VIRTUAL_DROP_ROOT)];
    cx.simulate_event(FileDropEvent::Entered {
        position: at,
        paths: ExternalPaths(marker.into()),
    });
    cx.simulate_event(FileDropEvent::Pending { position: at });
    cx.simulate_event(FileDropEvent::Submit { position: at });
    wait_until(cx, &view, "drop done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    let ops = shell.ops();
    let [FileOp::Move { dest, .. }] = ops.as_slice() else {
        panic!("one move expected: {ops:?}");
    };
    assert_eq!(dest, Path::new(r"C:\a\sub"));
}

/// Virtual files dropped on a shortcut to a folder land in that folder (#1786), also before the
/// shortcut is read: their program hands them over only while the drop is handled, so they are
/// taken then, and written once the folder is known.
#[gpui::test]
fn virtual_files_dropped_on_an_unread_shortcut_land_in_its_folder(cx: &mut TestAppContext) {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("go.lnk", 1)]);
    fs.insert_dir(r"C:\target", vec![]);
    let shell = Arc::new(FakeShell::default());
    shell.shortcuts.lock().push((
        PathBuf::from(r"C:\a\go.lnk"),
        PathBuf::from(r"C:\target"),
        true,
    ));
    let (release, gate) = flume::bounded::<()>(1);
    *shell.shortcut_gate.lock() = Some(gate);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    let source = FakeSource::new(vec![FakeItem::memory("report.txt", b"hello")]);
    inject(source.data());
    let at = cx.debug_bounds("row-0").expect("the shortcut").center();
    let marker = vec![PathBuf::from(gpui_windows::VIRTUAL_DROP_ROOT)];
    cx.simulate_event(FileDropEvent::Entered {
        position: at,
        paths: ExternalPaths(marker.into()),
    });
    cx.simulate_event(FileDropEvent::Pending { position: at });
    cx.simulate_event(FileDropEvent::Submit { position: at });
    assert!(
        crate::platform::sys::take_virtual_drop().is_none(),
        "taken while the drop was handled"
    );
    assert!(shell.ops().is_empty(), "not known where to yet");
    drop(release);
    wait_until(cx, &view, "drop done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    let ops = shell.ops();
    let [FileOp::Move { dest, .. }] = ops.as_slice() else {
        panic!("one move expected: {ops:?}");
    };
    assert_eq!(dest, Path::new(r"C:\target"));
    view.update(cx, |v, _| assert_eq!(v.error, None));
}

/// The same drop right after a key was pressed (a folder just named with New folder and Enter):
/// a drag from another program sends no mouse moves of the window's own, and the window took
/// the last input to still be the keyboard, under which nothing counts as hovered, so the drop
/// landed nowhere until the mouse was used in the window.
#[gpui::test]
fn virtual_files_dropped_right_after_typing_land_in_the_folder(cx: &mut TestAppContext) {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("sub")]);
    fs.insert_dir(r"C:\a\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    let source = FakeSource::new(vec![FakeItem::memory("report.txt", b"hello")]);
    inject(source.data());
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let at = point(bounds.left() + px(60.), bounds.top() + row * 0.5);
    let marker = vec![PathBuf::from(gpui_windows::VIRTUAL_DROP_ROOT)];
    cx.simulate_event(FileDropEvent::Entered {
        position: at,
        paths: ExternalPaths(marker.into()),
    });
    cx.simulate_event(FileDropEvent::Pending { position: at });
    cx.simulate_event(FileDropEvent::Submit { position: at });
    wait_until(cx, &view, "drop done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    let ops = shell.ops();
    let [FileOp::Move { dest, .. }] = ops.as_slice() else {
        panic!("one move expected: {ops:?}");
    };
    assert_eq!(dest, Path::new(r"C:\a\sub"));
}

/// One file dropped is one item done, though it is written to Arke's folder first and then
/// moved, and the move counts it too (#456).
#[gpui::test]
fn one_virtual_file_dropped_is_one_item_done(cx: &mut TestAppContext) {
    use crate::op_center::{JobState, OpCenter};
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    shell.counts_done.store(true, Ordering::Relaxed);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    let source = FakeSource::new(vec![FakeItem::stream("big.iso", 3000)]);
    drop_virtual(cx, &view, source.data());
    wait_until(cx, &view, "drop done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    let (finished, done) = cx.update(|_, cx| {
        let job = OpCenter::jobs(cx)
            .iter()
            .rfind(|job| job.verb == "op.copy")
            .expect("the drop is listed as a copy");
        (matches!(job.state, JobState::Done { .. }), job.done_items())
    });
    assert!(finished);
    assert_eq!(done, 1);
}

/// A source that describes nothing it can hand over: said so, and nothing runs.
#[gpui::test]
fn a_virtual_drop_with_nothing_in_it_says_so(cx: &mut TestAppContext) {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    drop_virtual(cx, &view, FakeSource::new(Vec::new()).data());
    wait_until(cx, &view, "error", |v| v.error.is_some());
    view.update(cx, |v, _| {
        assert_eq!(v.error.as_deref(), Some(&*t!("ops.virtual_none")));
        assert_eq!(v.running.count(), 0);
    });
    assert!(shell.ops().is_empty());
}

/// Virtual files on the clipboard (a Remote Desktop copy, an Outlook attachment) paste like a
/// drop: written to a folder of Arke's own, moved into the current folder, listed as a copy (#221).
#[gpui::test]
fn virtual_files_on_the_clipboard_are_pasted(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    let moved: Arc<Mutex<Vec<Moved>>> = Arc::default();
    {
        let moved = Arc::clone(&moved);
        *shell.on_op.lock() = Some(Box::new(move |op| {
            if let FileOp::Move { sources, .. } = op {
                for source in sources {
                    let name = source.file_name().unwrap().to_string_lossy().into_owned();
                    moved.lock().push((name, std::fs::read(source).unwrap()));
                }
            }
        }));
    }
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    let source = FakeSource::new(vec![
        FakeItem::memory("report.txt", b"hello"),
        FakeItem::stream("big.bin", 3000),
    ]);
    let seen = source.seen();
    *shell.virtual_clipboard.lock() = Some(FakeClipboardData(source.data()));
    assert!(shell.clipboard_has_files(), "Paste is offered");
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "paste done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });

    let ops = shell.ops();
    let [FileOp::Move { sources, dest }] = ops.as_slice() else {
        panic!("one move expected: {:?}", shell.ops());
    };
    assert_eq!(dest, Path::new(r"C:\a"));
    assert_eq!(
        *moved.lock(),
        [
            ("report.txt".to_owned(), b"hello".to_vec()),
            ("big.bin".to_owned(), (0..3000).map(pattern).collect()),
        ]
    );
    assert!(!sources[0].parent().unwrap().exists());
    let (verb, undo) = cx.update(|_, cx| {
        let last = crate::explorer::UndoHistory::last(cx).unwrap();
        (last.verb, last.undo.clone())
    });
    assert_eq!(verb, "op.copy");
    assert_eq!(
        undo,
        Undo::Remove(vec![
            PathBuf::from(r"C:\a\report.txt"),
            PathBuf::from(r"C:\a\big.bin"),
        ])
    );
    view.update(cx, |v, _| assert_eq!(v.error, None));
    // #1705: the program that copied them is told they were copied once they landed, as File
    // Explorer tells it (`Performed DropEffect`, `Logical Performed DropEffect`).
    let copy = ::windows::Win32::System::Ole::DROPEFFECT_COPY.0;
    let told: Vec<u32> = seen.told.lock().iter().map(|(_, effect)| *effect).collect();
    assert_eq!(told, [copy, copy]);
}

/// #1705: files described without sizes, a copy cable's, are written into the folder pasted into
/// and nowhere before: the cable's program looks for where they are made, and brings the real
/// files there. With a name taken there, they go through a folder of Arke's own, and it asks.
#[gpui::test]
fn virtual_files_without_sizes_are_pasted_in_place(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().to_path_buf();
    let fs = FakeFs::new();
    fs.insert_dir(&dest, vec![]);
    let shell = Arc::new(FakeShell::default());
    let path = dest.to_string_lossy().into_owned();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &path);
    wait_until(cx, &view, "load", loaded(&path));
    cx.run_until_parked();

    let offer = || {
        let source = FakeSource::new(vec![
            FakeItem::folder("Temporary"),
            FakeItem::of_unknown_size(r"Temporary\mark", b"0123456789"),
        ]);
        *shell.virtual_clipboard.lock() = Some(FakeClipboardData(source.data()));
    };
    offer();
    cx.simulate_keystrokes("ctrl-v");
    let mark = dest.join("Temporary").join("mark");
    wait_until(cx, &view, "paste done", |v| {
        v.running.count() == 0 && mark.is_file()
    });
    assert_eq!(std::fs::read(&mark).unwrap(), b"0123456789");
    assert!(shell.ops().is_empty(), "nothing moved: {:?}", shell.ops());
    let undo =
        cx.update(|_, cx| crate::explorer::UndoHistory::last(cx).map(|last| last.undo.clone()));
    assert_eq!(undo, Some(Undo::Remove(vec![dest.join("Temporary")])));

    // Taken now: moved in like any other virtual files.
    offer();
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "moved in", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    assert!(matches!(shell.ops().as_slice(), [FileOp::Move { .. }]));
}

/// Files listed on disk (`CF_HDROP`) paste the way they always did, even when virtual files
/// are offered too.
#[gpui::test]
fn files_on_disk_are_pasted_before_virtual_ones(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    fs.insert_dir(
        r"C:\other",
        vec![Entry::new("x.txt", EntryKind::File, 1, None, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\other\x.txt")],
            cut: false,
        },
        1,
    ));
    *shell.virtual_clipboard.lock() = Some(FakeClipboardData(
        FakeSource::new(vec![FakeItem::memory("v.txt", b"v")]).data(),
    ));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "paste done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\other\x.txt")],
            dest: PathBuf::from(r"C:\a"),
        }]
    );
}

/// Virtual files that can't be read say why, not that the clipboard has no files.
#[gpui::test]
fn virtual_files_on_the_clipboard_that_cant_be_read_show_the_error(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    *shell.virtual_clipboard.lock() = Some(FakeClipboardData(FakeSource::new(Vec::new()).data()));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "error", |v| v.error.is_some());
    view.update(cx, |v, _| {
        let error = v.error.as_deref().unwrap();
        assert!(error.contains(&*t!("ops.virtual_none")), "{error}");
        assert!(!error.contains(&*t!("clip.empty")), "{error}");
        assert_eq!(v.running.count(), 0);
    });
    assert!(shell.ops().is_empty());
}

/// Files on disk win when a source offers both; otherwise the drop stands for virtual files.
#[test]
fn files_on_disk_win_over_virtual_ones() {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let mut both = FakeSource::new(vec![FakeItem::memory("a.txt", b"a")]);
    both.on_disk = Some(PathBuf::from(r"C:\real\a.txt"));
    assert_eq!(
        gpui_windows::drop_paths(&both.data()),
        Some(vec![PathBuf::from(r"C:\real\a.txt")])
    );
    let only = FakeSource::new(vec![FakeItem::memory("a.txt", b"a")]).data();
    let paths = gpui_windows::drop_paths(&only).unwrap();
    assert!(crate::platform::sys::is_virtual_drop(&paths), "{paths:?}");
    assert!(!crate::platform::sys::is_virtual_drop(&[PathBuf::from(
        r"C:\real\a.txt"
    )]));
}

/// A file a web page drags out of a browser (a mail's attachment) lands as that file, downloaded
/// by the browser, not as a shortcut to its link: as in File Explorer.
#[gpui::test]
fn a_file_dragged_out_of_a_browser_lands_as_that_file(cx: &mut TestAppContext) {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let (downloads, _downloads) =
        crate::platform::windows::virtual_drop::tests::scratch("browser-download");
    let file = downloads.join("report.pdf");
    std::fs::write(&file, b"report").unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![]);
    let shell = Arc::new(FakeShell::default());
    let moved: Arc<Mutex<Vec<Moved>>> = Arc::default();
    {
        let moved = Arc::clone(&moved);
        *shell.on_op.lock() = Some(Box::new(move |op| {
            if let FileOp::Move { sources, .. } = op {
                for source in sources {
                    let name = source.file_name().unwrap().to_string_lossy().into_owned();
                    moved.lock().push((name, std::fs::read(source).unwrap()));
                }
            }
        }));
    }
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    cx.run_until_parked();

    let shortcut = FakeItem::memory(
        "report.pdf.url",
        b"[InternetShortcut]\r\nURL=https://mail.example/attachment/1\r\n",
    );
    let source = FakeSource::downloading(vec![shortcut], Some(file));
    drop_virtual(cx, &view, source.data());
    wait_until(cx, &view, "drop done", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    assert_eq!(
        *moved.lock(),
        [("report.pdf".to_owned(), b"report".to_vec())]
    );
    view.update(cx, |v, _| assert_eq!(v.error, None));
}

/// A drag that hands over its files only once the drop has returned (a browser downloading what
/// a web page dragged out, with no link to offer besides) is taken like virtual files, not
/// turned away.
#[test]
fn files_made_after_the_drop_are_taken_like_virtual_ones() {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let source = FakeSource::downloading(Vec::new(), Some(PathBuf::from(r"C:\t\report.pdf")));
    let paths = gpui_windows::drop_paths(&source.data());
    assert!(
        paths
            .as_deref()
            .is_some_and(crate::platform::sys::is_virtual_drop),
        "{paths:?}"
    );
}

/// A drag whose source lists files on disk and hands them over, but says it has none when only
/// asked (a file transfer program), drops those files (#699).
#[test]
fn files_a_source_denies_having_are_dropped() {
    let _com = crate::platform::windows::virtual_drop::ComThread::init();
    let held = PathBuf::from(r"C:\Temp\transfer-1");
    let source = FakeSource::denying(held.clone());
    assert_eq!(gpui_windows::drop_paths(&source.data()), Some(vec![held]));
}

/// Live:the data object File Explorer itself makes for items inside a zip folder (what a drag
/// out of a zip hands over), read on a single-threaded apartment like Arke's window thread,
/// which keeps handling messages while the worker reads through it; and the one a paste of them
/// reads, made again from their shell items (the clipboard's copy refuses their contents). Only
/// this test's own temp folder is touched.
///
/// Run with `cargo nextest run -p arke-app --run-ignored only -E 'test(zip_folder)'`.
#[test]
#[ignore = "uses File Explorer's zip folders"]
fn zip_folder_items_are_taken_like_a_drop() {
    use ::windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IDataObject,
    };
    use ::windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};
    use ::windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    use std::io::Write as _;

    let _ = env_logger::builder().is_test(true).try_init();
    // SAFETY: this test's thread becomes an STA, as a window thread is; undone at the end.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
    let (base, _guard) = crate::platform::windows::virtual_drop::tests::scratch("zip");
    let zip_path = base.join("album.zip");
    let photo: Vec<u8> = (0..3 * crate::platform::windows::virtual_drop::CHUNK as u64 + 7)
        .map(pattern)
        .collect();
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("readme.txt", opts).unwrap();
        zip.write_all(b"read me").unwrap();
        zip.start_file("2026/photo.bin", opts).unwrap();
        zip.write_all(&photo).unwrap();
        zip.finish().unwrap();
    }
    let data_of = |inner: &str| -> IDataObject {
        let path = zip_path.join(inner);
        let wide: Vec<u16> = arke_core::wide(&path);
        // SAFETY: a null-terminated parsing name.
        let item: IShellItem =
            unsafe { SHCreateItemFromParsingName(::windows::core::PCWSTR(wide.as_ptr()), None) }
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        // SAFETY: plain call on a live item; it binds to its data object.
        unsafe { item.BindToHandler(None, &BHID_DataObject) }.unwrap()
    };

    for (inner, expect) in [
        ("readme.txt", vec![("readme.txt", b"read me".to_vec())]),
        ("2026", vec![(r"2026\photo.bin", photo)]),
    ] {
        let dragged = data_of(inner);
        let paths = gpui_windows::drop_paths(&dragged);
        assert!(
            paths
                .as_deref()
                .is_some_and(crate::platform::sys::is_virtual_drop),
            "a zip item is handed over as a virtual file: {paths:?}"
        );
        // What a paste reads instead of the clipboard's copy of the data object: the one its
        // shell items give.
        let pasted = crate::platform::windows::virtual_drop::from_shell_items(&dragged)
            .expect("a zip item's shell items give a data object with virtual files");
        for (how, data) in [("drop", dragged), ("paste", pasted)] {
            let drop = crate::platform::VirtualDrop::take(&data).unwrap();
            log::info!("{inner} ({how}): read later: {}", drop.reads_later());
            let stage = base.join(format!("stage-{how}-{inner}"));
            std::fs::create_dir_all(&stage).unwrap();
            let progress = Arc::new(crate::shell::OpProgress::default());
            let worker = {
                let stage = stage.clone();
                let progress = Arc::clone(&progress);
                std::thread::spawn(move || {
                    let _com = crate::platform::windows::virtual_drop::ComThread::init();
                    drop.extract(&stage, &progress)
                })
            };
            // Keep handling messages, as Arke's window thread does, while the worker calls back
            // into this apartment.
            while !worker.is_finished() {
                let mut msg = MSG::default();
                // SAFETY: plain message pumping on this thread; msg is a valid out pointer.
                while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    // Only says whether a character message was posted; nothing to do either way.
                    // SAFETY: msg came from PeekMessageW.
                    let _ = unsafe { TranslateMessage(&raw const msg) };
                    // SAFETY: msg came from PeekMessageW.
                    unsafe { DispatchMessageW(&raw const msg) };
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let out = worker.join().unwrap();
            assert!(out.failed.is_none(), "{how}: {:?}", out.failed);
            assert!(!out.cancelled);
            for (rel, bytes) in &expect {
                assert_eq!(
                    std::fs::read(stage.join(rel)).unwrap(),
                    *bytes,
                    "{how}: {rel}"
                );
            }
        }
    }
    // SAFETY: pairs with CoInitializeEx above.
    unsafe { CoUninitialize() };
}
