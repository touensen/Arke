// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Taking single items out of an archive (`extract_items`, `read_item`): only what was asked for,
//! in one pass, under the rules of extracting everything.

use super::formats::{body, fixture};
use super::tree::{noise, tree_of, try_tree, write_tar, write_tar_gz};
use super::*;

const ENTRIES: [(&str, &[u8]); 6] = [
    ("docs/", b""),
    ("docs/a.txt", b"hello"),
    ("docs/deep/c.txt", b"deep"),
    ("only/named/d.txt", b"in a path"),
    ("empty/", b""),
    ("b.bin", &[7; 3000]),
];

/// [`ENTRIES`] as a zip, a tar, a tar.gz and a 7z.
fn every_format(sb: &Sandbox) -> Vec<PathBuf> {
    use sevenz_rust2::ArchiveEntry;
    let zip = sb.0.join("x.zip");
    write_zip(&zip, &ENTRIES.map(|(name, body)| (name.as_bytes(), body)));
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
    write_7z(&seven, entries, 3);
    vec![zip, tar, gz, seven]
}

/// Takes the items at `paths` out into `dest`.
fn take(
    archive: &Path,
    paths: &[&str],
    dest: &Path,
    password: Option<&str>,
) -> Result<ExtractSummary, ArchiveError> {
    let tree = tree_of(archive);
    let items: Vec<NodeId> = paths.iter().map(|p| tree.find(p).unwrap()).collect();
    let cancel = AtomicBool::new(false);
    let options = ExtractOptions {
        password,
        ..opts(&cancel, &|_| {})
    };
    extract_items(archive, &tree, &items, dest, &options)
}

