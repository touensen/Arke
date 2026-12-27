// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: what comes out of an archive, with real archives in a real folder under %TEMP% and
//! the service that reads them ([`arke_core::archive_service`]), as the app has it. The system is
//! a [`FakeShell`], which must get copies on the disk and never a place in an archive.
//!
//! Nothing here encrypts anything, since anti-ransomware tools quarantine a test process that
//! does: the protected archives are copies of ones made with 7-Zip (password "secret", holding
//! `a.txt`).

use std::io::Write as _;

use super::screen::{self, Screen};
use super::*;
use crate::explorer::PreviewBody;
use crate::remote_shell::RemoteShell;
use crate::settings::SettingsStore;
use crate::shelf::ShelfStore;
use crate::shell::{Landing, Placed, Seen, SettledOp, Undo};
use arke_core::archive_path::ArchivePath;
use arke_core::archive_service::{ArchiveConfig, Archives};
use arke_remote::Remotes;

/// What the plain archives hold.
pub(super) const FILES: [(&str, &[u8]); 4] = [
    ("docs/a.txt", b"first"),
    ("docs/deep/b.txt", b"second"),
    ("note.txt", b"hello"),
    ("page.pdf", b"%PDF-1.4"),
];

/// Both ways an archive is read: a zip file by file, any other from its start.
pub(super) const PLAIN: [&str; 2] = ["pack.zip", "pack.tar.gz"];

pub(super) struct World {
    pub(super) dir: tempfile::TempDir,
    pub(super) shell: Arc<FakeShell>,
    pub(super) remotes: Arc<Remotes>,
}

impl World {
    pub(super) fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("arke-archive-out-")
            .tempdir()
            .unwrap();
        make_zip(&dir.path().join(PLAIN[0]));
        make_tar_gz(&dir.path().join(PLAIN[1]));
        for name in ["aes.zip", "aes.7z"] {
            let from = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../core/src/archive/tests/fixtures")
                .join(name);
            std::fs::copy(from, dir.path().join(name)).unwrap();
        }
        let cache = dir.path().join("cache");
        let devices = Arc::new(arke_remote::mtp::NoDevices);
        Self {
            remotes: crate::remote_shell::test_remotes_with(devices, cache),
            shell: Arc::default(),
            dir,
        }
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// An empty folder.
    pub(super) fn folder(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir(&path).unwrap();
        path
    }

    /// The top of archive `name`, as a folder.
    pub(super) fn root(&self, name: &str) -> PathBuf {
        let root = ArchivePath::new(&self.path(name), "").unwrap();
        root.to_path()
    }

    /// The service without anybody to ask for a password. Items have a date once the shell has a
    /// clock, as in a window.
    pub(super) fn archives(&self) -> Arc<Archives> {
        let shell = Arc::clone(&self.shell);
        Archives::new(ArchiveConfig {
            cache_dir: self.remotes.cache_dir().to_path_buf(),
            decode_legacy: Box::new(|bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned()),
            local_time: Box::new(move |time| shell.local_parts(time)),
            keep_for: Duration::from_secs(600),
        })
    }

    /// What keeps the system from places in archives.
    pub(super) fn system(&self) -> RemoteShell {
        let shell: Arc<FakeShell> = Arc::clone(&self.shell);
        RemoteShell::new(shell, Arc::clone(&self.remotes)).with_archives(self.archives())
    }

