// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Everything in an archive as a tree (`read_tree`, #515): the same from every format, with what
//! can't be taken out left out and counted.

use super::formats::fixture;
use super::*;
use std::time::{Duration, SystemTime};

pub(super) fn tree_opts(cancel: &AtomicBool) -> TreeOptions<'_> {
    TreeOptions {
        cancel,
        progress: &|_| {},
        partial: &|_| {},
        partial_every: Duration::from_secs(3600),
        decode_legacy: &fake_big5,
        local_time: &dates::east_of_utc,
        password: None,
    }
}

pub(super) fn try_tree(path: &Path, password: Option<&str>) -> Result<ArchiveTree, ArchiveError> {
    let name = path.file_name().unwrap().to_string_lossy();
    let cancel = AtomicBool::new(false);
    let options = TreeOptions {
        password,
        ..tree_opts(&cancel)
    };
    read_tree(path, archive_kind(&name).unwrap(), &options)
}

pub(super) fn tree_of(path: &Path) -> ArchiveTree {
    try_tree(path, None).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()))
}

/// Every path in the tree, sorted, folders with a `/` at the end.
pub(super) fn paths(tree: &ArchiveTree) -> Vec<String> {
    let mut paths: Vec<String> = tree
        .with_contents(NodeId::ROOT)
        .skip(1)
        .map(|id| {
            let end = if tree.node(id).is_dir { "/" } else { "" };
            format!("{}{end}", tree.path(id))
        })
        .collect();
    paths.sort();
    paths
}

/// What the formats are made from: a folder with an entry, one only named in a path, an empty one,
/// and names outside ASCII.
const ENTRIES: [(&str, &[u8]); 5] = [
    ("docs/", b""),
    ("docs/a.txt", b"hello"),
    ("only/named/報告.txt", b"in a path"),
    ("資料夾/", b""),
    ("b.bin", &[7; 3000]),
];

const PATHS: [&str; 7] = [
    "b.bin",
    "docs/",
    "docs/a.txt",
    "only/",
    "only/named/",
    "only/named/報告.txt",
    "資料夾/",
];

pub(super) fn write_tar(out: impl Write, entries: &[(&str, &[u8])]) {
    let mut builder = tar::Builder::new(out);
    for (name, body) in entries {
        let mut header = tar::Header::new_gnu();
        if name.ends_with('/') {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(1_700_000_000);
        header.set_cksum();
        builder.append_data(&mut header, name, *body).unwrap();
    }
    builder.into_inner().unwrap().flush().unwrap();
}

pub(super) fn write_tar_gz(path: &Path, entries: &[(&str, &[u8])]) {
    let gz =
        flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::fast());
    write_tar(gz, entries);
}

/// `len` bytes that don't compress.
pub(super) fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x2545_F491u32;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

