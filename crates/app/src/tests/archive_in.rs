// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests: what changes a zip (#515, #1490), with real archives in a real folder under %TEMP% as in
//! `archive_out.rs`. The system is a [`FakeShell`]: what it is told to delete tells when the
//! originals of a move go.
//!
//! Nothing here adds to a protected zip: anti-ransomware tools quarantine a test process that
//! encrypts files. `arke_core`'s own tests do that in memory.

use std::collections::BTreeMap;

use super::archive_out::{FILES, PLAIN, World, done, go};
use super::tab_drag::{move_to, release_at, start_row_drag};
use super::*;
use crate::explorer::DraggedFiles;
use crate::explorer::drop_policy::{Label, Op, Role, Target, Transfer};
use crate::shell::{ClipboardData, Landing, Placed, Seen, SettledOp, Undo};
use arke_core::archive::Unchangeable;
use arke_core::archive_fs::ArchiveFs;
use arke_core::archive_path::ArchivePath;
use arke_core::fs::{DirIter, WatchCallback};
use arke_core::{DirService, Fs, IoEvent, ListOptions, RealFs};

/// A folder row of the list, as a place to let go on.
const ROW: Target = Target::Folder(Role::ListRow);

/// The zip the tests change.
const ZIP: &str = PLAIN[0];

fn place(path: &Path) -> ArchivePath {
    ArchivePath::from_path(path).unwrap()
}

/// What is in the archive `name` now: every file's path with its text, every folder's with a `/`
/// behind. Read on a thread of its own, as the test's is the UI's where there is a window.
fn held(world: &World, name: &str) -> BTreeMap<String, String> {
    let (archives, root) = (world.archives(), place(&world.root(name)));
    let reading = std::thread::spawn(move || read_all(&*archives, root));
    reading.join().unwrap()
}

fn read_all(archives: &dyn ArchiveFs, root: ArchivePath) -> BTreeMap<String, String> {
    let mut folders = vec![root];
    let mut held = BTreeMap::new();
    while let Some(folder) = folders.pop() {
        for entry in archives.list(&folder).unwrap() {
            let entry = entry.unwrap();
            let item = folder.join(&entry.name);
            if entry.is_dir_like() {
                held.insert(format!("{}/", item.inner()), String::new());
                folders.push(item);
            } else {
                let body = archives.read(&item, 1 << 20).unwrap();
                held.insert(item.inner().to_owned(), String::from_utf8(body).unwrap());
            }
        }
    }
    held
}

/// [`held`] for an archive with [`FILES`] in it, changed by `change`.
fn expected(change: impl FnOnce(&mut BTreeMap<String, String>)) -> BTreeMap<String, String> {
    let mut held: BTreeMap<String, String> = FILES
        .iter()
        .map(|(name, body)| {
            let body = String::from_utf8(body.to_vec()).unwrap();
            ((*name).to_owned(), body)
        })
        .collect();
    for folder in ["docs/", "docs/deep/"] {
        held.insert(folder.to_owned(), String::new());
    }
    change(&mut held);
    held
}

fn add(held: &mut BTreeMap<String, String>, items: &[(&str, &str)]) {
    for (path, body) in items {
        held.insert((*path).to_owned(), (*body).to_owned());
    }
}

/// `from` with `new.txt`, and `x.txt` in a folder `sub`.
fn new_files(world: &World) -> PathBuf {
    let from = world.folder("from");
    std::fs::create_dir(from.join("sub")).unwrap();
    std::fs::write(from.join("sub/x.txt"), "x").unwrap();
    std::fs::write(from.join("new.txt"), "new").unwrap();
    from
}