    /// A window on `start`, with everything behind it as in the app.
    pub(super) fn window<'a>(
        &self,
        cx: &'a mut TestAppContext,
        start: &Path,
    ) -> (
        Entity<Workspace>,
        Entity<Explorer>,
        &'a mut VisualTestContext,
    ) {
        let (fake, system): (Arc<FakeShell>, Arc<FakeShell>) =
            (Arc::clone(&self.shell), Arc::clone(&self.shell));
        let archives = cx.update(|cx| crate::remote_shell::start_archives(fake, &self.remotes, cx));
        let listed: Arc<Archives> = Arc::clone(&archives);
        let disk = Arc::new(arke_core::RealFs);
        let fs = arke_remote::RoutingFs::new(disk, Arc::clone(&self.remotes));
        let shell = RemoteShell::new(system, Arc::clone(&self.remotes));
        let services = Services {
            fs: Arc::new(fs.with_archives(listed)),
            shell: Arc::new(shell.with_archives(archives)),
            remotes: Arc::clone(&self.remotes),
        };
        let (ws, cx) = setup_workspace_services(cx, services, start.to_path_buf());
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        cx.simulate_resize(gpui::size(gpui::px(1500.), gpui::px(800.)));
        wait_until(cx, &view, "the window opens", loaded(&text(start)));
        (ws, view, cx)
    }

    /// The copies in the cache that the system was given to open.
    fn opened(&self) -> Vec<PathBuf> {
        let opened = self.shell.opened.lock().clone();
        for path in &opened {
            assert!(path.starts_with(self.remotes.cache_dir()), "{path:?}");
        }
        opened
    }
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

fn make_zip(path: &Path) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, body) in FILES {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
}

fn make_tar_gz(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let packed = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut tar = tar::Builder::new(packed);
    for (name, body) in FILES {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, name, body).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
}

/// How many jobs the operation center has that ended well.
pub(super) fn done(cx: &App) -> usize {
    crate::op_center::OpCenter::jobs(cx)
        .iter()
        .filter(|job| matches!(job.state, crate::op_center::JobState::Done { .. }))
        .count()
}

pub(super) fn go(view: &Entity<Explorer>, cx: &mut VisualTestContext, place: &Path) {
    view.update(cx, |v, cx| {
        v.navigate(place.to_path_buf(), NavKind::New, cx);
    });
    wait_until(cx, view, "the folder opens", loaded(&text(place)));
}

/// `docs` and what is in it, and `note.txt`, as [`FILES`] has them.
fn assert_unpacked(folder: &Path) {
    for (name, body) in &FILES[..3] {
        let read = std::fs::read(folder.join(name)).unwrap();
        assert_eq!(&read, body, "{name}");
    }
}

/// Dropping on a folder, pasting and "Copy to other pane" are one operation: each item lands where
/// it was let go, with the progress of any copy, and the system is told nothing.
#[gpui::test]
fn items_are_copied_out_of_an_archive(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    for (n, archive) in PLAIN.into_iter().enumerate() {
        let root = world.root(archive);
        go(&view, cx, &root);
        let out = world.folder(&format!("out-{n}"));
        let sources = ["docs", "note.txt"].map(|name| root.join(name)).to_vec();
        view.update(cx, |v, cx| {
            v.transfer_paths(sources, out.clone(), false, cx);
        });
        wait_until_app(cx, &view, "copied", |_, cx| done(cx) == n + 1);
        assert_unpacked(&out);
        assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
    }
    assert!(world.shell.ops().is_empty() && world.shell.settled.lock().is_empty());
}

#[gpui::test]
fn the_shelf_copies_out_of_an_archive(cx: &mut TestAppContext) {
    let world = World::new();
    let out = world.folder("out");
    let (_ws, view, cx) = world.window(cx, &out);
    let root = world.root(PLAIN[0]);
    cx.update(|_, cx| {
        ShelfStore::global(cx).update(cx, |shelf, cx| {
            shelf.clear(cx);
            shelf.add(
                [(root.join("docs"), true), (root.join("note.txt"), false)],
                cx,
            );
        });
    });
    view.update(cx, |v, cx| whole_shelf_to_here(v, false, cx));
    wait_until_app(cx, &view, "copied", |_, cx| done(cx) == 1);
    assert_unpacked(&out);
}

/// Copies a file with its date, as the copy engine does and [`std::fs::copy`] doesn't everywhere.
fn copy_dated(from: &Path, to: &Path) {
    std::fs::copy(from, to).unwrap();
    let modified = std::fs::metadata(from).unwrap().modified().unwrap();
    let copy = std::fs::File::options().write(true).open(to).unwrap();
    copy.set_modified(modified).unwrap();
}