#[test]
fn every_format_gives_the_same_tree() {
    use sevenz_rust2::ArchiveEntry;
    let sb = Sandbox::new("tree-formats");
    let zip = sb.0.join("x.zip");
    let bytes = ENTRIES.map(|(name, body)| (name.as_bytes(), body));
    write_zip(&zip, &bytes);
    let tar = sb.0.join("x.tar");
    write_tar(File::create(&tar).unwrap(), &ENTRIES);
    let gz = sb.0.join("x.tar.gz");
    write_tar_gz(&gz, &ENTRIES);
    let seven = sb.0.join("x.7z");
    let entries = ENTRIES
        .iter()
        .map(|(name, body)| match name.strip_suffix('/') {
            Some(folder) => (ArchiveEntry::new_directory(folder), Vec::new()),
            None => (ArchiveEntry::new_file(name), body.to_vec()),
        })
        .collect();
    write_7z(&seven, entries, 0);

    for path in [&zip, &tar, &gz, &seven] {
        let tree = tree_of(path);
        let what = path.display();
        assert_eq!(paths(&tree), PATHS, "{what}");
        assert!(tree.is_complete(), "{what}");
        assert_eq!(tree.left_out(), LeftOut::default(), "{what}");
        assert_eq!(tree.stamp(), ArchiveStamp::of(path).unwrap(), "{what}");
        let file = tree.node(tree.find("docs/a.txt").unwrap());
        assert_eq!((file.size, file.is_dir, file.encrypted), (5, false, false));
        let totals = tree.totals(NodeId::ROOT);
        assert_eq!((totals.files, totals.dirs, totals.size), (3, 4, 3014));
        assert_eq!(tree.totals(tree.find("only").unwrap()).size, 9);
        let empty = tree.find("資料夾").unwrap();
        assert_eq!(tree.children(empty).len(), 0, "{what}");
    }
    // What only a zip or a 7z says.
    let tree = tree_of(&zip);
    let file = tree.node(tree.find("b.bin").unwrap());
    assert_eq!(file.crc32, Some(crc32fast::hash(&[7; 3000])));
    assert_eq!(file.method.map(zip_method_name).as_deref(), Some("Deflate"));
    assert!(file.packed.unwrap() < 3000);
    assert!(tree.totals(NodeId::ROOT).packed.is_some());
    let tree = tree_of(&seven);
    let file = tree.node(tree.find("b.bin").unwrap());
    assert_eq!(file.crc32, Some(crc32fast::hash(&[7; 3000])));
    assert!(file.packed.unwrap() < 3000);
    let tree = tree_of(&tar);
    let file = tree.node(tree.find("b.bin").unwrap());
    assert_eq!((file.crc32, file.packed, file.method), (None, None, None));
    let date = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(file.modified, Some(date));
}