/// The system deletes what it is told to.
fn deletes(world: &World) {
    *world.shell.on_op.lock() = Some(Box::new(|op| {
        let FileOp::Delete { paths, recycle } = op else {
            panic!("{op:?}");
        };
        assert!(recycle, "into the Recycle Bin");
        for path in paths {
            if path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
    }));
}

/// Runs `op` to its end, as a program would that asks nobody about names. Returns its undo.
fn run(system: &impl Shell, op: &FileOp) -> Option<Undo> {
    let (result, undo) = system.file_op_undoable(op, None);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{op:?}: {result:?}");
    undo
}

fn undone(system: &impl Shell, undo: Option<Undo>) {
    let result = system.undo(&undo.unwrap(), None);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
}

fn moved(sources: &[PathBuf], dest: &Path) -> FileOp {
    FileOp::Move {
        sources: sources.to_vec(),
        dest: dest.to_path_buf(),
    }
}

fn copied(sources: &[PathBuf], dest: &Path) -> FileOp {
    FileOp::Copy {
        sources: sources.to_vec(),
        dest: dest.to_path_buf(),
    }
}

/// The originals go once the new zip is there, and come back out of it.
#[test]
fn items_move_into_a_zip_and_the_originals_go_last() {
    let world = World::new();
    let system = world.system();
    let from = new_files(&world);
    let sources = ["sub", "new.txt"].map(|name| from.join(name));
    let all = expected(|held| {
        add(held, &[("docs/new.txt", "new")]);
        add(held, &[("docs/sub/", ""), ("docs/sub/x.txt", "x")]);
    });
    let zip = world.path(ZIP);
    let before = std::fs::read(&zip).unwrap();
    *world.shell.on_op.lock() = Some(Box::new(move |_| {
        assert_ne!(std::fs::read(&zip).unwrap(), before, "in it by now");
    }));
    let undo = run(&system, &moved(&sources, &world.root(ZIP).join("docs")));
    assert_eq!(held(&world, ZIP), all);
    let delete = FileOp::Delete {
        paths: sources.to_vec(),
        recycle: true,
    };
    assert_eq!(world.shell.ops(), [delete]);

    *world.shell.on_op.lock() = None;
    for path in &sources[1..] {
        std::fs::remove_file(path).unwrap();
    }
    std::fs::remove_dir_all(&sources[0]).unwrap();
    undone(&system, undo);
    assert_eq!(held(&world, ZIP), expected(|_| {}));
    assert_eq!(std::fs::read(from.join("sub/x.txt")).unwrap(), b"x");
    assert_eq!(std::fs::read(from.join("new.txt")).unwrap(), b"new");
}

/// What can't be written leaves the zip and the originals as they are.
#[cfg(windows)]
#[test]
fn a_zip_in_use_keeps_the_originals() {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_SHARE_READ: u32 = 1;
    let world = World::new();
    let system = world.system();
    let from = new_files(&world);
    let zip = world.path(ZIP);
    let before = std::fs::read(&zip).unwrap();
    let other = std::fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&zip)
        .unwrap();
    let op = moved(&[from.join("new.txt")], &world.root(ZIP));
    let (result, undo) = system.file_op_undoable(&op, None);
    assert!(result.is_err() && undo.is_none(), "{result:?}");
    drop(other);
    assert_eq!(std::fs::read(&zip).unwrap(), before);
    assert!(world.shell.ops().is_empty(), "nothing is deleted");
    assert!(from.join("new.txt").exists());
}

/// A file that can't be read is left out of the zip, which is told, and the folder it is in stays.
#[cfg(windows)]
#[test]
fn a_folder_with_a_file_in_use_stays_where_it_was() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let world = World::new();
    let system = world.system();
    let from = new_files(&world);
    std::fs::write(from.join("sub/busy.txt"), "busy").unwrap();
    let busy = from.join("sub").join("busy.txt");
    let other = std::fs::File::options()
        .read(true)
        .share_mode(0)
        .open(&busy)
        .unwrap();
    for op in [
        copied(&[from.join("sub")], &world.root(ZIP)),
        moved(&[from.join("sub")], &world.root(ZIP).join("docs")),
    ] {
        let (result, _) = system.file_op_undoable(&op, None);
        let Err(ShellError::Items { failed }) = result else {
            panic!("{result:?}");
        };
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].path.file_name(), busy.file_name());
        assert_eq!(failed[0].reason, FailReason::InUse);
    }
    drop(other);
    assert!(held(&world, ZIP).contains_key("docs/sub/x.txt"));
    assert!(world.shell.ops().is_empty(), "nothing is deleted");
}

