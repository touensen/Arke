// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What comes out of an archive from the internet has the mark of the web, as File Explorer gives
//! it: every file, whatever the format and the way it is read; no folder; nothing from an archive
//! without one.

use super::formats::fixture;
use super::tree::tree_of;
use super::*;

/// What a browser writes on a download.
const DOWNLOADED: &[u8] = b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/x\r\n";

/// The mark of the file at `path`, if it has one.
fn mark_of(path: &Path) -> Option<String> {
    fs::read_to_string(zone_stream(path)).ok()
}

/// The mark the files out of `archive` are to get.
fn given_by(archive: &Path) -> String {
    format!(
        "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl={}\r\n",
        archive.display()
    )
}

/// Every file and folder under `root`, with its date.
fn walk(root: &Path) -> Vec<(PathBuf, bool, std::time::SystemTime)> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(&dir).unwrap() {
            let path = item.unwrap().path();
            let meta = fs::metadata(&path).unwrap();
            if meta.is_dir() {
                pending.push(path.clone());
            }
            found.push((path, meta.is_dir(), meta.modified().unwrap()));
        }
    }
    found.sort();
    found
}

/// Every file under `marked` has the mark `archive` gives, no folder has one, and everything has
/// the date it has under `plain`, which came out of the same archive without a mark.
fn assert_marked(archive: &Path, marked: &Path, plain: &Path, what: &str) {
    let (marked_items, plain_items) = (walk(marked), walk(plain));
    assert_eq!(marked_items.len(), plain_items.len(), "{what}");
    assert!(
        marked_items.iter().any(|(_, dir, _)| !dir),
        "{what}: no file"
    );
    for ((path, dir, date), (_, _, plain_date)) in marked_items.iter().zip(&plain_items) {
        let want = (!dir).then(|| given_by(archive));
        assert_eq!(mark_of(path), want, "{what}: {}", path.display());
        // A folder's date is when it was made unless the archive holds one (tar.exe sets none),
        // and the mark is only ever written on files.
        if !dir {
            assert_eq!(date, plain_date, "{what}: the date of {}", path.display());
        }
    }
    for (path, ..) in &plain_items {
        assert_eq!(mark_of(path), None, "{what}: {}", path.display());
    }
}

/// A zip big enough for several threads, with a folder.
fn many_files(path: &Path) {
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = vec![(b"d/".to_vec(), Vec::new())];
    for i in 0..40 {
        entries.push((format!("d/{i}.txt").into_bytes(), vec![b'x'; i]));
    }
    entries.push((b"run.cmd".to_vec(), b"echo".to_vec()));
    let entries: Vec<(&[u8], &[u8])> = entries
        .iter()
        .map(|(name, body)| (name.as_slice(), body.as_slice()))
        .collect();
    write_zip(path, &entries);
}

/// `archive`, extracted the way `take` does it into a folder `name`, once without its mark and
/// once with it.
fn both_ways(
    sb: &Sandbox,
    archive: &Path,
    name: &str,
    take: &dyn Fn(&Path) -> Result<ExtractSummary, ArchiveError>,
) {
    let _ = fs::remove_file(zone_stream(archive));
    let plain = sb.0.join(format!("{name}-plain"));
    take(&plain).unwrap();
    fs::write(zone_stream(archive), DOWNLOADED).unwrap();
    let marked = sb.0.join(format!("{name}-marked"));
    take(&marked).unwrap();
    assert_marked(archive, &marked, &plain, name);
}