#[test]
fn what_cant_be_taken_out_is_counted() {
    let sb = Sandbox::new("tree-left-out");
    let path = sb.0.join("x.tar");
    let mut builder = tar::Builder::new(File::create(&path).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    builder
        .append_link(&mut header, "link", "somewhere/else")
        .unwrap();
    for name in ["../evil.txt", "/abs.txt", "good.txt"] {
        let mut header = tar::Header::new_gnu();
        // The crate checks the names it writes: this one is put in as it is.
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(1);
        header.set_cksum();
        builder.append(&header, &b"x"[..]).unwrap();
    }
    builder.into_inner().unwrap();
    let tree = tree_of(&path);
    assert_eq!(paths(&tree), ["good.txt"]);
    let left_out = tree.left_out();
    assert_eq!((left_out.links, left_out.unsafe_names), (1, 2));
}

/// Two entries of the very same name: the last one counts, as it does in the preview and in
/// extracting.
#[test]
fn the_last_of_equal_names_in_a_zip_counts() {
    let sb = Sandbox::new("tree-twice");
    let path = sb.0.join("twice.zip");
    write_zip(&path, &[(b"a.txt", b"first"), (b"b.txt", b"the second")]);
    let bytes = replaced(&fs::read(&path).unwrap(), b"b.txt", b"a.txt");
    fs::write(&path, bytes).unwrap();
    let tree = tree_of(&path);
    assert_eq!(paths(&tree), ["a.txt"]);
    assert_eq!(tree.node(tree.find("a.txt").unwrap()).size, 10);
    assert_eq!(tree.left_out().replaced, 1);
}

/// `bytes` with every `from` made `to`, which is as long.
pub(super) fn replaced(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut out = bytes.to_vec();
    let mut at = 0;
    while let Some(next) = out[at..].windows(from.len()).position(|w| w == from) {
        at += next;
        out[at..at + to.len()].copy_from_slice(to);
    }
    out
}

/// A name in an old code page goes through the decoder, and the entry is still found by it.
#[test]
fn names_in_a_legacy_code_page_are_decoded() {
    let sb = Sandbox::new("tree-legacy");
    let path = sb.0.join("old.zip");
    let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
    let name = [0xA4, 0xA4, b'.', b't', b'x', b't'];
    zip.start_file_with_options(SimpleFileOptions::default().name(&name))
        .unwrap();
    zip.write_all(b"old").unwrap();
    zip.finish().unwrap();
    let tree = tree_of(&path);
    assert_eq!(paths(&tree), ["中.txt"]);
    assert_eq!(tree.node(tree.find("中.txt").unwrap()).size, 3);
}

#[test]
fn a_zip_of_70000_entries_is_listed() {
    let sb = Sandbox::new("tree-many");
    let path = sb.0.join("many.zip");
    let stored = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        // The sizes are in zip64 fields then.
        .large_file(true);
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for i in 0..70_000 {
        zip.start_file(format!("d{}/f{i}", i % 100), stored)
            .unwrap();
        if i == 69_999 {
            zip.write_all(b"last").unwrap();
        }
    }
    fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
    let tree = tree_of(&path);
    assert_eq!(tree.len(), 70_100);
    assert_eq!(tree.children(NodeId::ROOT).len(), 100);
    assert_eq!(tree.children(tree.find("d7").unwrap()).len(), 700);
    assert_eq!(tree.node(tree.find("d99/f69999").unwrap()).size, 4);
}

#[test]
fn protected_archives_are_listed_as_far_as_they_can_be() {
    for name in ["zipcrypto.zip", "aes.zip"] {
        let tree = tree_of(&fixture(name));
        assert_eq!(paths(&tree), ["a.txt"], "{name}");
        assert!(tree.node(tree.find("a.txt").unwrap()).encrypted, "{name}");
    }
    // Its names are encrypted too.
    let seven = fixture("aes.7z");
    let err = try_tree(&seven, None).unwrap_err();
    assert!(matches!(err, ArchiveError::Encrypted), "{err:?}");
    let err = try_tree(&seven, Some("wrong")).unwrap_err();
    assert!(matches!(err, ArchiveError::WrongPassword), "{err:?}");
    let tree = try_tree(&seven, Some("secret")).unwrap();
    assert_eq!(paths(&tree), ["a.txt"]);
    assert!(tree.node(tree.find("a.txt").unwrap()).encrypted);
}

#[test]
fn a_zip_gives_the_dates_extracting_does() {
    let sb = Sandbox::new("tree-dates");
    let date = SystemTime::UNIX_EPOCH + Duration::from_secs(1_704_067_204);
    let file = sb.0.join("a.txt");
    fs::write(&file, "x").unwrap();
    File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(date)
        .unwrap();
    let zip = sb.0.join("x.zip");
    let cancel = AtomicBool::new(false);
    let options = CompressOptions {
        cancel: &cancel,
        progress: &|_| {},
        local_time: &dates::east_of_utc,
    };
    compress(&[file], &zip, &options).unwrap();
    let tree = tree_of(&zip);
    let node = tree.node(tree.find("a.txt").unwrap());
    assert_eq!(node.modified, Some(date));
}

/// A compressed tar hands out what it has while it is read, and an item stays the same item.
#[test]
fn a_compressed_tar_grows_while_it_is_read() {
    let sb = Sandbox::new("tree-grows");
    let path = sb.0.join("many.tar.gz");
    let names: Vec<String> = (0..3000).map(|i| format!("d{}/f{i}", i % 7)).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    write_tar_gz(&path, &entries);

    let cancel = AtomicBool::new(false);
    let partial = std::cell::RefCell::new(Vec::new());
    let seen = std::cell::RefCell::new(ExtractProgress::default());
    let keep = |tree: ArchiveTree| partial.borrow_mut().push(tree);
    let progress = |p: ExtractProgress| *seen.borrow_mut() = p;
    let options = TreeOptions {
        partial: &keep,
        partial_every: Duration::ZERO,
        progress: &progress,
        ..tree_opts(&cancel)
    };
    let tree = read_tree(&path, ArchiveKind::TarGz, &options).unwrap();
    assert!(tree.is_complete());
    assert_eq!(tree.len(), 3007);
    let partial = partial.into_inner();
    assert!(!partial.is_empty());
    for early in &partial {
        assert!(!early.is_complete() && early.len() <= tree.len());
        for id in early.with_contents(NodeId::ROOT) {
            assert_eq!(early.path(id), tree.path(id));
        }
    }
    let last = *seen.borrow();
    assert_eq!(last.total, fs::metadata(&path).unwrap().len());
    assert!(last.done > 0 && last.done <= last.total, "{last:?}");

    // Cancelled on the way: what there is so far.
    let stop = |_: ArchiveTree| cancel.store(true, Ordering::Relaxed);
    let options = TreeOptions {
        partial: &stop,
        partial_every: Duration::ZERO,
        ..tree_opts(&cancel)
    };
    let tree = read_tree(&path, ArchiveKind::TarGz, &options).unwrap();
    assert!(!tree.is_complete());
    assert!(tree.len() < 3007, "{}", tree.len());
}

/// Cancelling doesn't wait for the end of a big item that is only passed over.
#[test]
fn cancelling_stops_inside_an_item() {
    let sb = Sandbox::new("tree-cancel");
    let path = sb.0.join("big.tar.gz");
    let big = noise(4 << 20);
    write_tar_gz(&path, &[("big.bin", &big), ("after.txt", b"x")]);
    let cancel = AtomicBool::new(false);
    let progress = |p: ExtractProgress| {
        if p.done > 1 << 20 {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let options = TreeOptions {
        progress: &progress,
        ..tree_opts(&cancel)
    };
    let tree = read_tree(&path, ArchiveKind::TarGz, &options).unwrap();
    assert!(!tree.is_complete());
    assert_eq!(paths(&tree), ["big.bin"]);
}

/// The formats Windows reads: a RAR, and a tar through each of its two readers.
#[cfg(windows)]
#[test]
fn the_formats_windows_reads_are_listed() {
    let sb = Sandbox::new("tree-system");
    let rar = sb.0.join("x.rar");
    let file = |name, data: &[u8]| rar_sums::build::file(name, data, Some(crc32fast::hash(data)));
    let files = [file("docs/a.txt", b"hello"), file("b.txt", b"other")];
    fs::write(&rar, rar_sums::build::archive(false, &files)).unwrap();
    if libarchive::api().is_some() {
        let tree = tree_of(&rar);
        assert_eq!(paths(&tree), ["b.txt", "docs/", "docs/a.txt"]);
        assert_eq!(tree.node(tree.find("docs/a.txt").unwrap()).size, 5);

        let xz = sb.0.join("名前.tar.xz");
        sample_pax_tar(&xz, 3);
        let tree = tree_of(&xz);
        assert_eq!(tree.len(), 7);
        assert_eq!(tree.node(tree.find(CJK_FILE).unwrap()).size, 5);
        assert!(tree.find(WIDE_FILE).is_some());
        let left_out = tree.left_out();
        assert_eq!((left_out.links, left_out.unsafe_names), (1, 1));
    }
    let Some(tar) = system_tar() else {
        return;
    };
    let path = sb.0.join("many.tar");
    sample_pax_tar_ascii(&path, 30);
    let cancel = AtomicBool::new(false);
    let watch = Watch {
        cancel: &cancel,
        tick: &|_| {},
    };
    let mut names = Vec::new();
    let each: Each<'_> = &mut |found: Found<'_>| {
        names.push(String::from_utf8_lossy(found.name).into_owned());
        if names.len() == 20 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    bsdtar::scan(&tar, ArchiveKind::TarXz, &path, watch, &fake_big5, each).unwrap();
    assert_eq!(names.len(), 20);
    assert_eq!(names[19], "bulk/file_19.txt");
}