/// Cancelled, nothing is there and nothing is gone.
#[test]
fn a_cancelled_move_changes_nothing() {
    let world = World::new();
    let system = world.system();
    let from = new_files(&world);
    let before = std::fs::read(world.path(ZIP)).unwrap();
    let progress = Arc::new(crate::shell::OpProgress::default());
    progress.cancel.store(true, Ordering::Relaxed);
    let op = moved(&[from.join("sub")], &world.root(ZIP));
    let (result, undo) = system.file_op_tracked(&op, None, &progress);
    assert!(matches!(result, Ok(OpOutcome::Cancelled)), "{result:?}");
    assert!(undo.is_none());
    assert_eq!(std::fs::read(world.path(ZIP)).unwrap(), before);
    assert!(world.shell.ops().is_empty());
}

/// What isn't put into a zip must not go from where it is.
#[cfg(unix)]
#[test]
fn a_folder_with_a_link_stays_where_it_was() {
    let world = World::new();
    let system = world.system();
    let from = new_files(&world);
    std::os::unix::fs::symlink("new.txt", from.join("sub/link")).unwrap();
    let sources = ["sub", "new.txt"].map(|name| from.join(name));
    let (result, undo) = system.file_op_undoable(&moved(&sources, &world.root(ZIP)), None);
    let Err(ShellError::Items { failed }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(failed[0].path, sources[0]);
    assert!(undo.is_none());
    let delete = FileOp::Delete {
        paths: vec![sources[1].clone()],
        recycle: true,
    };
    assert_eq!(world.shell.ops(), [delete]);
}

/// Out of the zip, the items are complete before they go from it, and can be put back.
#[test]
fn items_move_out_of_a_zip_and_back() {
    let world = World::new();
    let system = world.system();
    let out = world.folder("out");
    let root = world.root(ZIP);
    let sources = ["docs", "note.txt"].map(|name| root.join(name));
    let undo = run(&system, &moved(&sources, &out));
    for (name, body) in &FILES[..3] {
        assert_eq!(std::fs::read(out.join(name)).unwrap(), *body, "{name}");
    }
    assert_eq!(held(&world, ZIP).len(), 1, "page.pdf is left");
    assert!(world.shell.ops().is_empty());

    deletes(&world);
    undone(&system, undo);
    assert_eq!(held(&world, ZIP), expected(|_| {}));
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
}

/// From one zip to another, from an archive of another kind, and within one.
#[test]
fn items_go_from_archive_to_archive() {
    let world = World::new();
    let system = world.system();
    std::fs::copy(world.path(ZIP), world.path("b.zip")).unwrap();
    let (a, b) = (world.root(ZIP), world.root("b.zip"));

    let undo = run(&system, &moved(&[b.join("note.txt")], &a.join("docs")));
    let with_note = expected(|held| add(held, &[("docs/note.txt", "hello")]));
    let without = expected(|held| {
        held.remove("note.txt");
    });
    assert_eq!(held(&world, ZIP), with_note);
    assert_eq!(held(&world, "b.zip"), without);
    undone(&system, undo);
    assert_eq!(held(&world, ZIP), expected(|_| {}));
    assert_eq!(held(&world, "b.zip"), expected(|_| {}));

    let tar = world.root(PLAIN[1]);
    run(&system, &copied(&[tar.join("note.txt")], &b.join("docs")));
    assert_eq!(held(&world, "b.zip"), with_note);

    // Within one it only gets another path; a copy beside itself gets a number.
    let undo = run(&system, &moved(&[a.join("docs/deep")], &a));
    assert!(held(&world, ZIP).contains_key("deep/b.txt"));
    undone(&system, undo);
    run(&system, &copied(&[a.join("note.txt")], &a));
    let twice = expected(|held| add(held, &[("note (2).txt", "hello")]));
    assert_eq!(held(&world, ZIP), twice);
    assert!(world.shell.ops().is_empty());
}

/// A clock for the shell. It stands still, which is all the same here: the dates in a zip are then
/// other ones, but always the same.
const NOW: [u16; 6] = [2026, 12, 6, 15, 30, 12];

/// A file that has the name already is replaced only when the user chose that for this file, with
/// a date to know it by and without, as some programs zip files.
#[test]
fn a_file_in_a_zip_is_replaced_only_as_agreed() {
    for clock in [None, Some(NOW)] {
        replaced_only_as_agreed(clock);
    }
}

fn replaced_only_as_agreed(clock: Option<[u16; 6]>) {
    let world = World::new();
    *world.shell.clock.lock() = clock;
    let system = world.system();
    let from = world.folder("from");
    let source = from.join("note.txt");
    std::fs::write(&source, "another").unwrap();
    let root = world.root(ZIP);
    let op = copied(std::slice::from_ref(&source), &root);

    let (refused, undo) = system.file_op_undoable(&op, None);
    let Err(ShellError::Items { failed }) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(failed[0].reason, FailReason::NameTaken);
    assert!(undo.is_none());
    assert_eq!(held(&world, ZIP), expected(|_| {}));

    let target = root.join("note.txt");
    let seen = world.archives().stat(&place(&target)).unwrap();
    assert_eq!(seen.modified.is_some(), clock.is_some());
    // Another file than the one the user saw.
    let other = SettledOp {
        items: vec![Placed {
            source: source.clone(),
            folder: root.clone(),
            landing: Landing::Replaces,
        }],
        replaced: vec![Seen {
            path: target.clone(),
            size: seen.size + 1,
            modified: seen.modified,
        }],
        ..SettledOp::plain(op.clone())
    };
    let (refused, _) = system.file_op_settled(&other, None, &Arc::default());
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(held(&world, ZIP), expected(|_| {}));

    let agreed = SettledOp {
        items: vec![Placed {
            source,
            folder: root,
            landing: Landing::Replaces,
        }],
        replaced: vec![Seen {
            path: target,
            size: seen.size,
            modified: seen.modified,
        }],
        ..SettledOp::plain(op)
    };
    let (result, undo) = system.file_op_settled(&agreed, None, &Arc::default());
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    assert!(undo.is_none(), "what was there is gone");
    let replaced = expected(|held| add(held, &[("note.txt", "another")]));
    assert_eq!(held(&world, ZIP), replaced);
}

/// Renames, new folders and new files are undone one after the other, the last first, while nobody
/// else changes the zip.
#[test]
fn changes_are_undone_while_nobody_else_changed_the_zip() {
    let world = World::new();
    let system = world.system();
    let root = world.root(ZIP);
    let swap = FileOp::RenameMany {
        items: vec![
            (root.join("note.txt"), "page.pdf".to_owned()),
            (root.join("page.pdf"), "note.txt".to_owned()),
        ],
    };
    let folder = FileOp::NewFolder {
        parent: root.join("docs"),
        name: "made".to_owned(),
    };
    let file = FileOp::NewFile {
        parent: root.join("docs/made"),
        name: "empty.txt".to_owned(),
    };
    let rename = FileOp::Rename {
        path: root.join("docs"),
        new_name: "Docs".to_owned(),
    };
    let undos: Vec<_> = [&swap, &folder, &file, &rename]
        .into_iter()
        .map(|op| run(&system, op))
        .collect();
    let now = held(&world, ZIP);
    assert_eq!(now["note.txt"], "%PDF-1.4");
    assert_eq!(now["page.pdf"], "hello");
    assert_eq!(now["Docs/made/empty.txt"], "");
    for undo in undos.into_iter().rev() {
        undone(&system, undo);
    }
    assert_eq!(held(&world, ZIP), expected(|_| {}));

    let undo = run(&system, &folder).unwrap();
    let other = world.system();
    let path = root.join("docs/made/mine.txt");
    let mine = FileOp::NewFile {
        parent: path.parent().unwrap().to_path_buf(),
        name: "mine.txt".to_owned(),
    };
    run(&other, &mine);
    let before = held(&world, ZIP);
    assert!(system.undo(&undo, None).is_err(), "mine.txt would go");
    assert_eq!(held(&world, ZIP), before);
}

/// Deleting takes everything in a folder with it, several items in one go.
#[test]
fn items_are_deleted_from_a_zip() {
    let world = World::new();
    let system = world.system();
    let root = world.root(ZIP);
    let op = FileOp::Delete {
        paths: ["docs", "docs/a.txt", "note.txt"]
            .map(|name| root.join(name))
            .to_vec(),
        recycle: false,
    };
    assert_eq!(run(&system, &op), None, "nothing brings them back");
    let left: Vec<_> = held(&world, ZIP).into_keys().collect();
    assert_eq!(left, ["page.pdf"]);

    let all = FileOp::Delete {
        paths: vec![root],
        recycle: false,
    };
    assert!(system.file_op(&all, None).is_err(), "not the zip's root");
    assert_eq!(held(&world, ZIP).len(), 1);
}

/// What changes an archive that isn't a zip says why it can't, and does none of it.
#[test]
fn other_archives_say_why_they_stay_as_they_are() {
    let world = World::new();
    let system = world.system();
    let from = new_files(&world);
    let new = [from.join("new.txt")];
    let nested = ArchivePath::new(&world.root(ZIP).join("in.zip"), "").unwrap();
    for (root, why) in [
        (world.root(PLAIN[1]), Unchangeable::Format),
        (nested.to_path(), Unchangeable::Nested),
    ] {
        let item = root.join("note.txt");
        let name = "new".to_owned();
        for op in [
            copied(&new, &root),
            moved(&new, &root),
            moved(std::slice::from_ref(&item), &from),
            FileOp::Delete {
                paths: vec![new[0].clone(), item.clone()],
                recycle: false,
            },
            FileOp::Rename {
                path: item,
                new_name: name.clone(),
            },
            FileOp::NewFolder { parent: root, name },
        ] {
            let (result, undo) = system.file_op_undoable(&op, None);
            let said = result.err().map(|error| error.to_string());
            assert_eq!(said, Some(why.to_string()), "{op:?}");
            assert!(undo.is_none());
        }
    }
    assert!(world.shell.ops().is_empty());
    assert!(new[0].exists());
}

/// The disk, where a watch that is to open says so and waits until the test lets it.
struct LateWatch {
    asked: flume::Sender<()>,
    open: flume::Receiver<()>,
}

impl Fs for LateWatch {
    fn read_dir(&self, path: &Path) -> std::io::Result<DirIter> {
        RealFs.read_dir(path)
    }
    fn stat(&self, path: &Path) -> std::io::Result<Entry> {
        RealFs.stat(path)
    }
    fn watch(&self, path: &Path, on_event: WatchCallback) -> std::io::Result<Box<dyn Send>> {
        let _ = self.asked.send(());
        // An error once the test is over.
        let _ = self.open.recv();
        RealFs.watch(path, on_event)
    }
    fn read(&self, path: &Path, max_len: u64) -> std::io::Result<Vec<u8>> {
        RealFs.read(path, max_len)
    }
    fn read_head(&self, path: &Path, len: u64) -> std::io::Result<Vec<u8>> {
        RealFs.read_head(path, len)
    }
}

/// A pane's watch opens after the zip was read for its list. A change that comes in between,
/// which no watch tells of, has the pane list again all the same.
#[test]
fn a_change_before_the_watch_is_open_is_listed_too() {
    const WAIT: Duration = Duration::from_secs(20);
    let world = World::new();
    let (asked, about_to_open) = flume::unbounded();
    let (let_open, open) = flume::unbounded();
    let disk = Arc::new(LateWatch { asked, open });
    let fs = arke_remote::RoutingFs::new(disk, Arc::clone(&world.remotes));
    let (told, events) = flume::unbounded();
    let pane = DirService::new(
        Arc::new(fs.with_archives(world.archives())),
        Arc::new(move |event| {
            let _ = told.send(event);
        }),
    );
    let root = world.root(ZIP);
    let list = || {
        let options = ListOptions {
            sort: SortSpec::default(),
            show_hidden: true,
            watch: true,
            follow_shortcut: true,
        };
        pane.navigate(root.clone(), options);
        loop {
            let event = events.recv_timeout(WAIT).unwrap();
            let IoEvent::Listing {
                entries, complete, ..
            } = event
            else {
                panic!("{event:?}");
            };
            if complete {
                let names = entries.iter().map(|entry| entry.name.to_string());
                return names.collect::<Vec<_>>();
            }
        }
    };
    assert_eq!(list(), ["docs", "note.txt", "page.pdf"]);
    about_to_open.recv_timeout(WAIT).unwrap();
    let made = FileOp::NewFolder {
        parent: root.clone(),
        name: "made".to_owned(),
    };
    run(&world.system(), &made);
    let_open.send(()).unwrap();
    let event = events.recv_timeout(WAIT).expect("told of the change");
    assert!(matches!(event, IoEvent::NeedsRescan { .. }), "{event:?}");
    assert_eq!(list(), ["docs", "made", "note.txt", "page.pdf"]);
}

/// Gives the keyboard to the list of `view`, with nothing selected.
fn focus_list(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let list = gpui::Focusable::focus_handle(view.read(cx), cx);
        window.focus(&list, cx);
    });
    cx.run_until_parked();
}

