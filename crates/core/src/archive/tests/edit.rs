// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Changing a zip (`change_zip`, #515, #1490): what is asked for and nothing else, with every other
//! entry the same bytes as before, and the original as it was whenever something goes wrong.
//!
//! Nothing is encrypted on the disk here (see `formats.rs`): the protected zips are the fixtures,
//! copied, and adding to one is tried in memory.

use super::super::edit::ROOM_LEFT;
use super::super::records::{Central, Directory, Tail};
use super::formats::{body, fixture};
use super::tree::{noise, paths, replaced, tree_of, try_tree};
use super::*;

fn change_opts(cancel: &AtomicBool) -> ChangeOptions<'_> {
    ChangeOptions {
        cancel,
        progress: &|_| {},
        decode_legacy: &fake_big5,
        local_time: &dates::east_of_utc,
        password: None,
    }
}

fn change(path: &Path, changes: &[ZipChange]) -> Result<ChangeSummary, ArchiveError> {
    let cancel = AtomicBool::new(false);
    let listed = ArchiveStamp::of(path).unwrap();
    change_zip(path, listed, changes, &change_opts(&cancel))
}

fn add(from: &Path, to: &str, clash: Clash) -> ZipChange {
    ZipChange::Add {
        from: from.to_path_buf(),
        to: to.to_owned(),
        clash,
    }
}

fn rename(from: &str, to: &str) -> ZipChange {
    ZipChange::Move {
        from: from.to_owned(),
        to: to.to_owned(),
        clash: Clash::Fail,
    }
}

fn delete(path: &str) -> ZipChange {
    ZipChange::Delete {
        path: path.to_owned(),
    }
}

fn new_folder(path: &str) -> ZipChange {
    ZipChange::NewFolder {
        path: path.to_owned(),
    }
}

/// An entry as it is in the file: its name, everything from its local header on, and its record
/// in the directory, but for the place it points to.
#[derive(Debug, PartialEq, Eq)]
struct Raw {
    name: Vec<u8>,
    bytes: Vec<u8>,
    record: Vec<u8>,
}

fn raw_entries(path: &Path) -> Vec<Raw> {
    let bytes = fs::read(path).unwrap();
    let zip = zip::ZipArchive::new(io::Cursor::new(&bytes)).unwrap();
    let start = zip.central_directory_start();
    let tail = Tail::read(&mut io::Cursor::new(&bytes), start).unwrap();
    let directory = Directory::parse(&tail, 0).unwrap();
    directory
        .records
        .iter()
        .map(|record| {
            let (entry, next) = Central::at(tail.bytes(), record.at).unwrap();
            let mut stored = tail.bytes()[record.at..next].to_vec();
            stored[42..46].fill(0);
            let range = record.range.start as usize..record.range.end as usize;
            Raw {
                name: entry.name().to_vec(),
                bytes: bytes[range].to_vec(),
                record: stored,
            }
        })
        .collect()
}

/// The entries of `raw` but those called one of `names`.
fn without<'a>(raw: &'a [Raw], names: &[&str]) -> Vec<&'a Raw> {
    raw.iter()
        .filter(|entry| !names.iter().any(|name| name.as_bytes() == entry.name))
        .collect()
}

/// Nothing but `names` is in the folder: no file of ours is left behind.
fn assert_alone(folder: &Path, names: &[&str]) {
    let mut there: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    there.sort();
    assert_eq!(there, names);
}

fn content(path: &Path, item: &str) -> Vec<u8> {
    let tree = tree_of(path);
    let cancel = AtomicBool::new(false);
    let id = tree.find(item).unwrap_or_else(|| panic!("no {item}"));
    let options = opts(&cancel, &|_| {});
    let start = read_item(path, &tree, id, usize::MAX, &options).unwrap();
    start.unwrap().bytes
}