/// What is under `root`, sorted, folders with a `/` at the end.
fn found(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(&dir).unwrap() {
            let path = item.unwrap().path();
            let rel = path.strip_prefix(root).unwrap();
            let rel = rel.to_string_lossy().replace('\\', "/");
            if path.is_dir() {
                found.push(format!("{rel}/"));
                pending.push(path);
            } else {
                found.push(rel);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn only_what_is_asked_for_comes_out() {
    let sb = Sandbox::new("take");
    for (n, archive) in every_format(&sb).iter().enumerate() {
        let what = archive.display();
        let dest = sb.0.join(format!("items{n}"));
        // A file, a folder with everything in it, one only named in paths, and an empty one. The
        // file inside the folder comes along once.
        let paths = ["b.bin", "docs", "docs/a.txt", "only/named", "empty"];
        let summary = take(archive, &paths, &dest, None).unwrap();
        assert_eq!((summary.files, summary.dirs), (4, 2), "{what}");
        assert_eq!(
            found(&dest),
            [
                "b.bin",
                "docs/",
                "docs/a.txt",
                "docs/deep/",
                "docs/deep/c.txt",
                "empty/",
                "named/",
                "named/d.txt"
            ],
            "{what}"
        );
        assert_eq!(fs::read(dest.join("b.bin")).unwrap(), [7; 3000], "{what}");
        assert_eq!(fs::read(dest.join("docs/deep/c.txt")).unwrap(), b"deep");

        // What is there already stays, and is counted.
        fs::write(dest.join("b.bin"), "mine").unwrap();
        let summary = take(archive, &["b.bin"], &dest, None).unwrap();
        assert_eq!((summary.files, summary.skipped_existing), (0, 1), "{what}");
        assert_eq!(fs::read(dest.join("b.bin")).unwrap(), b"mine");

        // The archive itself: the same as extracting everything.
        let all = sb.0.join(format!("all{n}"));
        let summary = take(archive, &[""], &all, None).unwrap();
        let extracted = sb.0.join(format!("extracted{n}"));
        let cancel = AtomicBool::new(false);
        let kind = archive_kind(&archive.file_name().unwrap().to_string_lossy()).unwrap();
        let options = opts(&cancel, &|_| {});
        assert_eq!(
            extract(archive, &extracted, kind, &options).unwrap(),
            summary,
            "{what}"
        );
        assert_eq!(found(&all), found(&extracted), "{what}");
    }
}

/// Files of one solid block are taken out in one pass, which ends at the last of them; a block
/// with nothing to take out isn't decoded at all.
#[test]
fn a_solid_block_is_decoded_once() {
    use sevenz_rust2::ArchiveEntry;
    let sb = Sandbox::new("take-solid");
    let path = sb.0.join("solid.7z");
    let alone = (ArchiveEntry::new_file("alone.bin"), noise(50_000));
    write_7z(&path, vec![alone], 20);
    let tree = tree_of(&path);
    let items = ["solid/檔案_7.txt", "solid/檔案_2.txt"].map(|p| tree.find(p).unwrap());
    let cancel = AtomicBool::new(false);
    let seen = Mutex::new(ExtractProgress::default());
    let progress = |p: ExtractProgress| *seen.lock() = p;
    let dest = sb.0.join("out");
    sevenz::BLOCKS_DECODED.set(0);
    let options = opts(&cancel, &progress);
    let summary = extract_items(&path, &tree, &items, &dest, &options).unwrap();
    assert_eq!(sevenz::BLOCKS_DECODED.get(), 1);
    assert_eq!(summary.files, 2);
    assert_eq!(found(&dest), ["檔案_2.txt", "檔案_7.txt"]);
    assert_eq!(
        fs::read(dest.join("檔案_7.txt")).unwrap(),
        vec![b'h'; 10_000]
    );
    // The eight files up to the last one asked for, and no others.
    let seen = *seen.lock();
    assert_eq!((seen.done, seen.total), (80_000, 80_000));
}

/// Each item to a path of its own, in one pass, and told of as it is there. One asked for twice
/// is there twice.
#[test]
fn items_go_each_to_its_own_path() {
    let sb = Sandbox::new("take-to");
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    for (n, archive) in every_format(&sb).iter().enumerate() {
        let what = archive.display();
        let dest = sb.0.join(format!("out{n}"));
        let tree = tree_of(archive);
        let items = [
            ("docs", "papers"),
            ("docs/a.txt", "deeper/b.txt"),
            ("b.bin", "big.bin"),
            ("empty", "none"),
        ]
        .map(|(item, to)| (tree.find(item).unwrap(), dest.join(to)));
        let told = Mutex::new(Vec::new());
        let placed = |path: &Path| {
            assert!(path.is_file(), "{what}: {}", path.display());
            let rel = path.strip_prefix(&dest).unwrap();
            told.lock().push(rel.to_string_lossy().replace('\\', "/"));
        };
        let summary = extract_to(archive, &tree, &items, &placed, &options).unwrap();
        assert_eq!((summary.files, summary.dirs), (4, 2), "{what}");
        let files = [
            "big.bin",
            "deeper/b.txt",
            "papers/a.txt",
            "papers/deep/c.txt",
        ];
        let mut told = told.into_inner();
        told.sort();
        assert_eq!(told, files, "{what}");
        let mut there = found(&dest);
        there.retain(|path| !path.ends_with('/'));
        assert_eq!(there, files, "{what}");
        assert!(dest.join("none").is_dir(), "{what}");
        assert_eq!(fs::read(dest.join("deeper/b.txt")).unwrap(), b"hello");

        // Again: what is there stays, and nothing is told of.
        let placed = |path: &Path| panic!("{what}: {}", path.display());
        let summary = extract_to(archive, &tree, &items, &placed, &options).unwrap();
        assert_eq!((summary.files, summary.skipped_existing), (0, 4), "{what}");
    }
}

/// Two names that are one on Windows are two files in the archive, and both come out.
#[test]
fn names_that_differ_in_case_both_come_out() {
    let sb = Sandbox::new("take-to-case");
    let path = sb.0.join("x.zip");
    write_zip(&path, &[(b"d/A.txt", b"upper"), (b"d/a.txt", b"lower")]);
    let tree = tree_of(&path);
    let dest = sb.0.join("out");
    let items = [(tree.find("d").unwrap(), dest.clone())];
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    let summary = extract_to(&path, &tree, &items, &|_| {}, &options).unwrap();
    assert_eq!((summary.files, summary.skipped_existing), (2, 0));
    let second = if cfg!(windows) { "a (2).txt" } else { "a.txt" };
    assert_eq!(found(&dest), ["A.txt", second]);
    assert_eq!(fs::read(dest.join(second)).unwrap(), b"lower");
}

#[test]
fn a_file_is_handed_on_piece_by_piece() {
    let sb = Sandbox::new("take-stream");
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    for archive in every_format(&sb) {
        let what = archive.display();
        let tree = tree_of(&archive);
        let item = tree.find("b.bin").unwrap();
        let mut out = Vec::new();
        assert!(copy_item(&archive, &tree, item, &mut out, &options).unwrap());
        assert_eq!(out, [7; 3000], "{what}");
        // Whoever takes it has had enough.
        let mut full = &mut [0u8; 100][..];
        let err = copy_item(&archive, &tree, item, &mut full, &options).unwrap_err();
        assert!(matches!(err, ArchiveError::Write { .. }), "{what}: {err:?}");
        let cancel = AtomicBool::new(true);
        let options = opts(&cancel, &|_| {});
        assert!(!copy_item(&archive, &tree, item, &mut out, &options).unwrap());
    }
}

#[test]
fn the_start_of_a_file_is_read_into_memory() {
    let sb = Sandbox::new("take-start");
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    for archive in every_format(&sb) {
        let tree = tree_of(&archive);
        let what = archive.display();
        let read = |path: &str, limit| {
            let item = tree.find(path).unwrap();
            read_item(&archive, &tree, item, limit, &options)
                .unwrap()
                .unwrap()
        };
        let start = read("b.bin", 100);
        assert_eq!((start.bytes.len(), start.whole), (100, false), "{what}");
        for limit in [3000, 3001, usize::MAX] {
            let all = read("b.bin", limit);
            assert_eq!((all.bytes.len(), all.whole), (3000, true), "{what}");
        }
        assert_eq!(read("docs/deep/c.txt", 10).bytes, b"deep", "{what}");
        assert!(!read("docs/a.txt", 0).whole, "{what}");
        let folder = read_item(&archive, &tree, tree.find("docs").unwrap(), 9, &options);
        assert!(matches!(folder, Err(ArchiveError::NotThere { .. })));
    }
    // The methods decoded besides the zip crate's own.
    for name in ["zstd-frames.zip", "deflate64.zip", "lzma.zip"] {
        let archive = fixture(name);
        let tree = tree_of(&archive);
        let item = tree.find("a.txt").unwrap();
        let all = read_item(&archive, &tree, item, 1 << 20, &options);
        assert_eq!(all.unwrap().unwrap().bytes, body(), "{name}");
    }
}

#[test]
fn protected_items_take_the_password() {
    let sb = Sandbox::new("take-password");
    for name in ["zipcrypto.zip", "aes.zip", "aes.7z"] {
        let archive = fixture(name);
        let tree = try_tree(&archive, Some("secret")).unwrap();
        let items = [tree.find("a.txt").unwrap()];
        let dest = sb.0.join(name);
        let cancel = AtomicBool::new(false);
        let take = |password| {
            let options = ExtractOptions {
                password,
                ..opts(&cancel, &|_| {})
            };
            extract_items(&archive, &tree, &items, &dest, &options)
        };
        let err = take(None).unwrap_err();
        assert!(matches!(err, ArchiveError::Encrypted), "{name}: {err:?}");
        let err = take(Some("wrong")).unwrap_err();
        assert!(
            matches!(err, ArchiveError::WrongPassword),
            "{name}: {err:?}"
        );
        assert!(!dest.join("a.txt").exists(), "{name}: nothing was written");
        take(Some("secret")).unwrap();
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), body(), "{name}");
    }
}

/// An archive that was changed since isn't the one whose entries were counted.
#[test]
fn a_changed_archive_is_refused() {
    let sb = Sandbox::new("take-changed");
    let path = sb.0.join("x.zip");
    write_zip(&path, &[(b"a.txt", b"first"), (b"b.txt", b"second")]);
    let tree = tree_of(&path);
    write_zip(&path, &[(b"b.txt", b"another"), (b"a.txt", b"zip")]);
    let items = [tree.find("a.txt").unwrap()];
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    let dest = sb.0.join("out");
    let err = extract_items(&path, &tree, &items, &dest, &options).unwrap_err();
    assert!(matches!(err, ArchiveError::Changed { .. }), "{err:?}");
    assert_eq!(found(&dest), [""; 0]);
    let err = read_item(&path, &tree, items[0], 10, &options).unwrap_err();
    assert!(matches!(err, ArchiveError::Changed { .. }), "{err:?}");
}

/// Entries that come to one name are listed under two, and that is what they are taken out as.
#[test]
fn two_entries_of_one_name_both_come_out() {
    let sb = Sandbox::new("take-twins");
    let path = sb.0.join("x.tar");
    let entries: [(&str, &[u8]); 3] = [
        ("what/a.txt", b"one"),
        ("what//a.txt", b"two"),
        ("Case.txt", b"three"),
    ];
    write_tar(File::create(&path).unwrap(), &entries);
    // `append_data` tidies the path it is given: put the double slash in by hand.
    let mut bytes = fs::read(&path).unwrap();
    let mut header = tar::Header::new_gnu();
    header.as_mut_bytes()[..11].copy_from_slice(b"what//a.txt");
    header.set_size(3);
    header.set_mtime(1);
    header.set_cksum();
    bytes[1024..1536].copy_from_slice(header.as_bytes());
    fs::write(&path, bytes).unwrap();
    let dest = sb.0.join("out");
    let summary = take(&path, &["what"], &dest, None).unwrap();
    assert_eq!(summary.files, 2);
    assert_eq!(found(&dest), ["what/", "what/a (2).txt", "what/a.txt"]);
    assert_eq!(fs::read(dest.join("what/a (2).txt")).unwrap(), b"two");
}

#[test]
fn cancelling_leaves_no_part_of_a_file() {
    let sb = Sandbox::new("take-cancel");
    let big = noise(4 << 20);
    let entries: [(&str, &[u8]); 2] = [("big.bin", &big), ("b.txt", b"x")];
    let zip = sb.0.join("x.zip");
    write_zip(&zip, &entries.map(|(name, body)| (name.as_bytes(), body)));
    let gz = sb.0.join("x.tar.gz");
    write_tar_gz(&gz, &entries);
    for path in [zip, gz] {
        let tree = tree_of(&path);
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.done > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let options = opts(&cancel, &progress);
        let dest = sb.0.join("out");
        let items = [tree.find("big.bin").unwrap()];
        let summary = extract_items(&path, &tree, &items, &dest, &options).unwrap();
        assert!(summary.cancelled);
        assert_eq!(found(&dest), [""; 0]);

        // Cancelled already.
        let item = tree.find("b.txt").unwrap();
        assert_eq!(read_item(&path, &tree, item, 9, &options).unwrap(), None);
    }
}

/// A protected RAR takes no password, given or not (#2639): Windows' readers can't decrypt, and
/// asking again would never end. Its names still list.
#[cfg(windows)]
#[test]
fn a_protected_rar_is_said_to_stay_locked() {
    if libarchive::api().is_none() && system_tar().is_none() {
        return;
    }
    let sb = Sandbox::new("take-locked-rar");
    let rar = sb.0.join("x.rar");
    let blocks = [rar_sums::build::locked_file("a.txt", &[7; 16])];
    fs::write(&rar, rar_sums::build::archive(false, &blocks)).unwrap();
    let cancel = AtomicBool::new(false);
    for password in [None, Some("secret")] {
        let options = ExtractOptions {
            password,
            ..opts(&cancel, &|_| {})
        };
        let err = extract(&rar, &sb.0.join("out"), ArchiveKind::Rar, &options).unwrap_err();
        assert!(
            matches!(err, ArchiveError::Locked { format: "RAR" }),
            "{password:?}: {err:?}"
        );
        assert!(!sb.0.join("out").join("a.txt").exists());
    }
}

/// A RAR whose content doesn't come out as its checksum says may still be fine: it is said to be
/// unreadable here, not damaged (#2347).
#[cfg(windows)]
#[test]
fn a_rar_read_wrongly_is_not_said_to_be_damaged() {
    if libarchive::api().is_none() && system_tar().is_none() {
        return;
    }
    let sb = Sandbox::new("take-unread-rar");
    let rar = sb.0.join("x.rar");
    let blocks = [rar_sums::build::file("a.txt", b"first", Some(7))];
    fs::write(&rar, rar_sums::build::archive(false, &blocks)).unwrap();
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    let err = extract(&rar, &sb.0.join("out"), ArchiveKind::Rar, &options).unwrap_err();
    assert!(
        matches!(err, ArchiveError::Unreadable { format: "RAR", .. }),
        "{err:?}"
    );
    assert!(!sb.0.join("out").join("a.txt").exists());
}

/// Single files out of what Windows reads, through each of its readers.
#[cfg(windows)]
#[test]
fn items_come_out_of_the_formats_windows_reads() {
    let sb = Sandbox::new("take-system");
    let rar = sb.0.join("x.rar");
    let file = |name, data: &[u8]| rar_sums::build::file(name, data, Some(crc32fast::hash(data)));
    let files = [
        file("a.txt", b"first"),
        file("b.txt", b"second"),
        file("c.txt", b"third"),
    ];
    fs::write(&rar, rar_sums::build::archive(false, &files)).unwrap();
    if libarchive::api().is_none() && system_tar().is_none() {
        return;
    }
    let tree = tree_of(&rar);
    let item = tree.find("b.txt").unwrap();
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    let start = read_item(&rar, &tree, item, 100, &options).unwrap();
    assert_eq!(start.unwrap().bytes, b"second");

    let wanted = Wanted::new(&tree, &[item]);
    let kind = ArchiveKind::Rar;
    let check = |name: &str, take: &dyn Fn(&Places<'_>) -> Result<ExtractSummary, ArchiveError>| {
        let dest = sb.0.join(name);
        fs::create_dir_all(&dest).unwrap();
        let places = Places::new(Dest::Folder(&dest, &mark::NO_MARK), Some(&wanted));
        let summary = take(&places).unwrap();
        assert_eq!((summary.files, summary.skipped_unsafe), (1, 0), "{name}");
        assert_eq!(found(&dest), ["b.txt"], "{name}");
        assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"second", "{name}");
    };
    if let Some(api) = libarchive::api() {
        check("dll", &|places| {
            libarchive::extract(api, kind, &rar, places, &options)
        });
    }
    if let Some(tar) = system_tar() {
        check("tar", &|places| {
            bsdtar::extract(&tar, kind, &rar, places, &options)
        });
        let sums = rar_sums::read(&[&rar]).sums();
        check("staged", &|places| {
            bsdtar::extract_staged(&tar, kind, &rar, sums.as_ref(), places, &options)
        });
    }
}