/// The keys of any folder: a new folder with its name typed, a rename, undo, and a deletion that
/// asks first. Both panes follow.
#[gpui::test]
fn the_keys_change_a_zip(cx: &mut TestAppContext) {
    let world = World::new();
    let root = world.root(ZIP);
    let (ws, view, cx) = world.window(cx, &root);
    view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let panes = ws.update(cx, |ws, _| ws.pane_views());
    let shows = |cx: &mut VisualTestContext, names: &[&str]| {
        for pane in &panes {
            let same = |v: &Explorer| v.running.count() == 0 && view_names(v) == names;
            wait_until_ticking(cx, pane, &format!("{names:?}"), same);
        }
    };
    shows(cx, &["docs", "note.txt", "page.pdf"]);
    focus_list(&view, cx);

    cx.simulate_keystrokes("ctrl-shift-n");
    wait_until_ticking(cx, &view, "its name is asked", |v| v.renaming.is_some());
    cx.simulate_input("made");
    cx.simulate_keystrokes("enter");
    shows(cx, &["docs", "made", "note.txt", "page.pdf"]);
    cx.simulate_keystrokes("ctrl-z");
    let called = t!("ops.new_folder_name").into_owned();
    shows(cx, &["docs", &called, "note.txt", "page.pdf"]);
    cx.simulate_keystrokes("ctrl-z");
    shows(cx, &["docs", "note.txt", "page.pdf"]);

    view.update(cx, |v, cx| v.select_index(1, cx));
    cx.simulate_keystrokes("f2");
    cx.simulate_input("hello");
    cx.simulate_keystrokes("enter");
    shows(cx, &["docs", "hello.txt", "page.pdf"]);

    view.update(cx, |v, cx| v.select_index(1, cx));
    cx.simulate_keystrokes("delete");
    view.update(cx, |v, _| {
        let asked = v.confirm_title();
        assert_eq!(
            asked.as_deref(),
            Some(&*t!("recycle.confirm_purge_title")),
            "there is no Recycle Bin in a zip"
        );
    });
    cx.simulate_keystrokes("enter");
    shows(cx, &["docs", "page.pdf"]);
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
    assert!(world.shell.ops().is_empty());
}

