// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Writing to phones and other portable devices through the remote shell (#737): copies and
//! moves in, out and on the device, against a fake device that behaves as one does. A moved
//! original goes only once its copy is whole, and what a device doesn't allow or has no room for
//! is refused before anything is written.

use super::*;
use crate::remote_shell::RemoteShell;
use crate::shell::OpProgress;
use arke_remote::RemoteError;
use arke_remote::mtp::{Access, Device, Object, Portable};
use arke_remote::testing_mtp::{FakeDevices, Node, Trip};

const PHONE: &str = "phone";
const DCIM: &str = "mtp://phone/Internal/DCIM";
const DOWNLOAD: &str = "mtp://phone/Internal/Download";

/// A phone with a photo in DCIM and an empty Download folder, set up as `devices` says, and the
/// shell over it; files here go in the folder of its own the guard deletes.
fn phone_as(devices: Arc<dyn Portable>) -> (Arc<FakeShell>, RemoteShell, tempfile::TempDir) {
    let dir = tempfile::Builder::new()
        .prefix("arke-app-phone-")
        .tempdir()
        .unwrap();
    let remotes = crate::remote_shell::test_remotes_with(devices, dir.path().join("cache"));
    let local = Arc::new(FakeShell::default());
    let shell = RemoteShell::new(Arc::clone(&local) as Arc<dyn Shell>, remotes);
    (local, shell, dir)
}

fn plugged() -> Arc<FakeDevices> {
    let devices = Arc::new(FakeDevices::default());
    devices.plug(
        PHONE,
        "Phone",
        Node::folder([(
            "Internal",
            Node::folder([
                ("DCIM", Node::folder([("a.jpg", Node::file(b"jpeg bytes"))])),
                ("Download", Node::folder([])),
            ]),
        )]),
    );
    devices
}

fn phone() -> (
    Arc<FakeDevices>,
    Arc<FakeShell>,
    RemoteShell,
    tempfile::TempDir,
) {
    let devices = plugged();
    let (local, shell, dir) = phone_as(Arc::clone(&devices) as Arc<dyn Portable>);
    (devices, local, shell, dir)
}

/// Runs `op` as a job does, after its conflicts were settled.
fn run(shell: &RemoteShell, op: &FileOp) -> Result<OpOutcome, ShellError> {
    shell
        .file_op_tracked(op, None, &Arc::new(OpProgress::default()))
        .0
}