/// Has the administrator's step copy what it is given, which it gets to do only with copies.
/// Returns the sources it was given.
fn copy_as_admin(world: &World) -> Arc<parking_lot::Mutex<Vec<PathBuf>>> {
    world.shell.elevation.store(true, Ordering::Relaxed);
    let copied = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = Arc::clone(&copied);
    *world.shell.on_elevated.lock() = Some(Box::new(move |op| {
        let FileOp::Copy { sources, dest } = op else {
            panic!("only copies: {op:?}");
        };
        for source in sources {
            // One of them may be a folder.
            let files = if source.is_dir() {
                vec![source.join("a.txt"), source.join("deep").join("b.txt")]
            } else {
                vec![source.clone()]
            };
            for file in files {
                let to = dest.join(file.strip_prefix(source.parent().unwrap()).unwrap());
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                copy_dated(&file, &to);
            }
        }
        seen.lock().extend(sources.iter().cloned());
    }));
    copied
}

/// The files in the zip [`PLAIN`] starts with.
fn zipped(world: &World) -> Vec<String> {
    let zip = std::fs::File::open(world.path(PLAIN[0])).unwrap();
    let zip = zip::ZipArchive::new(zip).unwrap();
    let mut names: Vec<String> = zip
        .file_names()
        .map(|name| name.unwrap().into_owned())
        .filter(|name| !name.ends_with('/'))
        .collect();
    names.sort_unstable();
    names
}

/// Copying out into a folder only administrators may change asks before anything is taken out.
/// After Continue the items are taken out as the user, into a folder of Arke's own that goes
/// again, and only copied from there as administrator.
#[gpui::test]
fn copying_out_into_a_locked_folder_asks_first(cx: &mut TestAppContext) {
    use crate::op_center::OpCenter;
    let world = World::new();
    let copied = copy_as_admin(&world);
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    for (n, archive) in PLAIN.into_iter().enumerate() {
        let root = world.root(archive);
        go(&view, cx, &root);
        let out = world.folder(&format!("locked-{n}"));
        world.shell.locked_folders.lock().push((out.clone(), false));
        let sources = ["docs", "note.txt"].map(|name| root.join(name)).to_vec();
        view.update(cx, |v, cx| {
            v.transfer_paths(sources, out.clone(), false, cx);
        });
        wait_until_app(cx, &view, "the card asks", |_, cx| {
            OpCenter::jobs(cx)
                .last()
                .is_some_and(|job| job.admin.is_some())
        });
        let empty = std::fs::read_dir(&out).unwrap().next().is_none();
        assert!(empty, "nothing was taken out yet");
        assert_eq!(view.update(cx, |v, _| v.error.clone()), None);

        let job = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().id);
        view.update(cx, |v, cx| v.continue_admin(job, cx));
        wait_until_app(cx, &view, "copied", |_, cx| done(cx) == n + 1);
        assert_unpacked(&out);
        let staged = std::mem::take(&mut *copied.lock());
        assert_eq!(staged.len(), 2);
        for path in staged {
            assert!(path.starts_with(world.remotes.cache_dir()), "{path:?}");
            assert!(!path.exists(), "it is gone again: {path:?}");
        }
    }
}

/// A move out asks in the same way. A "no" leaves the zip as it is; after Continue the items are
/// in place and gone from the zip, with nothing to undo.
#[gpui::test]
fn moving_out_into_a_locked_folder_asks_first(cx: &mut TestAppContext) {
    use crate::op_center::{AdminPhase, OpCenter};
    let world = World::new();
    let copied = copy_as_admin(&world);
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    let root = world.root(PLAIN[0]);
    go(&view, cx, &root);
    let out = world.folder("locked");
    world.shell.locked_folders.lock().push((out.clone(), false));
    let before = zipped(&world);
    let sources = ["docs", "note.txt"].map(|name| root.join(name)).to_vec();
    view.update(cx, |v, cx| {
        v.transfer_paths(sources, out.clone(), true, cx);
    });
    let phase = |cx: &App| {
        let jobs = OpCenter::jobs(cx);
        jobs.last()
            .and_then(|job| job.admin.as_ref().map(|ask| ask.phase))
    };
    wait_until_app(cx, &view, "the card asks", |_, cx| {
        phase(cx) == Some(AdminPhase::Asking)
    });
    assert!(std::fs::read_dir(&out).unwrap().next().is_none());
    assert_eq!(zipped(&world), before);

    let job = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().id);
    world.shell.refuse_elevation.store(true, Ordering::Relaxed);
    view.update(cx, |v, cx| v.continue_admin(job, cx));
    wait_until_app(cx, &view, "answered no", |_, cx| {
        phase(cx) == Some(AdminPhase::NotApproved)
    });
    assert_eq!(zipped(&world), before);

    world.shell.refuse_elevation.store(false, Ordering::Relaxed);
    view.update(cx, |v, cx| v.continue_admin(job, cx));
    wait_until_app(cx, &view, "moved", |_, cx| done(cx) == 1);
    assert_unpacked(&out);
    assert_eq!(zipped(&world), ["page.pdf"]);
    let undo = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().undo);
    assert_eq!(undo, None);
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
    let staged = std::mem::take(&mut *copied.lock());
    for path in staged {
        assert!(!path.exists(), "it is gone again: {path:?}");
    }
}