/// Pasting adds to a zip, asks about names as any paste, and takes a text as a new file; what was
/// cut in it moves out.
#[gpui::test]
fn a_zip_takes_and_gives_what_is_pasted(cx: &mut TestAppContext) {
    let world = World::new();
    let from = new_files(&world);
    std::fs::write(from.join("note.txt"), "another").unwrap();
    let root = world.root(ZIP);
    let (_ws, view, cx) = world.window(cx, &root);
    focus_list(&view, cx);
    let copy = |names: &[&str]| {
        let files = ClipboardFiles {
            paths: names.iter().map(|name| from.join(name)).collect(),
            cut: false,
        };
        *world.shell.clipboard.lock() = Some((files, 0));
    };
    copy(&["sub", "note.txt"]);
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "asks about note.txt", |v| {
        v.conflict_rows()
            .is_some_and(|rows| rows.len() == 1 && rows[0].0 == "note.txt")
    });
    assert_eq!(held(&world, ZIP), expected(|_| {}), "nothing runs before");
    // Replace.
    cx.simulate_keystrokes("2 enter");
    wait_until_ticking(cx, &view, "pasted", |v| {
        v.running.count() == 0 && view_names(v).contains(&"sub".to_owned())
    });
    let pasted = expected(|held| {
        add(held, &[("note.txt", "another")]);
        add(held, &[("sub/", ""), ("sub/x.txt", "x")]);
    });
    assert_eq!(held(&world, ZIP), pasted);

    *world.shell.clipboard.lock() = None;
    *world.shell.clock.lock() = Some(NOW);
    *world.shell.data_clipboard.lock() = Some(ClipboardData::Text("some words".to_owned()));
    cx.simulate_keystrokes("ctrl-v");
    let name = "Pasted 2026-12-06 153012.txt";
    wait_until_ticking(cx, &view, "the text is a file", |v| {
        v.running.count() == 0 && selected_names(v) == [name]
    });
    assert_eq!(held(&world, ZIP)[name], "some words");
    *world.shell.data_clipboard.lock() = None;

    cx.simulate_keystrokes("ctrl-x");
    wait_shell_in(cx, "cut", || world.shell.clipboard_has_files());
    let out = world.folder("out");
    go(&view, cx, &out);
    cx.simulate_keystrokes("ctrl-v");
    wait_until_ticking(cx, &view, "it is here", |v| {
        v.running.count() == 0 && view_names(v) == [name]
    });
    assert_eq!(std::fs::read(out.join(name)).unwrap(), b"some words");
    assert_eq!(held(&world, ZIP), pasted);
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
}