/// A file here, holding `text`.
fn local_file(dir: &tempfile::TempDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn files_and_folders_are_copied_into_a_phone_whole() {
    let (devices, _local, shell, dir) = phone();
    let album = dir.path().join("album");
    std::fs::create_dir(&album).unwrap();
    std::fs::write(album.join("b.jpg"), "photo").unwrap();
    let a = local_file(&dir, "a.txt", "hello");
    let op = FileOp::Copy {
        sources: vec![a, album],
        dest: PathBuf::from(DOWNLOAD),
    };
    let result = run(&shell, &op);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    let download = devices.node(PHONE, "/Internal/Download").unwrap();
    assert_eq!(download.names(), ["a.txt", "album"]);
    let b = devices
        .node(PHONE, "/Internal/Download/album/b.jpg")
        .unwrap();
    assert_eq!(b.bytes(), Some(&b"photo"[..]));
}

/// The original goes to the Recycle Bin only once its copy on the phone is whole: a copy the
/// phone ends short is removed, and the original stays.
#[test]
fn a_move_into_a_phone_lets_the_original_go_only_once_its_copy_is_whole() {
    let (devices, local, shell, dir) = phone();
    let a = local_file(&dir, "a.txt", "0123456789");
    let op = FileOp::Move {
        sources: vec![a.clone()],
        dest: PathBuf::from(DOWNLOAD),
    };
    devices.trip(PHONE, 6, Trip::Short);
    let result = run(&shell, &op);
    assert!(
        matches!(result, Err(ShellError::Remote(RemoteError::Incomplete))),
        "{result:?}"
    );
    assert!(local.ops.lock().is_empty(), "the original stays");
    assert!(
        devices.node(PHONE, "/Internal/Download/a.txt").is_none(),
        "the short copy is gone"
    );
    let result = run(&shell, &op);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    let copy = devices.node(PHONE, "/Internal/Download/a.txt").unwrap();
    assert_eq!(copy.bytes(), Some(&b"0123456789"[..]));
    let recycled = FileOp::Delete {
        paths: vec![a],
        recycle: true,
    };
    assert_eq!(*local.ops.lock(), [recycled]);
}

/// What doesn't fit is refused before the phone is asked to write anything.
#[test]
fn what_does_not_fit_on_a_phone_is_refused_before_anything_is_written() {
    let (devices, _local, shell, dir) = phone();
    devices.set_access(
        PHONE,
        Access {
            free: Some(8),
            ..Access::ALL
        },
    );
    let op = FileOp::Copy {
        sources: vec![local_file(&dir, "a.txt", "0123456789")],
        dest: PathBuf::from(DOWNLOAD),
    };
    let result = run(&shell, &op);
    assert!(
        matches!(result, Err(ShellError::Remote(RemoteError::NoSpace))),
        "{result:?}"
    );
    assert!(devices.journal().is_empty(), "{:?}", devices.journal());
}

/// Which of copy in, delete, rename, new folder and move out a phone that allows `access`
/// refuses at once, before anything is asked or written.
fn refused(access: Access) -> [bool; 5] {
    let (devices, _local, shell, dir) = phone();
    devices.set_access(PHONE, access);
    let photo = PathBuf::from(DCIM).join("a.jpg");
    let ops = [
        FileOp::Copy {
            sources: vec![local_file(&dir, "a.txt", "x")],
            dest: PathBuf::from(DCIM),
        },
        FileOp::Delete {
            paths: vec![photo.clone()],
            recycle: false,
        },
        FileOp::Rename {
            path: photo.clone(),
            new_name: "b.jpg".into(),
        },
        FileOp::NewFolder {
            parent: PathBuf::from(DCIM),
            name: "new".into(),
        },
        FileOp::Move {
            sources: vec![photo],
            dest: dir.path().to_path_buf(),
        },
    ];
    let refused = ops.map(|op| shell.refuses(&op).is_some());
    assert!(devices.journal().is_empty(), "{:?}", devices.journal());
    refused
}

/// A phone, an iPhone or camera whose photos can only be deleted, and a locked card: each change
/// is refused at once where the device said it doesn't allow it (#737).
#[test]
fn what_a_phone_does_not_allow_is_refused_at_once() {
    assert_eq!(refused(Access::ALL), [false; 5]);
    let photos = Access {
        delete: true,
        ..Access::default()
    };
    assert_eq!(refused(photos), [true, false, true, true, false]);
    assert_eq!(refused(Access::default()), [true; 5]);
}

/// Replacing a file on a phone that gives no dates (a console in MTP mode, #2281): the file there
/// is told by its size, so the copy goes over it and nothing is left beside it, with a device that
/// can rename and with one that can't.
#[test]
fn replacing_a_file_on_a_phone_that_dates_nothing_works() {
    use crate::shell::{Landing, Placed, Seen, SettledOp};
    for renames in [true, false] {
        let devices = plugged();
        devices.set_undated(PHONE);
        devices.set_access(
            PHONE,
            Access {
                rename: renames,
                ..Access::ALL
            },
        );
        let dir = tempfile::Builder::new()
            .prefix("arke-app-phone-")
            .tempdir()
            .unwrap();
        let remotes = crate::remote_shell::test_remotes_with(
            Arc::clone(&devices) as Arc<dyn Portable>,
            dir.path().join("cache"),
        );
        let shell = RemoteShell::new(
            Arc::new(FakeShell::default()) as Arc<dyn Shell>,
            Arc::clone(&remotes),
        );
        // The hub learns what the device allows when it lists a folder.
        let folder = arke_core::remote::RemoteUrl::from_path(std::path::Path::new(DCIM)).unwrap();
        remotes.list(&folder).unwrap();
        let source = local_file(&dir, "a.jpg", "new photo");
        let target = PathBuf::from(DCIM).join("a.jpg");
        let op = FileOp::Copy {
            sources: vec![source.clone()],
            dest: PathBuf::from(DCIM),
        };
        let seen = Seen {
            path: target,
            size: b"jpeg bytes".len() as u64,
            modified: None,
        };
        let agreed = SettledOp {
            items: vec![Placed {
                source,
                folder: PathBuf::from(DCIM),
                landing: Landing::Replaces,
            }],
            replaced: vec![seen],
            ..SettledOp::plain(op)
        };
        let result = shell
            .file_op_settled(&agreed, None, &Arc::new(OpProgress::default()))
            .0;
        assert!(
            matches!(result, Ok(OpOutcome::Done)),
            "{renames}: {result:?}"
        );
        let dcim = devices.node(PHONE, "/Internal/DCIM").unwrap();
        assert_eq!(dcim.names(), ["a.jpg"], "{renames}: nothing beside it");
        let photo = devices.node(PHONE, "/Internal/DCIM/a.jpg").unwrap();
        assert_eq!(photo.bytes(), Some(&b"new photo"[..]), "{renames}");
    }
}

/// A phone whose files come out one byte short.
struct ShortReads(Arc<FakeDevices>);

impl Portable for ShortReads {
    fn devices(&self) -> arke_remote::RemoteResult<Vec<Device>> {
        self.0.devices()
    }
    fn list(&self, device: &str, path: &str) -> arke_remote::RemoteResult<Vec<Object>> {
        self.0.list(device, path)
    }
    fn stat(&self, device: &str, path: &str) -> arke_remote::RemoteResult<Object> {
        self.0.stat(device, path)
    }
    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn std::io::Write,
        max: u64,
        sink: &dyn arke_remote::TransferSink,
    ) -> arke_remote::RemoteResult<u64> {
        let mut bytes = Vec::new();
        self.0.read(device, path, &mut bytes, max, sink)?;
        bytes.pop();
        out.write_all(&bytes)?;
        Ok(bytes.len() as u64)
    }
    fn access(&self, device: &str, path: &str) -> arke_remote::RemoteResult<Access> {
        self.0.access(device, path)
    }
    fn delete(&self, device: &str, path: &str) -> arke_remote::RemoteResult<()> {
        self.0.delete(device, path)
    }
}