/// The administrator's step gets a file of the item's name, and only ever copies: for a move too,
/// after which only what got there leaves the zip.
#[test]
fn only_copies_come_out_as_administrator() {
    let world = World::new();
    let system = world.system();
    let out = world.folder("out");
    let root = world.root(PLAIN[0]);
    let source = root.join("note.txt");
    let copy = SettledOp::unchecked(FileOp::Copy {
        sources: vec![source.clone()],
        dest: out.clone(),
    });
    let moving = SettledOp::unchecked(FileOp::Move {
        sources: vec![source, root.join("page.pdf")],
        dest: out.clone(),
    });
    let progress = Arc::default();
    let result = system.file_op_elevated(&copy, None, &progress);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    let ran = world.shell.elevated.lock().pop().expect("it ran");
    assert_eq!(ran.items[0].source.file_name().unwrap(), "note.txt");

    // Told that all is done, with nothing there.
    let before = zipped(&world);
    let result = system.file_op_elevated(&moving, None, &progress);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    let ran = world.shell.elevated.lock().pop().expect("it ran");
    assert!(matches!(ran.op, FileOp::Copy { .. }), "{:?}", ran.op);
    assert_eq!(zipped(&world), before);

    // One of the two gets there.
    *world.shell.on_elevated.lock() = Some(Box::new(|op| {
        let FileOp::Copy { sources, dest } = op else {
            panic!("only copies: {op:?}");
        };
        copy_dated(&sources[0], &dest.join("note.txt"));
    }));
    let result = system.file_op_elevated(&moving, None, &progress);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    assert_eq!(
        zipped(&world),
        ["docs/a.txt", "docs/deep/b.txt", "page.pdf"]
    );
    assert_eq!(std::fs::read(out.join("note.txt")).unwrap(), b"hello");
}

/// A move out of a zip that can't be changed doesn't ask: it couldn't end as a move.
#[test]
fn a_move_out_of_a_read_only_zip_asks_for_nothing() {
    let world = World::new();
    world.shell.elevation.store(true, Ordering::Relaxed);
    let system = world.system();
    let out = world.folder("out");
    world.shell.locked_folders.lock().push((out.clone(), false));
    let moving = FileOp::Move {
        sources: vec![world.root(PLAIN[0]).join("note.txt")],
        dest: out.clone(),
    };
    let progress = Arc::default();
    let zip = world.path(PLAIN[0]);
    let writable = std::fs::metadata(&zip).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&zip, read_only).unwrap();
    let (result, undo) = system.file_op_tracked(&moving, None, &progress);
    std::fs::set_permissions(&zip, writable).unwrap();
    assert!(matches!(result, Err(ShellError::Taken(_))), "{result:?}");
    assert!(undo.is_none());
    assert!(std::fs::read_dir(&out).unwrap().next().is_none());

    // One that can be changed is refused for the folder, which is what asks.
    let (result, _) = system.file_op_tracked(&moving, None, &progress);
    assert!(matches!(result, Err(ShellError::Io(_))), "{result:?}");
    assert!(std::fs::read_dir(&out).unwrap().next().is_none());
}

