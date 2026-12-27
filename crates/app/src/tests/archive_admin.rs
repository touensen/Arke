// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: compressing and extracting into a folder only administrators may change. The card
//! asks before anything is done; after Continue it is made in a folder of Arke's own and moved.
//!
//! Archives are read and written on a real disk (a folder under %TEMP%); the fake shell says that
//! folder is locked, and does the move of what runs as administrator for real.

use super::*;
use crate::explorer::elevate::card_sentence as sentence;
use crate::op_center::{AdminAsk, AdminPhase, JobState, OpCenter};
use crate::shell::SettledOp;

struct Test {
    dir: PathBuf,
    _guard: tempfile::TempDir,
    shell: Arc<FakeShell>,
}

impl Test {
    /// A locked folder with `a.txt`, `b.txt` and `secret.zip` (AES-256, password "secret",
    /// holding `a.txt`), open in a window. `folders`: not even folders can be made in it.
    fn new(
        cx: &mut TestAppContext,
        folders: bool,
    ) -> (
        Self,
        Entity<Workspace>,
        Entity<Explorer>,
        &mut VisualTestContext,
    ) {
        let guard = tempfile::Builder::new()
            .prefix("arke-archive-admin-")
            .tempdir()
            .unwrap();
        let dir = guard.path().join("Report");
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../core/src/archive/tests/fixtures/aes.zip");
        std::fs::copy(fixture, dir.join("secret.zip")).unwrap();
        let fs = FakeFs::new();
        let entries = vec![file("a.txt", 5), file("b.txt", 5), file("secret.zip", 300)];
        fs.insert_dir(&dir, entries);
        let shell = Arc::new(FakeShell::default());
        shell.elevation.store(true, Ordering::Relaxed);
        shell.locked_folders.lock().push((dir.clone(), folders));
        *shell.on_elevated.lock() = Some(Box::new(|op| {
            let FileOp::Move { sources, dest } = op else {
                panic!("only moves: {op:?}");
            };
            for source in sources {
                std::fs::rename(source, dest.join(source.file_name().unwrap())).unwrap();
            }
        }));
        let shown = dir.to_string_lossy().into_owned();
        let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), &shown);
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "load", loaded(&shown));
        let test = Self {
            dir,
            _guard: guard,
            shell,
        };
        (test, ws, view, cx)
    }

    fn elevated(&self) -> Vec<SettledOp> {
        self.shell.elevated.lock().clone()
    }

    /// The folder of Arke's own that what ran as administrator was made in.
    fn made_in(&self) -> PathBuf {
        match &self.elevated().last().expect("ran").op {
            FileOp::Move { sources, dest } => {
                assert_eq!(dest, &self.dir);
                sources[0].parent().unwrap().to_path_buf()
            }
            op => panic!("a move: {op:?}"),
        }
    }
}

fn run(view: &Entity<Explorer>, cx: &mut VisualTestContext, name: &str, command: MenuCommand) {
    let row = view.update(cx, |v, _| view_names(v).iter().position(|n| n == name));
    right_click(view, cx, row);
    run_command(view, cx, command);
}

fn over(view: &Entity<Explorer>, cx: &mut VisualTestContext, what: &str) {
    wait_until(cx, view, what, |v| v.archives.jobs.is_empty());
    cx.run_until_parked();
}

fn last_job(cx: &mut VisualTestContext) -> (u64, JobState, Option<AdminAsk>) {
    cx.update(|_, cx| {
        let job = OpCenter::jobs(cx).last().expect("a job");
        (job.id, job.state.clone(), job.admin.clone())
    })
}