/// Cut on the phone and pasted here: the phone's file goes only once the copy here is whole. One
/// that comes out short is removed, and the phone keeps its file.
#[test]
fn a_move_off_a_phone_lets_the_original_go_only_once_its_copy_is_whole() {
    let devices = plugged();
    let (_local, shell, dir) = phone_as(Arc::new(ShortReads(Arc::clone(&devices))));
    let op = FileOp::Move {
        sources: vec![PathBuf::from(DCIM).join("a.jpg")],
        dest: dir.path().to_path_buf(),
    };
    let result = run(&shell, &op);
    assert!(
        matches!(result, Err(ShellError::Remote(RemoteError::Incomplete))),
        "{result:?}"
    );
    assert!(!dir.path().join("a.jpg").exists(), "the short copy is gone");
    assert!(devices.node(PHONE, "/Internal/DCIM/a.jpg").is_some());

    let (devices, _local, shell, dir) = phone();
    let op = FileOp::Move {
        sources: vec![PathBuf::from(DCIM).join("a.jpg")],
        dest: dir.path().to_path_buf(),
    };
    let result = run(&shell, &op);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    assert_eq!(
        std::fs::read(dir.path().join("a.jpg")).unwrap(),
        b"jpeg bytes"
    );
    assert!(devices.node(PHONE, "/Internal/DCIM/a.jpg").is_none());
}

/// Copies and moves between a phone's folders, and renames, new folders and deletes on it.
/// `own`: the phone moves items itself; otherwise that goes by way of the PC, as every copy does.
/// Returns the phone's journal.
fn change_on_phone(own: bool) -> Vec<String> {
    let (devices, _local, shell, _dir) = phone();
    devices.set_access(
        PHONE,
        Access {
            moves: own,
            ..Access::ALL
        },
    );
    let photo = PathBuf::from(DCIM).join("a.jpg");
    let ops = [
        FileOp::Copy {
            sources: vec![photo.clone()],
            dest: PathBuf::from(DOWNLOAD),
        },
        FileOp::NewFolder {
            parent: PathBuf::from("mtp://phone/Internal"),
            name: "Moved".into(),
        },
        FileOp::Move {
            sources: vec![PathBuf::from(DOWNLOAD).join("a.jpg")],
            dest: PathBuf::from("mtp://phone/Internal/Moved"),
        },
        FileOp::Rename {
            path: photo,
            new_name: "beach.jpg".into(),
        },
        FileOp::Delete {
            paths: vec![PathBuf::from(DOWNLOAD)],
            recycle: false,
        },
    ];
    for op in &ops {
        let result = run(&shell, op);
        assert!(matches!(result, Ok(OpOutcome::Done)), "{op:?}: {result:?}");
    }
    let internal = devices.node(PHONE, "/Internal").unwrap();
    assert_eq!(internal.names(), ["DCIM", "Moved"]);
    let dcim = devices.node(PHONE, "/Internal/DCIM").unwrap();
    assert_eq!(dcim.names(), ["beach.jpg"]);
    let moved = devices.node(PHONE, "/Internal/Moved/a.jpg").unwrap();
    assert_eq!(moved.bytes(), Some(&b"jpeg bytes"[..]));
    devices.journal()
}

#[test]
fn moves_on_a_phone_are_its_own_where_it_has_them() {
    let journal = change_on_phone(true);
    assert!(
        journal.contains(&"move /Internal/Download/a.jpg -> /Internal/Moved".to_owned()),
        "{journal:?}"
    );
    let writes: Vec<_> = journal.iter().filter(|l| l.starts_with("write ")).collect();
    assert_eq!(
        writes,
        ["write /Internal/Download/a.jpg"],
        "the copy, by way of the PC"
    );
}

#[test]
fn moves_on_a_phone_without_them_go_by_way_of_the_pc() {
    let journal = change_on_phone(false);
    assert!(
        !journal.iter().any(|l| l.starts_with("move ")),
        "{journal:?}"
    );
    assert!(
        journal.contains(&"write /Internal/Moved/a.jpg".to_owned()),
        "{journal:?}"
    );
    assert!(
        journal.contains(&"delete /Internal/Download/a.jpg".to_owned()),
        "{journal:?}"
    );
}