/// A zip with what zips have besides names and data: sizes behind the data (a streamed zip), extra
/// fields, internal attributes, a name in a legacy code page, and comments, also its own.
fn messy(path: &Path) {
    let date = zip::DateTime::from_date_and_time(2001, 2, 3, 4, 5, 6).unwrap();
    let plain = SimpleFileOptions::default().last_modified_time(date);
    let mut zip = zip::ZipWriter::new_stream(Vec::new());
    zip.add_directory("docs", plain).unwrap();
    let mut full = plain.into_full_options().with_file_comment("a comment");
    full.add_extra_field(0x7878, b"whatever", false).unwrap();
    zip.start_file("docs/a.txt", full).unwrap();
    zip.write_all(&b"the first file ".repeat(100)).unwrap();
    let files: [(&[u8], &[u8]); 4] = [
        (b"docs/b.txt", b"the second file"),
        (&[0xA4, 0xA4, b'.', b't', b'x', b't'], b"an old name"),
        (b"only/in/path.txt", b"no entry for the folders"),
        (b"last.bin", &[9; 5000]),
    ];
    for (name, data) in files {
        zip.start_file_with_options(plain.unix_permissions(0o600).name(name))
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.set_comment("of the zip itself").unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    // The internal attributes of the first entry.
    let record = bytes
        .windows(4)
        .position(|w| w == 0x0201_4b50u32.to_le_bytes())
        .unwrap();
    bytes[record + 36] = 1;
    fs::write(path, bytes).unwrap();
}

const MESSY: [&str; 8] = [
    "docs/",
    "docs/a.txt",
    "docs/b.txt",
    "last.bin",
    "only/",
    "only/in/",
    "only/in/path.txt",
    "中.txt",
];

#[test]
fn what_isnt_touched_stays_byte_for_byte() {
    let sb = Sandbox::new("edit-bytes");
    let zip = sb.0.join("x.zip");
    messy(&zip);
    assert_eq!(paths(&tree_of(&zip)), MESSY);
    let before = raw_entries(&zip);
    let new = sb.0.join("new.txt");
    fs::write(&new, "new content").unwrap();

    let changes = [
        add(&new, "docs/new.txt", Clash::Fail),
        delete("last.bin"),
        rename("docs/b.txt", "only/c.txt"),
        new_folder("made"),
    ];
    let summary = change(&zip, &changes).unwrap();
    assert_eq!((summary.files, summary.dirs), (1, 1));
    assert_eq!((summary.moved, summary.deleted), (1, 1));
    assert_eq!(summary.undo, None, "what was deleted is gone");
    assert_eq!(summary.stamp, Some(ArchiveStamp::of(&zip).unwrap()));
    assert_eq!(
        paths(&tree_of(&zip)),
        [
            "docs/",
            "docs/a.txt",
            "docs/new.txt",
            "made/",
            "only/",
            "only/c.txt",
            "only/in/",
            "only/in/path.txt",
            "中.txt"
        ]
    );
    let after = raw_entries(&zip);
    assert_eq!(
        without(&after, &["docs/new.txt", "only/c.txt", "made/"]),
        without(&before, &["docs/b.txt", "last.bin"])
    );
    // The renamed one is the same but for its name: the data, the date, the attributes.
    let find = |raw: &[Raw], name: &str| {
        let at = raw.iter().position(|e| e.name == name.as_bytes()).unwrap();
        (raw[at].bytes[30 + name.len()..].to_vec(), at)
    };
    let (old, new) = (find(&before, "docs/b.txt"), find(&after, "only/c.txt"));
    assert_eq!(old.0, new.0);
    let (old, new) = (&before[old.1].record, &after[new.1].record);
    assert_eq!((&old[..28], &old[30..42]), (&new[..28], &new[30..42]));

    assert_eq!(content(&zip, "docs/new.txt"), b"new content");
    assert_eq!(content(&zip, "only/c.txt"), b"the second file");
    assert_eq!(content(&zip, "中.txt"), b"an old name");
    let reader = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
    assert_eq!(reader.comment(), b"of the zip itself");
    drop(reader);
    assert_alone(&sb.0, &["new.txt", "x.zip"]);
}

#[test]
fn a_folder_goes_in_with_everything_in_it() {
    let sb = Sandbox::new("edit-add");
    let zip = sb.0.join("x.zip");
    write_zip(&zip, &[(b"top.txt", b"top"), (b"docs/a.txt", b"old a")]);
    let folder = sb.0.join("docs");
    fs::create_dir_all(folder.join("empty")).unwrap();
    fs::create_dir_all(folder.join("deep")).unwrap();
    fs::write(folder.join("a.txt"), "new a").unwrap();
    fs::write(folder.join("deep/報告.txt"), "deep").unwrap();

    // Under another name, and into a folder of the zip.
    let summary = change(&zip, &[add(&folder, "docs/copy", Clash::Fail)]).unwrap();
    assert_eq!((summary.files, summary.dirs), (2, 3));
    let copied = [
        "docs/",
        "docs/a.txt",
        "docs/copy/",
        "docs/copy/a.txt",
        "docs/copy/deep/",
        "docs/copy/deep/報告.txt",
        "docs/copy/empty/",
        "top.txt",
    ];
    assert_eq!(paths(&tree_of(&zip)), copied);
    assert_eq!(content(&zip, "docs/copy/deep/報告.txt"), b"deep");
    assert_eq!(summary.undo, Some(vec![delete("docs/copy")]));

    // Onto the folder of the same name: refused, then beside what is there, then over it.
    let before = fs::read(&zip).unwrap();
    let err = change(&zip, &[add(&folder, "docs", Clash::Fail)]).unwrap_err();
    assert!(matches!(&err, ArchiveError::ItemExists { name } if name == "docs"));
    assert_eq!(fs::read(&zip).unwrap(), before);

    let summary = change(&zip, &[add(&folder, "docs", Clash::Skip)]).unwrap();
    assert_eq!(summary.kept, ["docs/a.txt"]);
    assert_eq!((summary.files, summary.dirs), (1, 2));
    assert_eq!(content(&zip, "docs/a.txt"), b"old a");
    assert_eq!(content(&zip, "docs/deep/報告.txt"), b"deep");
    // Only what was put there is taken back, not the folder that was there.
    let undo = summary.undo.unwrap();
    assert_eq!(undo, [delete("docs/empty"), delete("docs/deep")]);
    change(&zip, &undo).unwrap();
    assert_eq!(paths(&tree_of(&zip)), copied);

    let summary = change(&zip, &[add(&folder, "docs", Clash::Replace)]).unwrap();
    assert_eq!((summary.files, summary.dirs), (2, 2));
    assert_eq!(summary.undo, None, "the old file is gone");
    assert_eq!(content(&zip, "docs/a.txt"), b"new a");

    // A folder is never replaced by a file, nor can anything go into a file.
    let file = folder.join("a.txt");
    for to in ["docs", "top.txt/x.txt"] {
        let err = change(&zip, &[add(&file, to, Clash::Replace)]).unwrap_err();
        assert!(matches!(err, ArchiveError::ItemExists { .. }), "{to}");
    }
    assert_alone(&sb.0, &["docs", "x.zip"]);
}

#[test]
fn items_move_inside_the_zip() {
    let sb = Sandbox::new("edit-move");
    let zip = sb.0.join("x.zip");
    let entries: [(&[u8], &[u8]); 5] = [
        (b"a/one.txt", b"1"),
        (b"a/sub/", b""),
        (b"a/sub/two.txt", b"2"),
        (b"b/one.txt", b"other"),
        (b"c.txt", b"c"),
    ];
    write_zip(&zip, &entries);
    let original = paths(&tree_of(&zip));

    // A folder, its name only; then back.
    let summary = change(&zip, &[rename("a", "z")]).unwrap();
    assert_eq!(summary.moved, 3);
    assert_eq!(content(&zip, "z/sub/two.txt"), b"2");
    assert!(tree_of(&zip).find("a").is_none());
    change(&zip, &summary.undo.unwrap()).unwrap();
    assert_eq!(paths(&tree_of(&zip)), original);

    // The last item out of a folder that only appeared in its path: the folder stays.
    let summary = change(&zip, &[rename("b/one.txt", "c/moved.txt")]).unwrap();
    let tree = tree_of(&zip);
    assert_eq!(tree.children(tree.find("b").unwrap()).len(), 0);
    assert_eq!(content(&zip, "c/moved.txt"), b"other");
    change(&zip, &summary.undo.unwrap()).unwrap();
    assert_eq!(content(&zip, "b/one.txt"), b"other");

    // Only the case of a name.
    let summary = change(&zip, &[rename("c.txt", "C.txt")]).unwrap();
    assert_eq!(summary.moved, 1);
    assert!(paths(&tree_of(&zip)).contains(&"C.txt".to_owned()));

    // Two folders become one; the file in the way stays, or is replaced.
    let merge = |clash| ZipChange::Move {
        from: "a".to_owned(),
        to: "b".to_owned(),
        clash,
    };
    let err = change(&zip, &[merge(Clash::Fail)]).unwrap_err();
    assert!(matches!(err, ArchiveError::ItemExists { .. }), "{err:?}");
    let summary = change(&zip, &[merge(Clash::Skip)]).unwrap();
    assert_eq!(summary.kept, ["b/one.txt"]);
    assert_eq!(content(&zip, "a/one.txt"), b"1");
    assert_eq!(content(&zip, "b/one.txt"), b"other");
    assert_eq!(content(&zip, "b/sub/two.txt"), b"2");
    change(&zip, &summary.undo.unwrap()).unwrap();
    assert_eq!(content(&zip, "a/sub/two.txt"), b"2");
    change(&zip, &[merge(Clash::Replace)]).unwrap();
    assert_eq!(content(&zip, "b/one.txt"), b"1");
    assert!(tree_of(&zip).find("a").is_none());

    for (changes, what) in [
        (vec![rename("b", "b/sub/b")], "into itself"),
        (vec![rename("b/one.txt", "b/what?.txt")], "a bad name"),
        (vec![rename("b", "CON")], "a reserved name"),
        (vec![delete("nothing")], "not there"),
        (vec![new_folder("b")], "there already"),
        (vec![delete("b"), rename("b", "c")], "gone before"),
    ] {
        let before = fs::read(&zip).unwrap();
        let err = change(&zip, &changes).unwrap_err();
        let right = match what {
            "into itself" => matches!(err, ArchiveError::IntoItself { .. }),
            "there already" => matches!(err, ArchiveError::ItemExists { .. }),
            "not there" | "gone before" => matches!(err, ArchiveError::NotThere { .. }),
            _ => matches!(err, ArchiveError::BadName { .. }),
        };
        assert!(right, "{what}: {err:?}");
        assert_eq!(fs::read(&zip).unwrap(), before, "{what}");
    }
    assert_alone(&sb.0, &["x.zip"]);
}

/// Changes see what the ones before them did, and one rewrite does them all; taken back, the zip
/// has the items it had.
#[test]
fn several_changes_are_one_and_can_be_taken_back() {
    let sb = Sandbox::new("edit-several");
    let zip = sb.0.join("x.zip");
    messy(&zip);
    let file = sb.0.join("f.txt");
    fs::write(&file, "f").unwrap();
    let changes = [
        new_folder("new"),
        add(&file, "new/f.txt", Clash::Fail),
        rename("new/f.txt", "new/g.txt"),
        rename("docs", "new/docs"),
        rename("new/docs/a.txt", "a.txt"),
    ];
    let summary = change(&zip, &changes).unwrap();
    assert_eq!(content(&zip, "new/g.txt"), b"f");
    assert_eq!(content(&zip, "new/docs/b.txt"), b"the second file");
    let listed = summary.stamp.unwrap();
    let cancel = AtomicBool::new(false);
    let undo = summary.undo.unwrap();
    change_zip(&zip, listed, &undo, &change_opts(&cancel)).unwrap();
    assert_eq!(paths(&tree_of(&zip)), MESSY);
    let first = b"the first file ".repeat(100);
    assert_eq!(content(&zip, "docs/a.txt"), first);

    // Nothing to do, nothing done.
    let before = fs::read(&zip).unwrap();
    let summary = change(&zip, &[rename("docs", "docs")]).unwrap();
    assert_eq!(summary.undo, Some(Vec::new()));
    assert_eq!(fs::read(&zip).unwrap(), before);
}

/// A name in an old code page becomes UTF-8 when it is changed, with the flag that says so, and the
/// comment under the same flag with it. The entries beside it keep theirs.
#[test]
fn a_renamed_legacy_name_is_utf8() {
    let sb = Sandbox::new("edit-legacy");
    let zip = sb.0.join("x.zip");
    let old = [0xA4, 0xA4, b'.', b't', b'x', b't'];
    let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
    for name in [&old[..], b"b.txt"] {
        let options = SimpleFileOptions::default().into_full_options();
        // Stands in for a comment in the code page: as long, and put in below.
        let options = options.with_file_comment("LEGACY").name(name);
        writer.start_file_with_options(options).unwrap();
        writer.write_all(b"x").unwrap();
    }
    writer.finish().unwrap();
    let bytes = replaced(&fs::read(&zip).unwrap(), b"LEGACY", &old);
    fs::write(&zip, bytes).unwrap();
    let before = raw_entries(&zip);

    change(&zip, &[rename("中.txt", "新.txt")]).unwrap();
    assert_eq!(paths(&tree_of(&zip)), ["b.txt", "新.txt"]);
    let after = raw_entries(&zip);
    assert_eq!(after[1], before[1]);
    assert_eq!(after[0].name, "新.txt".as_bytes());
    for (at, bytes) in [(6, &after[0].bytes), (8, &after[0].record)] {
        assert_eq!(bytes[at + 1] & 0x08, 0x08, "the UTF-8 flag");
    }
    assert!(after[0].record.ends_with("中.txt".as_bytes()));
    assert_eq!(content(&zip, "新.txt"), b"x");
}

/// Entries nobody sees (no safe name) stay, and all of a name that is there twice go together.
#[test]
fn hidden_entries_stay_and_twins_go_together() {
    let sb = Sandbox::new("edit-hidden");
    let zip = sb.0.join("x.zip");
    let entries: [(&[u8], &[u8]); 5] = [
        (b"xx/evil.txt", b"evil"),
        (b"a.txt", b"first"),
        (b"b.txt", b"second"),
        (b"|abs.txt", b"absolute"),
        (b"c.txt", b"c"),
    ];
    write_zip(&zip, &entries);
    let mut bytes = fs::read(&zip).unwrap();
    bytes = replaced(&bytes, b"xx/evil.txt", b"../evil.txt");
    bytes = replaced(&bytes, b"|abs.txt", b"/abs.txt");
    bytes = replaced(&bytes, b"b.txt", b"a.txt");
    fs::write(&zip, bytes).unwrap();
    let before = raw_entries(&zip);
    assert_eq!(content(&zip, "a.txt"), b"second");

    // Renamed together, the last one still counts.
    change(&zip, &[rename("a.txt", "n.txt")]).unwrap();
    assert_eq!(content(&zip, "n.txt"), b"second");
    assert_eq!(raw_entries(&zip).len(), 5);
    // Deleted, the earlier one doesn't come back.
    change(&zip, &[delete("n.txt")]).unwrap();
    assert_eq!(paths(&tree_of(&zip)), ["c.txt"]);
    let after = raw_entries(&zip);
    assert_eq!(without(&after, &[]), without(&before, &["a.txt"]));
    assert_eq!(after.len(), 3);

    // All that is listed gone, they are still there; a zip can also become empty.
    change(&zip, &[delete("c.txt")]).unwrap();
    assert_eq!(raw_entries(&zip).len(), 2);
    let one = sb.0.join("one.zip");
    write_zip(&one, &[(b"a.txt", b"x")]);
    change(&one, &[delete("a.txt")]).unwrap();
    assert!(tree_of(&one).is_empty());
    change(&one, &[new_folder("again")]).unwrap();
    assert_eq!(paths(&tree_of(&one)), ["again/"]);
}

#[test]
fn names_that_differ_in_case_are_told_apart() {
    let sb = Sandbox::new("edit-case");
    let zip = sb.0.join("x.zip");
    let entries: [(&[u8], &[u8]); 4] = [
        (b"Docs/a.txt", b"upper"),
        (b"docs/a.txt", b"lower"),
        (b"Read.txt", b"1"),
        (b"READ.txt", b"2"),
    ];
    write_zip(&zip, &entries);
    let file = sb.0.join("f.txt");
    fs::write(&file, "f").unwrap();
    change(&zip, &[delete("docs"), delete("READ.txt")]).unwrap();
    assert_eq!(paths(&tree_of(&zip)), ["Docs/", "Docs/a.txt", "Read.txt"]);

    // On Windows `read.txt` is the file that is there, and `docs` the folder.
    let added = change(&zip, &[add(&file, "read.txt", Clash::Fail)]);
    let into = change(&zip, &[add(&file, "docs/new.txt", Clash::Fail)]);
    into.unwrap();
    if cfg!(windows) {
        assert!(matches!(added, Err(ArchiveError::ItemExists { .. })));
        assert_eq!(
            paths(&tree_of(&zip)),
            ["Docs/", "Docs/a.txt", "Docs/new.txt", "Read.txt"]
        );
    } else {
        added.unwrap();
        assert_eq!(
            paths(&tree_of(&zip)),
            [
                "Docs/",
                "Docs/a.txt",
                "Read.txt",
                "docs/",
                "docs/new.txt",
                "read.txt"
            ]
        );
    }
}

/// More entries than the old end record can count, with their sizes in zip64 fields.
#[test]
fn a_zip64_of_70000_entries_can_be_changed() {
    let sb = Sandbox::new("edit-many");
    let path = sb.0.join("many.zip");
    let stored = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .large_file(true);
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for i in 0..70_000 {
        let name = format!("d{}/f{i}", i % 100);
        zip.start_file(name.as_str(), stored).unwrap();
        zip.write_all(name.as_bytes()).unwrap();
    }
    fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
    let before = raw_entries(&path);
    let file = sb.0.join("f.txt");
    fs::write(&file, "new").unwrap();
    let changes = [
        delete("d1/f1"),
        rename("d2/f2", "d2/renamed"),
        add(&file, "new.txt", Clash::Fail),
    ];
    change(&path, &changes).unwrap();
    let tree = tree_of(&path);
    assert_eq!(tree.len(), 70_100);
    assert_eq!(content(&path, "d2/renamed"), b"d2/f2");
    assert_eq!(content(&path, "d99/f69999"), b"d99/f69999");
    assert_eq!(content(&path, "new.txt"), b"new");
    let after = raw_entries(&path);
    assert!(
        without(&after, &["d2/renamed", "new.txt"]) == without(&before, &["d1/f1", "d2/f2"]),
        "all the others are the same"
    );
}

#[test]
fn a_cancel_or_a_full_drive_leaves_the_zip_alone() {
    let sb = Sandbox::new("edit-stop");
    let zip = sb.0.join("x.zip");
    let big = noise(3 << 20);
    write_zip(&zip, &[(b"a.bin", &big), (b"b.txt", b"b")]);
    let original = fs::read(&zip).unwrap();
    let file = sb.0.join("f.bin");
    fs::write(&file, &big).unwrap();
    let changes = [
        rename("b.txt", "c.txt"),
        add(&file, "f.bin", Clash::Fail),
        delete("a.bin"),
    ];
    let copied_first = &changes[..2];
    let same = |what: &str| {
        assert_eq!(fs::read(&zip).unwrap(), original, "{what}");
        assert_alone(&sb.0, &["f.bin", "x.zip"]);
    };

    // While the old entries are copied, while the new one is packed, and before anything.
    for stop_at in [1, 4 << 20, 0] {
        let cancel = AtomicBool::new(stop_at == 0);
        let progress = |p: ExtractProgress| {
            if p.done >= stop_at {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let options = ChangeOptions {
            progress: &progress,
            ..change_opts(&cancel)
        };
        let listed = ArchiveStamp::of(&zip).unwrap();
        let summary = change_zip(&zip, listed, copied_first, &options).unwrap();
        let nothing = ChangeSummary {
            cancelled: true,
            ..ChangeSummary::default()
        };
        assert_eq!(summary, nothing);
        same("cancelled");
    }
    for room in [0, 1 << 20, 4 << 20, (6 << 20) + 300] {
        ROOM_LEFT.set(Some(room));
        let err = change(&zip, copied_first).unwrap_err();
        ROOM_LEFT.set(None);
        let full = match &err {
            ArchiveError::WriteZip { source }
            | ArchiveError::Zip {
                source: zip::result::ZipError::Io(source),
            } => Some(source.raw_os_error()),
            _ => None,
        };
        assert_eq!(full, Some(disk_full().raw_os_error()), "{room}: {err:?}");
        same("no room");
    }
    // With room, all of it.
    let seen = Mutex::new(ExtractProgress::default());
    let progress = |p: ExtractProgress| *seen.lock() = p;
    let cancel = AtomicBool::new(false);
    let options = ChangeOptions {
        progress: &progress,
        ..change_opts(&cancel)
    };
    let listed = ArchiveStamp::of(&zip).unwrap();
    change_zip(&zip, listed, &changes, &options).unwrap();
    assert_eq!(paths(&tree_of(&zip)), ["c.txt", "f.bin"]);
    assert_eq!(content(&zip, "f.bin"), big);
    let last = *seen.lock();
    assert!(last.done == last.total && last.done > 3 << 20, "{last:?}");
}

#[test]
fn a_zip_changed_meanwhile_is_refused() {
    let sb = Sandbox::new("edit-changed");
    let zip = sb.0.join("x.zip");
    write_zip(&zip, &[(b"a.txt", b"first")]);
    let listed = tree_of(&zip).stamp();
    write_zip(&zip, &[(b"a.txt", b"another one by now")]);
    let before = fs::read(&zip).unwrap();
    let cancel = AtomicBool::new(false);
    let err = change_zip(&zip, listed, &[delete("a.txt")], &change_opts(&cancel)).unwrap_err();
    assert!(matches!(err, ArchiveError::Changed { .. }), "{err:?}");
    assert_eq!(fs::read(&zip).unwrap(), before);
    assert_alone(&sb.0, &["x.zip"]);
}

#[test]
fn what_would_be_lost_is_refused_with_the_reason() {
    use Unchangeable::{Format, Program, Signed, Split, Unknown};
    let sb = Sandbox::new("edit-refused");
    let plain = sb.0.join("plain.zip");
    write_zip(&plain, &[(b"a.txt", b"hello")]);
    assert_eq!(tree_of(&plain).changeable(), Ok(()));
    let bytes = fs::read(&plain).unwrap();

    let program = [&b"MZ this unpacks itself"[..], &bytes[..]].concat();
    let trailing = [&bytes[..], b"and more"].concat();
    let signed = sb.0.join("signed.zip");
    let entries: [(&[u8], &[u8]); 2] = [(b"a.txt", b"hello"), (b"META-INF/KEY.RSA", b"key")];
    write_zip(&signed, &entries);
    fs::write(sb.0.join("program.zip"), program).unwrap();
    fs::write(sb.0.join("trailing.zip"), trailing).unwrap();
    fs::write(sb.0.join("split.zip.001"), &bytes).unwrap();
    super::tree::write_tar(
        File::create(sb.0.join("x.tar")).unwrap(),
        &[("a.txt", b"hello")],
    );
    for (name, why) in [
        ("program.zip", Program),
        ("trailing.zip", Unknown),
        ("signed.zip", Signed),
        ("split.zip.001", Split),
        ("x.tar", Format),
    ] {
        let path = sb.0.join(name);
        let before = fs::read(&path).unwrap();
        // It can still be looked into, and says beforehand that it can't be changed.
        let tree = tree_of(&path);
        assert!(tree.find("a.txt").is_some(), "{name}");
        assert_eq!(tree.changeable(), Err(why), "{name}");
        let err = change(&path, &[delete("a.txt")]).unwrap_err();
        let refused = matches!(err, ArchiveError::Unchangeable { reason } if reason == why);
        assert!(refused, "{name}: {err:?}");
        assert_eq!(fs::read(&path).unwrap(), before, "{name}");
    }
}

/// Deleting and renaming in a protected zip need no password; adding to it does, and the right one.
#[test]
fn a_protected_zip_is_changed_without_opening_it() {
    let sb = Sandbox::new("edit-protected");
    let file = sb.0.join("f.txt");
    fs::write(&file, "f").unwrap();
    for name in ["zipcrypto.zip", "aes.zip"] {
        let zip = sb.0.join(name);
        fs::copy(fixture(name), &zip).unwrap();
        change(&zip, &[rename("a.txt", "in/b.txt"), new_folder("new")]).unwrap();
        let tree = tree_of(&zip);
        let item = tree.find("in/b.txt").unwrap();
        assert!(tree.node(item).encrypted, "{name}");
        let cancel = AtomicBool::new(false);
        let options = ExtractOptions {
            password: Some("secret"),
            ..opts(&cancel, &|_| {})
        };
        let start = read_item(&zip, &tree, item, usize::MAX, &options).unwrap();
        assert_eq!(start.unwrap().bytes, body(), "{name}");

        let before = fs::read(&zip).unwrap();
        for (password, missing) in [(None, true), (Some("wrong"), false)] {
            let options = ChangeOptions {
                password,
                ..change_opts(&cancel)
            };
            let changes = [add(&file, "f.txt", Clash::Fail)];
            let err = change_zip(&zip, tree.stamp(), &changes, &options).unwrap_err();
            let right = if missing {
                matches!(err, ArchiveError::Encrypted)
            } else {
                matches!(err, ArchiveError::WrongPassword)
            };
            assert!(right, "{name}: {err:?}");
            assert_eq!(fs::read(&zip).unwrap(), before, "{name}");
        }
        change(&zip, &[delete("in/b.txt")]).unwrap();
        assert_eq!(paths(&tree_of(&zip)), ["in/", "new/"], "{name}");
    }
    assert_alone(&sb.0, &["aes.zip", "f.txt", "zipcrypto.zip"]);
}

/// What is added to a protected zip opens with its password. In memory only.
#[test]
fn files_are_added_under_the_same_protection() {
    let sb = Sandbox::new("edit-lock");
    let file = sb.0.join("f.txt");
    fs::write(&file, body()).unwrap();
    let cancel = AtomicBool::new(false);
    let compress = CompressOptions {
        cancel: &cancel,
        progress: &|_| {},
        local_time: &dates::east_of_utc,
    };
    let entries = [Entry::File {
        path: file,
        name: "f.txt".to_owned(),
        size: body().len() as u64,
        modified: None,
    }];
    for lock in [
        Lock::ZipCrypto(b"secret".to_vec()),
        Lock::Aes(zip::AesMode::Aes256, b"secret".to_vec()),
    ] {
        let mut adding = Adding::new(0, &compress);
        adding.lock = Some(lock);
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        assert!(adding.add(&mut writer, &entries).unwrap());
        let bytes = writer.finish().unwrap();
        let mut zip = zip::ZipArchive::new(bytes).unwrap();
        assert!(zip.by_index(0).is_err(), "not without the password");
        let mut entry = zip.by_index_decrypt(0, b"secret").unwrap();
        let mut read = Vec::new();
        entry.read_to_end(&mut read).unwrap();
        assert_eq!(read, body());
    }
}

/// Putting the folder a zip is in into that zip leaves the zip itself out, and says so; the same
/// for what isn't there.
#[test]
fn a_zip_is_not_put_into_itself() {
    let sb = Sandbox::new("edit-itself");
    let folder = sb.0.join("folder");
    fs::create_dir(&folder).unwrap();
    let zip = folder.join("x.zip");
    write_zip(&zip, &[(b"a.txt", b"hello")]);
    fs::write(folder.join("b.txt"), "b").unwrap();
    let missing = sb.0.join("missing.txt");
    let changes = [
        add(&folder, "folder", Clash::Fail),
        add(&missing, "missing.txt", Clash::Fail),
    ];
    let summary = change(&zip, &changes).unwrap();
    assert_eq!(summary.skipped, [zip.clone(), missing]);
    let listed = paths(&tree_of(&zip));
    assert_eq!(listed, ["a.txt", "folder/", "folder/b.txt"]);
    assert_alone(&folder, &["b.txt", "x.zip"]);
}

/// A program that has the zip open without letting go of it: refused before any work, and the zip
/// and its folder are as they were.
#[cfg(windows)]
#[test]
fn a_zip_in_use_is_refused() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_ALL: u32 = 7;
    let sb = Sandbox::new("edit-in-use");
    let zip = sb.0.join("x.zip");
    write_zip(&zip, &[(b"a.txt", b"hello")]);
    let before = fs::read(&zip).unwrap();
    // One that reads it and doesn't let it be deleted, and one that may write to it.
    for (write, share) in [(false, FILE_SHARE_READ), (true, FILE_SHARE_ALL)] {
        let other = File::options()
            .read(true)
            .write(write)
            .share_mode(share)
            .open(&zip)
            .unwrap();
        let err = change(&zip, &[delete("a.txt")]).unwrap_err();
        assert!(matches!(err, ArchiveError::Open { .. }), "{err:?}");
        assert_alone(&sb.0, &["x.zip"]);
        drop(other);
        assert_eq!(fs::read(&zip).unwrap(), before);
    }
    change(&zip, &[delete("a.txt")]).unwrap();
    assert!(tree_of(&zip).is_empty());
}

/// The file keeps its attributes, the date it was created, and the mark that it came from the
/// internet.
#[cfg(windows)]
#[test]
fn the_file_keeps_what_windows_knows_of_it() {
    use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
    use std::time::{Duration, SystemTime};
    const HIDDEN: u32 = 2;
    let sb = Sandbox::new("edit-attributes");
    let plain = sb.0.join("plain.zip");
    write_zip(&plain, &[(b"a.txt", b"hello")]);
    let zip = sb.0.join("x.zip");
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .attributes(HIDDEN)
        .open(&zip)
        .unwrap();
    file.write_all(&fs::read(&plain).unwrap()).unwrap();
    let created = SystemTime::UNIX_EPOCH + Duration::from_mins(25_000_000);
    file.set_times(fs::FileTimes::new().set_created(created))
        .unwrap();
    drop(file);
    let mark = format!("{}:Zone.Identifier", zip.display());
    fs::write(&mark, "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();

    change(&zip, &[new_folder("new")]).unwrap();
    let meta = fs::metadata(&zip).unwrap();
    assert_eq!(meta.file_attributes() & HIDDEN, HIDDEN);
    assert_eq!(meta.created().unwrap(), created);
    assert_eq!(fs::read(&mark).unwrap(), b"[ZoneTransfer]\r\nZoneId=3\r\n");
    assert_eq!(paths(&tree_of(&zip)), ["a.txt", "new/"]);
}

/// A read-only zip isn't changed behind the user's back.
#[test]
fn a_read_only_zip_is_refused() {
    let sb = Sandbox::new("edit-read-only");
    let zip = sb.0.join("x.zip");
    write_zip(&zip, &[(b"a.txt", b"hello")]);
    let writable = fs::metadata(&zip).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&zip, read_only).unwrap();
    let err = change(&zip, &[delete("a.txt")]);
    fs::set_permissions(&zip, writable).unwrap();
    assert!(matches!(err, Err(ArchiveError::Open { .. })), "{err:?}");
    assert_eq!(content(&zip, "a.txt"), b"hello");
    assert!(try_tree(&zip, None).is_ok());
}