/// "Replace" in the dialog, for a file in a folder both have: the folder merges, the file is
/// replaced, and the originals of the move go after that. The zip's files have dates here.
#[gpui::test]
fn a_folder_merges_into_a_zip_as_the_dialog_was_answered(cx: &mut TestAppContext) {
    let world = World::new();
    *world.shell.clock.lock() = Some(NOW);
    let from = world.folder("from").join("docs");
    std::fs::create_dir(&from).unwrap();
    std::fs::write(from.join("a.txt"), "newer").unwrap();
    std::fs::write(from.join("z.txt"), "z").unwrap();
    let root = world.root(ZIP);
    let (_ws, view, cx) = world.window(cx, &root);
    view.update(cx, |v, cx| {
        v.transfer_paths(vec![from.clone()], root.clone(), true, cx);
    });
    wait_until(cx, &view, "asks about a.txt alone", |v| {
        v.conflict_rows().is_some_and(|rows| {
            let [(name, replaceable, _)] = rows.as_slice() else {
                return false;
            };
            *replaceable && Path::new(name) == Path::new("docs").join("a.txt")
        })
    });
    cx.simulate_keystrokes("2 enter");
    wait_until_app(cx, &view, "moved", |_, cx| done(cx) == 1);
    let merged = expected(|held| {
        add(held, &[("docs/a.txt", "newer"), ("docs/z.txt", "z")]);
    });
    assert_eq!(held(&world, ZIP), merged);
    let originals = FileOp::Delete {
        paths: ["a.txt", "z.txt"].map(|name| from.join(name)).to_vec(),
        recycle: true,
    };
    assert_eq!(world.shell.ops(), [originals]);
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
}

