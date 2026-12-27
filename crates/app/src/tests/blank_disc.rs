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
    let deadline = Instant::now() + Duration::from_secs(20);
    while shell.revealed.lock().is_empty() {
        assert!(Instant::now() < deadline, "File Explorer was not asked");
        std::thread::sleep(Duration::from_millis(5));
    }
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