#[test]
fn every_file_out_of_a_marked_archive_is_marked() {
    let sb = Sandbox::new("mark-extract");
    let zip = sb.0.join("many.zip");
    many_files(&zip);
    let tar = sb.0.join("one.tar");
    let mut builder = tar::Builder::new(File::create(&tar).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mtime(1_700_000_000);
    header.set_cksum();
    builder
        .append_data(&mut header, "in/a.txt", &b"hi"[..])
        .unwrap();
    builder.into_inner().unwrap();
    let seven = sb.0.join("aes.7z");
    fs::copy(fixture("aes.7z"), &seven).unwrap();
    let cancel = AtomicBool::new(false);
    for workers in [1, 4] {
        let options = ExtractOptions {
            workers,
            ..opts(&cancel, &|_| {})
        };
        both_ways(&sb, &zip, &format!("zip-{workers}"), &|out| {
            extract(&zip, out, ArchiveKind::Zip, &options)
        });
    }
    let options = opts(&cancel, &|_| {});
    both_ways(&sb, &tar, "tar", &|out| {
        extract(&tar, out, ArchiveKind::Tar, &options)
    });
    let locked = ExtractOptions {
        password: Some("secret"),
        ..opts(&cancel, &|_| {})
    };
    both_ways(&sb, &seven, "7z", &|out| {
        extract(&seven, out, ArchiveKind::SevenZip, &locked)
    });

    // Some items, into a folder or each to its own place. The tree is listed each time: writing
    // or removing the mark changes the zip's date, and a tree read before that is refused.
    let listed = || {
        let tree = tree_of(&zip);
        let items = [tree.find("d").unwrap(), tree.find("run.cmd").unwrap()];
        (tree, items)
    };
    both_ways(&sb, &zip, "items", &|out| {
        let (tree, items) = listed();
        extract_items(&zip, &tree, &items, out, &options)
    });
    let placed = |out: &Path| {
        let (tree, items) = listed();
        let to: Vec<(NodeId, PathBuf)> = items
            .iter()
            .map(|item| (*item, out.join(tree.node(*item).name)))
            .collect();
        fs::create_dir_all(out).unwrap();
        extract_to(&zip, &tree, &to, &|_| {}, &options)
    };
    both_ways(&sb, &zip, "placed", &placed);
}

/// The two ways Windows' tar.exe extracts: its stream, read here, and its own extraction.
#[test]
fn what_windows_tar_extracts_is_marked_too() {
    let Some(tar) = system_tar() else {
        return;
    };
    let sb = Sandbox::new("mark-system");
    fs::create_dir_all(sb.0.join("src/d")).unwrap();
    fs::write(sb.0.join("src/d/a.txt"), "a").unwrap();
    fs::write(sb.0.join("src/b.exe"), "b").unwrap();
    let path = sb.0.join("made.tar.xz");
    let made = run_tar(&[
        "--format".as_ref(),
        "pax".as_ref(),
        "-cJf".as_ref(),
        path.as_os_str(),
        "-C".as_ref(),
        sb.0.join("src").as_os_str(),
        "d".as_ref(),
        "b.exe".as_ref(),
    ]);
    // An older tar.exe doesn't write it.
    if !made {
        return;
    }
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    let kind = ArchiveKind::TarXz;
    both_ways(&sb, &path, "system", &|out| {
        extract(&path, out, kind, &options)
    });
    both_ways(&sb, &path, "stream", &|out| {
        let mark = Mark::of(&path);
        let places = Places::new(Dest::Folder(out, &mark), None);
        bsdtar::extract(&tar, kind, &path, &places, &options)
    });
    both_ways(&sb, &path, "staged", &|out| {
        fs::create_dir_all(out).unwrap();
        let mark = Mark::of(&path);
        let places = Places::new(Dest::Folder(out, &mark), None);
        bsdtar::extract_staged(&tar, kind, &path, None, &places, &options)
    });
}

/// Only what Windows asks about: a file from a trusted site gets nothing.
#[test]
fn a_trusted_zone_gives_nothing() {
    let sb = Sandbox::new("mark-trusted");
    let zip = sb.0.join("many.zip");
    many_files(&zip);
    fs::write(zone_stream(&zip), b"[ZoneTransfer]\r\nZoneId=2\r\n").unwrap();
    let out = sb.0.join("out");
    let cancel = AtomicBool::new(false);
    extract(&zip, &out, ArchiveKind::Zip, &opts(&cancel, &|_| {})).unwrap();
    for (path, ..) in walk(&out) {
        assert_eq!(mark_of(&path), None, "{}", path.display());
    }
    assert_eq!(zone_of(&zip), Some(2));
}

/// A file cancelled halfway goes, and its mark with it: nothing is left that looks whole.
#[test]
fn a_cancelled_file_leaves_nothing_marked() {
    let sb = Sandbox::new("mark-cancel");
    let zip = sb.0.join("big.zip");
    let big = vec![7u8; 4 << 20];
    write_zip(&zip, &[(b"big.bin", &big)]);
    fs::write(zone_stream(&zip), DOWNLOADED).unwrap();
    let out = sb.0.join("out");
    let cancel = AtomicBool::new(false);
    let stop = |p: ExtractProgress| {
        if p.done > 0 {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let summary = extract(&zip, &out, ArchiveKind::Zip, &opts(&cancel, &stop)).unwrap();
    assert!(summary.cancelled);
    assert!(!out.join("big.bin").exists());
    assert!(fs::read_dir(&out).unwrap().next().is_none(), "nothing left");
}

/// What the mark costs: many small files, with and without it.
#[test]
#[ignore = "benchmark; run manually"]
#[expect(clippy::print_stderr, reason = "the result")]
fn marking_costs_one_write_per_file() {
    let sb = Sandbox::new("mark-speed");
    let zip = sb.0.join("many.zip");
    let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
    for i in 0..10_000 {
        let name = format!("d{}/{i}.txt", i / 100);
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&[b'x'; 500]).unwrap();
    }
    writer.finish().unwrap();
    let cancel = AtomicBool::new(false);
    let run = |workers| {
        let out = sb.0.join("out");
        let options = ExtractOptions {
            workers,
            ..opts(&cancel, &|_| {})
        };
        let start = std::time::Instant::now();
        extract(&zip, &out, ArchiveKind::Zip, &options).unwrap();
        let took = start.elapsed();
        fs::remove_dir_all(&out).unwrap();
        took
    };
    for workers in [1, 4] {
        let (mut without, mut with) = (Vec::new(), Vec::new());
        for _ in 0..5 {
            let _ = fs::remove_file(zone_stream(&zip));
            without.push(run(workers));
            fs::write(zone_stream(&zip), DOWNLOADED).unwrap();
            with.push(run(workers));
        }
        without.sort();
        with.sort();
        eprintln!(
            "{workers} threads, 10,000 files, median: {:?} without the mark, {:?} with",
            without[2], with[2]
        );
    }
}