/// A file that has the name already is replaced only when the user chose that for this file, and a
/// copy that isn't settled leaves it as it is.
#[test]
fn a_file_is_replaced_only_as_agreed() {
    let world = World::new();
    let system = world.system();
    let out = world.folder("out");
    let target = out.join("note.txt");
    std::fs::write(&target, "mine").unwrap();
    let source = world.root(PLAIN[1]).join("note.txt");
    let op = FileOp::Copy {
        sources: vec![source.clone()],
        dest: out.clone(),
    };
    let progress = Arc::default();

    let refused = system.file_op_tracked(&op, None, &progress);
    let Err(ShellError::Items { failed }) = refused.0 else {
        panic!("{:?}", refused.0);
    };
    assert_eq!(failed[0].reason, FailReason::NameTaken);
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");

    let seen = std::fs::metadata(&target).unwrap();
    let agreed = SettledOp {
        items: vec![Placed {
            source,
            folder: out.clone(),
            landing: Landing::Replaces,
        }],
        replaced: vec![Seen {
            path: target.clone(),
            size: seen.len(),
            modified: seen.modified().ok(),
        }],
        ..SettledOp::plain(op)
    };
    let (result, undo) = system.file_op_settled(&agreed, None, &progress);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    assert!(undo.is_none(), "what was there is gone");
    assert_eq!(std::fs::read(&target).unwrap(), b"hello");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "nothing else");

    // Next to it, under another name, it can be undone.
    let beside = SettledOp {
        items: vec![Placed {
            landing: Landing::Renamed("other.txt".into()),
            ..agreed.items[0].clone()
        }],
        ..SettledOp::plain(agreed.op)
    };
    let (_, undo) = system.file_op_settled(&beside, None, &progress);
    let Some(Undo::Remove(made)) = undo else {
        panic!("{undo:?}");
    };
    assert_eq!(made, [out.join("other.txt")]);
}

/// A program gets a copy, told once that it is one; several files are unpacked together.
#[gpui::test]
fn files_open_as_copies(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, &world.root(PLAIN[1]));
    let open = |cx: &mut VisualTestContext, names: &[&str]| {
        view.update(cx, |v, _| {
            v.notice.text = None;
            let names = names.iter().map(|name| Arc::<str>::from(*name));
            v.selection.select_names(names);
        });
        cx.simulate_keystrokes("enter");
    };
    click_drawn(cx, "name:note.txt");
    open(cx, &["note.txt"]);
    wait_until(cx, &view, "said that it is a copy", |v| {
        v.notice.text == Some(t!("archive.opened_copy").into_owned())
    });
    let opened = world.opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].file_name().unwrap(), "note.txt");
    assert_eq!(std::fs::read(&opened[0]).unwrap(), b"hello");

    open(cx, &["note.txt", "page.pdf"]);
    wait_shell_in(cx, "both open", || world.opened().len() == 3);
    let again = world.opened();
    assert!(again[1..].contains(&opened[0]), "the same copy: {again:?}");
    for _ in 0..10 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    view.update(cx, |v, _| {
        assert_eq!((&v.notice.text, &v.error), (&None, &None), "said once");
    });
}

/// An archive in an archive opens as any archive does, and its items come out of it too.
#[gpui::test]
fn an_archive_in_an_archive_opens_as_a_folder(cx: &mut TestAppContext) {
    let world = World::new();
    world.shell.folder_types.lock().push("zip");
    let outer = world.path("box.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&outer).unwrap());
    zip.start_file("inner.zip", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&std::fs::read(world.path(PLAIN[0])).unwrap())
        .unwrap();
    zip.finish().unwrap();
    let root = ArchivePath::new(&outer, "inner.zip").unwrap();
    let inner = root.enter().unwrap().to_path();

    let (_ws, view, cx) = world.window(cx, &world.root("box.zip"));
    click_drawn(cx, "name:inner.zip");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "into it", loaded(&text(&inner)));
    let out = world.folder("out");
    let sources = ["docs", "note.txt"].map(|name| inner.join(name)).to_vec();
    view.update(cx, |v, cx| {
        v.transfer_paths(sources, out.clone(), false, cx);
    });
    wait_until_app(cx, &view, "copied", |_, cx| done(cx) == 1);
    assert_unpacked(&out);
    assert!(world.opened().is_empty());
}