/// A zip among the favorites takes what is let go on it, as its icon in the list does. An archive
/// that can't be changed takes nothing there either.
#[gpui::test]
fn files_are_dropped_on_a_zip_among_the_favorites(cx: &mut TestAppContext) {
    let world = World::new();
    std::fs::write(world.path("new.txt"), "new").unwrap();
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    let pinned = [PLAIN[1], ZIP].map(|name| world.path(name)).to_vec();
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    s.favorite_files.clone_from(&pinned);
                    s.pinned = pinned;
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    let names = view.update(cx, |v, _| view_names(v));
    let new = names.iter().position(|name| name == "new.txt").unwrap();
    let before = std::fs::read(world.path(PLAIN[1])).unwrap();
    for row in ["pin-row-0", "pin-row-1"] {
        assert_eq!(cx.update(|_, cx| done(cx)), 0, "nothing yet");
        start_row_drag(cx, &view, new);
        let at = cx
            .debug_bounds(row)
            .expect("the favorite is drawn")
            .center();
        move_to(cx, at);
        release_at(cx, at, gpui::Modifiers::none());
    }
    wait_until_app(cx, &view, "in it", |_, cx| done(cx) == 1);
    let all = expected(|held| add(held, &[("new.txt", "new")]));
    assert_eq!(held(&world, ZIP), all);
    assert_eq!(std::fs::read(world.path(PLAIN[1])).unwrap(), before);
    assert!(world.path("new.txt").exists(), "a copy");
    assert!(world.shell.ops().is_empty());
}