/// The card asks, naming what and where, and nothing was made.
fn asks(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    title: &str,
    phase: AdminPhase,
) -> u64 {
    let (id, state, ask) = last_job(cx);
    let ask = ask.expect("the card asks");
    assert!(matches!(state, JobState::Failed(_)), "{state:?}");
    assert_eq!(ask.phase, phase);
    assert_eq!(sentence(&ask), title);
    view.update(cx, |v, _| assert_eq!(v.error, None, "it is no error"));
    assert!(cx.debug_bounds("toast-admin-continue").is_some());
    assert!(cx.debug_bounds("toast-extract").is_none());
    id
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The card asks before anything is compressed. A "no" at the system's prompt leaves nothing and
/// asks again; then the zip is moved into the folder and selected, with nothing to undo.
#[gpui::test]
fn compressing_into_a_locked_folder_asks_first(cx: &mut TestAppContext) {
    let (test, _ws, view, cx) = Test::new(cx, true);
    let title = t!("elevate.title_compress", place = "Report").into_owned();
    run(&view, cx, "a.txt", MenuCommand::Compress);
    over(&view, cx, "refused");
    let id = asks(&view, cx, &title, AdminPhase::Asking);
    assert_eq!(names(&test.dir), ["a.txt", "b.txt", "secret.zip"]);

    test.shell.refuse_elevation.store(true, Ordering::Relaxed);
    view.update(cx, |v, cx| v.continue_admin(id, cx));
    over(&view, cx, "answered no");
    asks(&view, cx, &title, AdminPhase::NotApproved);
    assert!(test.elevated().is_empty());

    test.shell.refuse_elevation.store(false, Ordering::Relaxed);
    view.update(cx, |v, cx| v.continue_admin(id, cx));
    assert!(matches!(
        last_job(cx).2.expect("prepares").phase,
        AdminPhase::Preparing | AdminPhase::Approving
    ));
    over(&view, cx, "compressed");
    let (again, state, ask) = last_job(cx);
    assert_eq!(again, id, "one job");
    assert!(matches!(state, JobState::Done { .. }), "{state:?}");
    assert!(ask.is_none());
    assert!(test.dir.join("a.zip").is_file());
    let undo = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().undo);
    assert_eq!(undo, None);
    view.update(cx, |v, _| {
        assert_eq!(v.error, None);
        assert!(v.selection.contains("a.zip"));
    });
    assert!(!test.made_in().exists(), "Arke's own folder is gone");
}

/// Only files are refused at the top of the system drive: a new folder there takes everybody's.
#[gpui::test]
fn a_new_folder_needs_no_administrator_where_folders_are_allowed(cx: &mut TestAppContext) {
    let (test, _ws, view, cx) = Test::new(cx, false);
    let zip = test.dir.join("plain.zip");
    write_plain_zip(&zip);
    view.update(cx, |v, cx| v.extract_archive(zip.clone(), false, None, cx));
    over(&view, cx, "extracted");
    assert!(test.dir.join("plain").join("inside.txt").is_file());
    assert!(test.elevated().is_empty());

    // Straight into it, files are made there.
    view.update(cx, |v, cx| v.extract_archive(zip, true, None, cx));
    over(&view, cx, "refused");
    let title = t!("elevate.title_extract", place = "Report").into_owned();
    let id = asks(&view, cx, &title, AdminPhase::Asking);
    view.update(cx, |v, cx| v.continue_admin(id, cx));
    over(&view, cx, "extracted here");
    assert!(test.dir.join("inside.txt").is_file());
    assert!(!test.made_in().exists());
}

/// A protected archive: the card asks for permission first and the dialog for the password then,
/// once, and neither again.
#[gpui::test]
fn a_protected_archive_asks_for_permission_then_the_password(cx: &mut TestAppContext) {
    let (test, ws, view, cx) = Test::new(cx, true);
    run(&view, cx, "secret.zip", MenuCommand::ExtractToFolder);
    over(&view, cx, "refused");
    let title = t!("elevate.title_extract", place = "Report").into_owned();
    let id = asks(&view, cx, &title, AdminPhase::Asking);
    view.update(cx, |v, cx| v.continue_admin(id, cx));
    let dialog = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, _| ws.archive_password_for_test())
            .is_some()
    };
    over(&view, cx, "stopped for the password");
    assert!(dialog(cx));
    assert!(test.elevated().is_empty());
    cx.simulate_input("secret");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    over(&view, cx, "extracted");
    assert!(!dialog(cx));
    let (_, state, ask) = last_job(cx);
    assert!(matches!(state, JobState::Done { .. }), "{state:?}");
    assert!(ask.is_none());
    let content = std::fs::read_to_string(test.dir.join("secret").join("a.txt")).unwrap();
    assert!(content.starts_with("Arke reads this back unchanged."));
    view.update(cx, |v, _| assert!(v.selection.contains("secret")));
}

/// Where permission can't help, it fails as it always did.
#[gpui::test]
fn no_card_asks_where_permission_cant_help(cx: &mut TestAppContext) {
    let (test, _ws, view, cx) = Test::new(cx, true);
    test.shell.elevation.store(false, Ordering::Relaxed);
    run(&view, cx, "a.txt", MenuCommand::Compress);
    over(&view, cx, "compressed");
    // The fake shell only says it is locked: the disk takes the zip.
    assert!(test.dir.join("a.zip").is_file());
    assert!(last_job(cx).2.is_none());
}

/// Writes a zip of `inside.txt`.
fn write_plain_zip(path: &Path) {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    zip.start_file("inside.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"plain").unwrap();
    zip.finish().unwrap();
}
