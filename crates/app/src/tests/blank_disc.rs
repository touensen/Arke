// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for a blank optical disc (#470): opening its drive shows a note and a button for
//! File Explorer instead of an empty list, and other drives are left alone.

use super::*;

const HOME: &str = r"C:\bd";
const DISC: &str = r"E:\";
const OTHER: &str = r"D:\";

fn open_drive(cx: &mut VisualTestContext, view: &Entity<Explorer>, root: &str) {
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(root), NavKind::New, cx);
    });
    wait_until(cx, view, "drive opened", loaded(root));
}

/// Opens the disc drive from a folder; listing it fails at once.
fn open_unlisted(shell: &Arc<FakeShell>, cx: &mut TestAppContext) -> Entity<Explorer> {
    shell.broken_drives.lock().push((
        PathBuf::from(DISC),
        crate::shell::DriveFault::Unreadable("not ready".to_owned()),
    ));
    let fs = FakeFs::new();
    fs.insert_dir(Path::new(HOME), vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::clone(shell), HOME);
    wait_until(cx, &view, "load", loaded(HOME));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(DISC), NavKind::New, cx);
    });
    wait_until(cx, &view, "the drive's page", |v| v.failed.is_some());
    view
}

/// A blank disc whose listing fails before anything is known about it gets the same note, not the
/// page of a broken drive, and keeps it when what was asked as it was opened is answered at last:
/// that answer took the note away.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_blank_disc_that_cant_be_listed_shows_the_note(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.blank_discs.lock().push(PathBuf::from(DISC));
    let (answer, gate) = flume::bounded(0);
    *shell.disc_gate.lock() = Some(gate);
    let view = open_unlisted(&shell, cx);
    view.update(cx, |v, _| {
        assert_eq!(v.blank_disc.as_deref(), Some(Path::new(DISC)));
    });
    answer.send(()).unwrap();
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    view.update(cx, |v, _| {
        assert_eq!(v.blank_disc.as_deref(), Some(Path::new(DISC)));
        v.burn_in_file_explorer();
    });
    wait_shell("File Explorer was not asked", || {
        !shell.handed_drives.lock().is_empty()
    });
}

/// Any other disc that can't be listed (#3078) is offered to File Explorer, never to be formatted.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_disc_that_cant_be_listed_is_never_formatted(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.optical_drives.lock().push(PathBuf::from(DISC));
    let view = open_unlisted(&shell, cx);
    view.update(cx, |v, _| {
        assert!(v.blank_disc.is_none());
        assert_eq!(
            v.error_action,
            Some(crate::explorer::ErrorAction::UnlistedDisc(PathBuf::from(
                DISC
            )))
        );
        let reason = v.failed.as_ref().map(|f| f.reason.clone());
        assert_eq!(reason, Some(t!("error.disc_unlisted").into_owned()));
    });
}

/// A blank disc is found without listing it: the list says so, and the button hands the drive to
/// File Explorer. A drive that isn't a blank disc shows no note.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_blank_disc_shows_a_note_and_burns_in_file_explorer(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.blank_discs.lock().push(PathBuf::from(DISC));
    let fs = FakeFs::new();
    fs.insert_dir(Path::new(HOME), vec![file("a.txt", 1)]);
    fs.insert_dir(Path::new(DISC), Vec::new());
    fs.insert_dir(Path::new(OTHER), vec![file("b.txt", 1)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), HOME);
    wait_until(cx, &view, "load", loaded(HOME));
    view.update(cx, |v, _| assert!(v.blank_disc.is_none()));

    open_drive(cx, &view, DISC);
    wait_until(cx, &view, "the disc is found blank", |v| {
        v.blank_disc.as_deref() == Some(Path::new(DISC))
    });
    view.update(cx, |v, _| v.burn_in_file_explorer());
    wait_shell("File Explorer was not asked", || {
        !shell.revealed.lock().is_empty()
    });
    assert_eq!(
        *shell.revealed.lock(),
        [(PathBuf::from(DISC), false)],
        "the drive is opened, nothing selected"
    );
    assert_eq!(
        *shell.handed_drives.lock(),
        [PathBuf::from(DISC)],
        "the drive stays with File Explorer while it burns (#470)"
    );

    // Going to another drive clears the note, and that one never shows it.
    open_drive(cx, &view, OTHER);
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert!(v.blank_disc.is_none());
        assert_eq!(names(v), ["b.txt"]);
    });
}