/// A zip's own row takes what is let go on it, into it (#1490); no other archive does, nor a zip
/// what it is itself.
#[gpui::test]
fn files_are_dropped_on_the_icon_of_a_zip(cx: &mut TestAppContext) {
    let world = World::new();
    std::fs::write(world.path("new.txt"), "new").unwrap();
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    let row = |cx: &mut VisualTestContext, name: &str| {
        let names = view.update(cx, |v, _| view_names(v));
        names.iter().position(|shown| shown == name).unwrap()
    };
    let dest = |cx: &mut VisualTestContext, name: &str| {
        let ix = row(cx, name);
        view.update(cx, |v, _| v.drop_dir_for_test(ix))
    };
    let root = world.root(ZIP);
    assert_eq!(dest(cx, ZIP), Some((root.clone(), true)));
    assert_eq!(dest(cx, PLAIN[1]), None);
    assert_eq!(dest(cx, "new.txt"), None);

    let (new, itself) = (row(cx, "new.txt"), row(cx, ZIP));
    let decide = |cx: &mut VisualTestContext, ix: usize, dest: &Path| {
        let dragged = DraggedFiles::from_list(view.downgrade(), ix);
        cx.update(|window, cx| {
            crate::explorer::decide_for_test(&dragged, ROW, Some(dest), window, cx).unwrap()
        })
    };
    let into = decide(cx, new, &root);
    assert!(into.accepts);
    assert_eq!(into.op, Op::Transfer(Transfer::Copy));
    assert!(!decide(cx, itself, &root).accepts, "not into itself");
    let fixed = decide(cx, new, &world.root(PLAIN[1]));
    assert!(!fixed.accepts);
    assert_eq!(fixed.label, Some(Label::FixedArchive));

    let dragged = DraggedFiles::from_list(view.downgrade(), new);
    cx.update(|window, cx| {
        crate::explorer::drop_for_test(&dragged, ROW, Some(root), window, cx);
    });
    wait_until_app(cx, &view, "in it", |_, cx| done(cx) == 1);
    let all = expected(|held| add(held, &[("new.txt", "new")]));
    assert_eq!(held(&world, ZIP), all);
    assert!(world.path("new.txt").exists(), "a copy");
}

/// "Move to new folder" in a zip, undone and done again: the folder comes and goes with it.
#[gpui::test]
fn items_move_into_a_new_folder_in_a_zip(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, &world.root(ZIP));
    right_click(&view, cx, Some(1));
    run_command(&view, cx, MenuCommand::MoveToNewFolder);
    let folder = t!("ops.new_folder_name").into_owned();
    let shows = |cx: &mut VisualTestContext, names: [&str; 3]| {
        wait_until_ticking(cx, &view, &format!("{names:?}"), |v| {
            v.running.count() == 0 && view_names(v) == names
        });
    };
    shows(cx, ["docs", &folder, "page.pdf"]);
    wait_until_ticking(cx, &view, "its name is asked", |v| v.renaming.is_some());
    cx.simulate_keystrokes("escape");
    focus_list(&view, cx);
    cx.simulate_keystrokes("ctrl-z");
    shows(cx, ["docs", "note.txt", "page.pdf"]);
    assert_eq!(held(&world, ZIP), expected(|_| {}));
    cx.simulate_keystrokes("ctrl-y");
    shows(cx, ["docs", &folder, "page.pdf"]);
    let there = held(&world, ZIP);
    assert_eq!(there[&format!("{folder}/note.txt")], "hello");
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
}
