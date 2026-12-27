// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for undoing an extraction: the new folder it made goes to the Recycle Bin while
//! everything in it is as extracted. Where what it made can't be told from the rest, Ctrl+Z says
//! so and never undoes the operation before it instead.
//!
//! Extraction writes to a real disk, so the FakeFs folder is a real folder under %TEMP%.

use std::io::Write as _;

use super::*;
use crate::explorer::UndoHistory;
use crate::op_center::OpCenter;
use crate::shell::Undo;

/// A real folder with `one.zip` in it (`a.txt` and `sub/b.txt`), shown in a view, after another
/// operation that can be undone.
struct Extracting<'a> {
    dir: tempfile::TempDir,
    shell: Arc<FakeShell>,
    view: Entity<Explorer>,
    cx: &'a mut VisualTestContext,
}

/// The operation before the extraction, which Ctrl+Z must not reach in its place.
fn older() -> Undo {
    Undo::Remove(vec![PathBuf::from("older")])
}

impl<'a> Extracting<'a> {
    fn start(cx: &'a mut TestAppContext) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("arke-extract-undo-")
            .tempdir()
            .unwrap();
        let file_at = std::fs::File::create(dir.path().join("one.zip")).unwrap();
        let mut zip = zip::ZipWriter::new(file_at);
        for name in ["a.txt", "sub/b.txt"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"extracted").unwrap();
        }
        zip.finish().unwrap();
        let fs = FakeFs::new();
        fs.insert_dir(dir.path(), vec![file("one.zip", 100)]);
        let shell = Arc::new(FakeShell::default());
        let shown = dir.path().to_string_lossy().into_owned();
        let (view, cx) = setup(cx, fs, Arc::clone(&shell), &shown);
        wait_until(cx, &view, "load", loaded(&shown));
        cx.update(|_, cx| UndoHistory::push(cx, "op.copy", older(), None, true));
        Self {
            dir,
            shell,
            view,
            cx,
        }
    }

    /// Runs `command` (an Extract) from the archive's menu and waits for its end.
    fn extract(&mut self, command: MenuCommand) {
        right_click(&self.view, self.cx, Some(0));
        run_command(&self.view, self.cx, command);
        wait_until(self.cx, &self.view, "extracted", |v| {
            v.archives.jobs.is_empty()
        });
        let error = self.view.update(self.cx, |v, _| v.error.clone());
        assert_eq!(error, None);
    }

    /// Presses Ctrl+Z; what has been undone so far.
    fn undo(&mut self) -> Vec<Undo> {
        self.view.update(self.cx, |v, _| {
            v.error = None;
            v.notice.text = None;
        });
        self.cx.simulate_keystrokes("ctrl-z");
        wait_until(self.cx, &self.view, "undone or not", |v| {
            v.running.count() == 0
        });
        self.shell.undone.lock().clone()
    }

    /// Something says that it wasn't undone.
    fn says_so(&mut self) -> bool {
        self.view
            .update(self.cx, |v, _| v.error.is_some() || v.notice.text.is_some())
    }

    /// The newest job in the operation center offers Undo.
    fn offers_undo(&mut self) -> bool {
        self.cx.update(|_, cx| {
            let undo = OpCenter::jobs(cx).last().unwrap().undo;
            undo.is_some_and(|id| UndoHistory::has(cx, id))
        })
    }
}

/// The folder an extraction made goes, whole, and then the operation before it is next. The
/// operation center offers it too.
#[gpui::test]
fn the_folder_an_extraction_made_is_undone(cx: &mut TestAppContext) {
    let mut test = Extracting::start(cx);
    test.extract(MenuCommand::ExtractToFolder);
    let made = test.dir.path().join("one");
    assert!(made.join("sub").join("b.txt").exists());
    assert!(test.offers_undo());
    assert_eq!(test.undo(), [Undo::Remove(vec![made.clone()])]);
    assert!(!test.offers_undo(), "once");
    assert_eq!(test.undo(), [Undo::Remove(vec![made]), older()]);
}

/// A file put in the folder, or one changed there, since: nothing goes, Ctrl+Z says so, and it
/// doesn't go on to the operation before, however often it is pressed.
#[gpui::test]
fn a_folder_changed_since_the_extraction_stays(cx: &mut TestAppContext) {
    let mut test = Extracting::start(cx);
    for (change, name) in [("added", "mine.txt"), ("changed", "a.txt")] {
        test.extract(MenuCommand::ExtractToFolder);
        let folder = test.dir.path().join("one");
        std::fs::write(folder.join(name), "the user's own").unwrap();
        for _ in 0..2 {
            assert!(test.undo().is_empty(), "{change}");
            assert!(test.says_so(), "{change}");
        }
        assert!(!test.offers_undo(), "{change}");
        std::fs::remove_dir_all(folder).unwrap();
    }
}

/// Extracted among what is in the folder already, what it made can't be told from the rest:
/// Ctrl+Z says so and leaves everything, the operation before too.
#[gpui::test]
fn an_extraction_into_a_folder_with_files_is_not_undone(cx: &mut TestAppContext) {
    let mut test = Extracting::start(cx);
    test.extract(MenuCommand::ExtractHere);
    assert!(test.dir.path().join("a.txt").exists());
    for _ in 0..2 {
        assert!(test.undo().is_empty());
        assert!(test.says_so());
    }
    assert!(!test.offers_undo());
}

/// Into a folder that was there but isn't listed (a hidden one): not undone either.
#[gpui::test]
fn an_extraction_into_a_hidden_folder_is_not_undone(cx: &mut TestAppContext) {
    let mut test = Extracting::start(cx);
    let hidden = test.dir.path().join("one");
    std::fs::create_dir(&hidden).unwrap();
    std::fs::write(hidden.join("mine.txt"), "the user's own").unwrap();
    test.extract(MenuCommand::ExtractToFolder);
    assert!(hidden.join("a.txt").exists());
    assert!(test.undo().is_empty());
    assert!(test.says_so());
}