/// Items in an archive are zipped into the folder the archive is in, under a name that is free
/// there, and named as the archive is.
#[gpui::test]
fn compressing_in_an_archive_makes_the_zip_beside_it(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, &world.root(PLAIN[0]));
    view.update(cx, |v, _| {
        let names = ["docs", "note.txt"].map(Arc::<str>::from);
        v.selection.select_names(names);
    });
    let row = view.update(cx, |v, _| view_names(v).iter().position(|n| n == "docs"));
    right_click(&view, cx, row);
    run_command(&view, cx, MenuCommand::Compress);
    wait_until(cx, &view, "compressed", |v| v.archives.jobs.is_empty());
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
    let made = std::fs::File::open(world.path("pack (2).zip")).unwrap();
    let made = zip::ZipArchive::new(made).unwrap();
    let mut names: Vec<String> = made
        .file_names()
        .map(|name| name.unwrap().into_owned())
        .filter(|name| !name.ends_with('/'))
        .collect();
    names.sort_unstable();
    // Not `page.pdf`, which wasn't selected.
    assert_eq!(names, ["docs/a.txt", "docs/deep/b.txt", "note.txt"]);
}

/// What the system draws from a file gets one: the copy, also for the next page.
#[gpui::test]
fn previews_that_need_a_file_unpack_it(cx: &mut TestAppContext) {
    let world = World::new();
    let (_ws, view, cx) = world.window(cx, &world.root(PLAIN[1]));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| s.preview_pane = true, cx);
        });
    });
    click_drawn(cx, "name:page.pdf");
    wait_until_app(cx, &view, "the page shows", |v, cx| {
        let shown = v.preview.read(cx).shown();
        shown.is_some_and(|preview| matches!(preview.body, PreviewBody::Pdf(_)))
    });
    let renders = world.shell.pdf_renders.lock().clone();
    assert!(!renders.is_empty());
    for (path, ..) in renders {
        assert!(path.starts_with(world.remotes.cache_dir()), "{path:?}");
        assert_eq!(std::fs::read(path).unwrap(), FILES[3].1);
    }
}

/// Waits until the window asks for a password, or doesn't any more.
fn wait_asks(ws: &Entity<Workspace>, cx: &mut VisualTestContext, asks: bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if ws.update(cx, |ws, _| ws.archive_password_for_test().is_some()) == asks {
            return;
        }
        assert!(Instant::now() < deadline, "asks for a password: {asks}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn answer(cx: &mut VisualTestContext, password: &str) {
    cx.simulate_input(password);
    cx.simulate_keystrokes("enter");
}

/// The question comes when something is taken out, not for a preview by itself: that says that a
/// password is needed. A wrong one asks again, cancelling leaves things as they were, and the
/// right one is asked for once.
#[gpui::test]
fn a_password_is_asked_for_when_something_is_taken_out(cx: &mut TestAppContext) {
    let world = World::new();
    let (ws, view, cx) = world.window(cx, &world.root("aes.zip"));
    screen::connect(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| s.preview_pane = true, cx);
        });
    });
    click_drawn(cx, "name:a.txt");
    let locked = |v: &Explorer, cx: &App| {
        let shown = v.preview.read(cx).shown();
        shown.is_some_and(|preview| matches!(preview.body, PreviewBody::Locked))
    };
    wait_until_app(cx, &view, "the preview says it is locked", locked);
    wait_asks(&ws, cx, false);

    // Its button asks.
    screen::click(cx, &t!("archive_password.title"));
    wait_asks(&ws, cx, true);
    answer(cx, "guess");
    let deadline = Instant::now() + Duration::from_secs(20);
    let wrong = t!("archive_password.wrong");
    while Screen::read(cx).find(&wrong).is_none() {
        assert!(Instant::now() < deadline, "asked again, as it was wrong");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.dispatch_action(crate::archive_password::ArchivePasswordCancel);
    wait_asks(&ws, cx, false);
    view.update(cx, |v, cx| {
        assert_eq!(v.error, None);
        assert!(locked(v, cx));
    });

    // Opening it does too, and with the right one the preview goes on as well.
    cx.simulate_keystrokes("enter");
    wait_asks(&ws, cx, true);
    assert!(world.opened().is_empty());
    answer(cx, "secret");
    wait_shell_in(cx, "it opens", || world.opened().len() == 1);
    wait_until_app(cx, &view, "the preview goes on", |v, cx| {
        let shown = v.preview.read(cx).shown();
        shown.is_some_and(|preview| matches!(preview.body, PreviewBody::Text { .. }))
    });
    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "nothing is asked again", || world.opened().len() == 2);
    wait_asks(&ws, cx, false);
}

