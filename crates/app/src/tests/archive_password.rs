// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for extracting a password-protected archive (#346): the dialog it asks with, a
//! wrong password, cancelling, and the folder and operation center left behind.

use super::screen::{self, Screen};
use super::*;

/// A real folder under %TEMP% (extraction writes to disk) with `secret.zip`: AES-256, password
/// "secret", holding `a.txt`. Made by 7-Zip: tests never encrypt anything, since anti-ransomware
/// tools quarantine a test process that does.
/// The guard deletes the folder when dropped.
fn sandbox_with_secret(tag: &str) -> (PathBuf, tempfile::TempDir) {
    let guard = tempfile::Builder::new()
        .prefix(&format!("arke-archive-password-{tag}-"))
        .tempdir()
        .unwrap();
    let sandbox = guard.path().to_path_buf();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/src/archive/tests/fixtures/aes.zip");
    std::fs::copy(fixture, sandbox.join("secret.zip")).unwrap();
    (sandbox, guard)
}

/// The archive's row: the folder "elsewhere" comes first.
const ZIP: usize = 1;

fn open<'a>(
    cx: &'a mut TestAppContext,
    sandbox: &Path,
) -> (
    Entity<Workspace>,
    Entity<Explorer>,
    &'a mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(sandbox, vec![file("secret.zip", 300)]);
    fs.insert_dir(sandbox.join("elsewhere"), Vec::new());
    let dir = sandbox.to_string_lossy().into_owned();
    let (ws, cx) = setup_workspace(cx, fs, &dir);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&dir));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
    (ws, view, cx)
}

fn dialog(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<crate::archive_password::ArchivePasswordDialog>> {
    ws.update(cx, |ws, _| ws.archive_password_for_test())
}

/// Waits for the extraction to end and the dialog to be open or closed (`open`).
fn wait_dialog(
    ws: &Entity<Workspace>,
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    open: bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let idle = view.update(cx, |v, _| v.archives.jobs.is_empty());
        if idle && dialog(ws, cx).is_some() == open {
            return;
        }
        assert!(Instant::now() < deadline, "dialog open: {open}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Types `password` into the dialog's field, which has the keyboard, and presses Enter.
fn enter(ws: &Entity<Workspace>, cx: &mut VisualTestContext, password: &str) {
    assert!(dialog(ws, cx).is_some(), "dialog open");
    cx.simulate_input(password);
    cx.simulate_keystrokes("enter");
}

/// The password is for the extraction that asked for it: it goes where that one was going, also
/// when the pane shows another folder by the time it is typed.
#[gpui::test]
fn a_password_typed_in_another_folder_extracts_where_it_was_asked(cx: &mut TestAppContext) {
    let (sandbox, _guard) = sandbox_with_secret("elsewhere");
    let elsewhere = sandbox.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let (ws, view, cx) = open(cx, &sandbox);
    right_click(&view, cx, Some(ZIP));
    run_command(&view, cx, MenuCommand::ExtractToFolder);
    wait_dialog(&ws, &view, cx, true);
    view.update(cx, |v, cx| {
        v.navigate(elsewhere.clone(), NavKind::New, cx);
    });
    wait_until(cx, &view, "elsewhere", loaded(elsewhere.to_str().unwrap()));
    enter(&ws, cx, "secret");
    wait_dialog(&ws, &view, cx, false);
    assert!(sandbox.join("secret").join("a.txt").is_file());
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

/// Whether the dialog says the last password didn't open the archive.
fn says_wrong(cx: &mut VisualTestContext) -> bool {
    Screen::read(cx)
        .find(&t!("archive_password.wrong"))
        .is_some()
}

#[gpui::test]
fn a_protected_zip_asks_for_its_password(cx: &mut TestAppContext) {
    let (sandbox, _guard) = sandbox_with_secret("asks");
    let (ws, view, cx) = open(cx, &sandbox);

    right_click(&view, cx, Some(ZIP));
    run_command(&view, cx, MenuCommand::ExtractToFolder);
    wait_dialog(&ws, &view, cx, true);
    // Asking isn't an error, and the folder made for it is gone until it has something in it.
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
    assert!(!sandbox.join("secret").exists());
    assert!(!says_wrong(cx));

    // A wrong password: asked again, saying so, with nothing written.
    enter(&ws, cx, "guess");
    let deadline = Instant::now() + Duration::from_secs(20);
    while dialog(&ws, cx).is_none() || !says_wrong(cx) {
        assert!(
            Instant::now() < deadline,
            "asked again, saying it was wrong"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!sandbox.join("secret").exists());
    // Without the opening motion: it reads as the same dialog staying open.
    assert!(
        !dialog(&ws, cx)
            .unwrap()
            .update(cx, |d, _| d.appears_for_test())
    );

    // The right one extracts into the folder, selected, as one job in the operation center.
    enter(&ws, cx, "secret");
    wait_until(cx, &view, "extracted", |v| {
        v.archives.jobs.is_empty() && v.selection.contains("secret")
    });
    assert!(dialog(&ws, cx).is_none());
    let text = std::fs::read_to_string(sandbox.join("secret").join("a.txt")).unwrap();
    assert!(text.starts_with("Arke reads this back unchanged."));
    let jobs = finished_jobs(cx);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert!(jobs[0].1, "{jobs:?}");
}

#[gpui::test]
fn cancelling_the_password_extracts_nothing(cx: &mut TestAppContext) {
    let (sandbox, _guard) = sandbox_with_secret("cancel");
    let (ws, view, cx) = open(cx, &sandbox);

    right_click(&view, cx, Some(ZIP));
    run_command(&view, cx, MenuCommand::ExtractHere);
    wait_dialog(&ws, &view, cx, true);
    cx.dispatch_action(crate::archive_password::ArchivePasswordCancel);
    wait_dialog(&ws, &view, cx, false);
    assert!(!sandbox.join("a.txt").exists());
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
    assert!(finished_jobs(cx).is_empty());
}

/// #341: compressed in a way Arke can't read (WavPack here), the error offers the app Windows has
/// for the archive, and the new folder made for it isn't left behind.
#[gpui::test]
fn an_archive_arke_cant_read_offers_the_default_app(cx: &mut TestAppContext) {
    use std::io::Write as _;
    let tmp_dir = tempfile::tempdir().unwrap();
    let sandbox = tmp_dir.path().to_path_buf();
    let path = sandbox.join("audio.zip");
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a.txt", stored).unwrap();
        zip.write_all(b"track").unwrap();
        zip.finish().unwrap();
    }
    // WavPack (97) in the local and central headers.
    let mut bytes = std::fs::read(&path).unwrap();
    for (signature, method_at) in [(0x0403_4b50_u32, 8), (0x0201_4b50, 10)] {
        let at = bytes
            .windows(4)
            .position(|w| w == signature.to_le_bytes())
            .unwrap();
        bytes[at + method_at..at + method_at + 2].copy_from_slice(&97u16.to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();

    let fs = FakeFs::new();
    fs.insert_dir(&sandbox, vec![file("audio.zip", 100)]);
    let shell = Arc::new(FakeShell::default());
    let dir = sandbox.to_string_lossy().into_owned();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &dir);
    wait_until(cx, &view, "load", loaded(&dir));
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::ExtractToFolder);
    wait_until(cx, &view, "failed", |v| {
        v.archives.jobs.is_empty() && v.error.is_some()
    });
    assert_eq!(
        view.update(cx, |v, _| v.error_action.clone()),
        Some(crate::explorer::ErrorAction::OpenDefault(path.clone()))
    );
    assert!(!sandbox.join("audio").exists(), "no empty folder is left");
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_error_action(window, cx)));
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shell.opened.lock().contains(&path) {
        assert!(Instant::now() < deadline, "opened with the default app");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}