/// An archive whose names are encrypted asks on entering it. Cancelled, the pane stays where it is.
#[gpui::test]
fn entering_an_archive_with_hidden_names_asks_for_its_password(cx: &mut TestAppContext) {
    let world = World::new();
    let (ws, view, cx) = world.window(cx, world.dir.path());
    let root = world.root("aes.7z");
    let enter = |cx: &mut VisualTestContext| {
        view.update(cx, |v, cx| v.navigate(root.clone(), NavKind::New, cx));
        wait_asks(&ws, cx, true);
    };
    assert!(view.update(cx, |v, _| v.folder_buttons().1));
    enter(cx);
    let offers_folder = view.update(cx, |v, _| v.folder_buttons().1);
    assert!(!offers_folder, "a .7z takes no new folder, opened or not");
    cx.dispatch_action(crate::archive_password::ArchivePasswordCancel);
    wait_asks(&ws, cx, false);
    let here = text(world.dir.path());
    wait_until(cx, &view, "still where it was", loaded(&here));
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);

    enter(cx);
    answer(cx, "secret");
    wait_until(cx, &view, "it opens", loaded(&text(&root)));
    assert_eq!(view.update(cx, |v, _| view_names(v)), ["a.txt"]);
}

/// What another program does with files copied in an archive: it reads what they are called, then
/// their bytes, in whatever order it likes.
#[test]
fn other_programs_read_files_out_of_an_archive() {
    let world = World::new();
    let system = world.system();
    for archive in PLAIN {
        let root = world.root(archive);
        let files = ClipboardFiles {
            paths: vec![root.join("docs"), root.join("note.txt")],
            cut: false,
        };
        system.set_clipboard_files(&files).unwrap();
        // Inside Arke a paste takes the originals.
        let (inside, _) = system.clipboard_files().unwrap().unwrap();
        assert_eq!(inside, files);
        let (items, _) = world.shell.remote_clipboard.lock().take().unwrap();
        let listing = items.listing().unwrap();
        let mut names: Vec<&str> = listing.items.iter().map(|i| i.rel.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "docs",
                r"docs\a.txt",
                r"docs\deep",
                r"docs\deep\b.txt",
                "note.txt",
            ]
        );
        // The last one first.
        for (n, item) in listing.items.iter().enumerate().rev() {
            if item.url.is_none() {
                continue;
            }
            let mut read = Vec::new();
            items
                .send(&listing, n, &mut read, &arke_remote::NoProgress)
                .unwrap();
            let name = item.rel.replace('\\', "/");
            let held = FILES.iter().find(|(held, _)| *held == name).unwrap();
            assert_eq!(read, held.1, "{archive}: {name}");
        }

        let cut = ClipboardFiles { cut: true, ..files };
        let cut = system.set_clipboard_files(&cut);
        assert_eq!(cut.is_ok(), archive == PLAIN[0], "only a zip gives it up");
    }
    // What was unpacked for them goes with them.
    let staged = world.remotes.cache_dir().join("staged");
    let left = || std::fs::read_dir(&staged).map_or(0, Iterator::count);
    let deadline = Instant::now() + Duration::from_secs(20);
    while left() > 0 {
        assert!(Instant::now() < deadline, "{} folders left", left());
        std::thread::sleep(Duration::from_millis(5));
    }
}
