// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Split archives: `x.7z.001` and `x.zip.001` sets (one archive cut into pieces), and zips written
//! as `x.z01`, `x.z02`... with `x.zip` as the last disk (central directory with disk numbers).
//!
//! The split zips are written by hand here: no Rust writer makes them, and the point is how the
//! entries sit across the disks (one entry's data running over a disk boundary, offsets with and
//! without the spanning marker).

use super::*;

/// Bytes that don't compress, the same for the same `seed`.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

/// Cuts `src` into `chunk` byte volumes `src.001`, `src.002`..., removes `src` and returns the
/// volumes with what each holds.
fn split_volumes(src: &Path, chunk: usize) -> Vec<(PathBuf, Vec<u8>)> {
    let bytes = fs::read(src).unwrap();
    fs::remove_file(src).unwrap();
    bytes
        .chunks(chunk)
        .enumerate()
        .map(|(i, part)| {
            let path = PathBuf::from(format!("{}.{:03}", src.display(), i + 1));
            fs::write(&path, part).unwrap();
            (path, part.to_vec())
        })
        .collect()
}

fn kind_of(path: &Path) -> ArchiveKind {
    archive_kind(&path.file_name().unwrap().to_string_lossy()).unwrap()
}

fn extract_set(first: &Path, out: &Path, workers: usize) -> Result<ExtractSummary, ArchiveError> {
    let cancel = AtomicBool::new(false);
    let options = ExtractOptions {
        workers,
        ..opts(&cancel, &|_| {})
    };
    extract(first, out, kind_of(first), &options)
}

fn assert_files(out: &Path, files: &[(String, Vec<u8>)]) {
    for (name, body) in files {
        assert_eq!(&fs::read(out.join(name)).unwrap(), body, "{name}");
    }
}

fn is_missing(result: &Result<ExtractSummary, ArchiveError>, name: &str) -> bool {
    matches!(result, Err(e @ ArchiveError::MissingPart { path })
        if path.file_name().is_some_and(|n| n == name) && e.to_string().contains(name))
}

#[test]
fn a_set_is_opened_from_its_first_volume() {
    assert_eq!(archive_kind("x.7z.001"), Some(ArchiveKind::SevenZip));
    assert_eq!(archive_kind("X.ZIP.001"), Some(ArchiveKind::Zip));
    assert_eq!(archive_kind("x.zip"), Some(ArchiveKind::Zip));
    // The others are parts of it, not archives to open; and pieces that don't say what they
    // make aren't one.
    for name in [
        "x.7z.002",
        "x.zip.010",
        "x.001",
        "x.z01",
        "x.z02",
        "x.rar.001",
        "x.7z.01",
    ] {
        assert_eq!(archive_kind(name), None, "{name}");
    }
    assert_eq!(folder_name_for("x.7z.001"), "x");
    assert_eq!(folder_name_for("My Files.zip.001"), "My Files");
    assert_eq!(folder_name_for("x.zip"), "x");
}

#[test]
fn a_split_7z_extracts_and_names_a_missing_part() {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let sb = Sandbox::new("split-7z");
    let files = vec![
        ("a.txt".to_owned(), b"hello ".repeat(100)),
        ("dir/b.bin".to_owned(), noise(150_000, 1)),
        ("c.bin".to_owned(), noise(90_000, 2)),
    ];
    let whole = sb.0.join("x.7z");
    let mut writer = ArchiveWriter::create(&whole).unwrap();
    for (name, body) in &files {
        writer
            .push_archive_entry(ArchiveEntry::new_file(name), Some(&body[..]))
            .unwrap();
    }
    writer.finish().unwrap();
    let volumes = split_volumes(&whole, 100_000);
    assert!(volumes.len() >= 3, "{}", volumes.len());
    let first = &volumes[0].0;

    // Listed without extracting, then extracted, with progress over the whole set.
    let listing = list_path(ArchiveKind::SevenZip, first, 10, &fake_big5).unwrap();
    assert_eq!((listing.files, listing.complete), (3, true));
    let progress = Mutex::new(Vec::new());
    let cancel = AtomicBool::new(false);
    let record = |p: ExtractProgress| progress.lock().push(p);
    let options = ExtractOptions {
        workers: 1,
        ..opts(&cancel, &record)
    };
    let out = sb.0.join("out");
    let summary = extract(first, &out, ArchiveKind::SevenZip, &options).unwrap();
    assert_eq!((summary.files, summary.cancelled), (3, false));
    assert_files(&out, &files);
    let last = *progress.lock().last().unwrap();
    assert_eq!(last.done, last.total);
    assert_eq!(last.total, 150_000 + 90_000 + 600);

    // A volume in the middle gone, then the last one: each is named, and nothing is written.
    let (middle, last_volume) = (&volumes[1], volumes.last().unwrap());
    fs::remove_file(&middle.0).unwrap();
    let gone = sb.0.join("gone");
    let result = extract_set(first, &gone, 1);
    assert!(is_missing(&result, "x.7z.002"), "{result:?}");
    assert!(!gone.join("a.txt").exists());
    assert!(matches!(
        list_path(ArchiveKind::SevenZip, first, 10, &fake_big5),
        Err(ArchiveError::MissingPart { .. })
    ));
    fs::write(&middle.0, &middle.1).unwrap();
    fs::remove_file(&last_volume.0).unwrap();
    let last_name = last_volume.0.file_name().unwrap().to_string_lossy();
    let result = extract_set(first, &gone, 1);
    assert!(is_missing(&result, &last_name), "{result:?}");
    assert!(!gone.join("a.txt").exists());
}

#[test]
fn a_split_zip_extracts_on_one_thread_and_on_several() {
    let sb = Sandbox::new("split-zip");
    let files: Vec<(String, Vec<u8>)> = (0..40u32)
        .map(|i| (format!("d{}/f{i}.bin", i % 4), noise(3000, i + 10)))
        .collect();
    let whole = sb.0.join("x.zip");
    let mut zip = zip::ZipWriter::new(File::create(&whole).unwrap());
    for (name, body) in &files {
        zip.start_file(name.as_str(), SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
    let volumes = split_volumes(&whole, 50_000);
    assert!(volumes.len() >= 3, "{}", volumes.len());
    let first = &volumes[0].0;

    let listing = list_path(ArchiveKind::Zip, first, 100, &fake_big5).unwrap();
    assert_eq!((listing.files, listing.size), (40, 120_000));
    let tree = super::tree::tree_of(first);
    assert_eq!(tree.len(), 44);
    assert_eq!(tree.totals(NodeId::ROOT).size, 120_000);
    for workers in [1, 4] {
        let out = sb.0.join(format!("out{workers}"));
        let summary = extract_set(first, &out, workers).unwrap();
        assert_eq!((summary.files, summary.cancelled), (40, false));
        assert_files(&out, &files);
    }

    let last = volumes.last().unwrap();
    fs::remove_file(&last.0).unwrap();
    let last_name = last.0.file_name().unwrap().to_string_lossy();
    let result = extract_set(first, &sb.0.join("gone"), 1);
    assert!(is_missing(&result, &last_name), "{result:?}");
    fs::write(&last.0, &last.1).unwrap();
    fs::remove_file(&volumes[1].0).unwrap();
    let result = extract_set(first, &sb.0.join("gone"), 1);
    assert!(is_missing(&result, "x.zip.002"), "{result:?}");
}

/// Writes a zip of stored `entries` as `dir/stem.z01`, `.z02`... and `dir/stem.zip`, each disk
/// `disk_size` bytes but the last, which also holds the central directory. Entry data runs over
/// the disk boundaries. `marker_counted`: the offsets on disk 0 include the 4 byte spanning
/// marker (as WinZip writes them) or not.
fn write_spanned(
    dir: &Path,
    stem: &str,
    entries: &[(String, Vec<u8>)],
    disk_size: usize,
    marker_counted: bool,
) -> usize {
    let mut stream = 0x0807_4b50u32.to_le_bytes().to_vec();
    let mut positions = Vec::new();
    for (name, body) in entries {
        positions.push(stream.len());
        stream.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        stream.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        stream.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
        stream.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        stream.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        stream.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        stream.extend_from_slice(&0u16.to_le_bytes());
        stream.extend_from_slice(name.as_bytes());
        stream.extend_from_slice(body);
    }
    let last_disk = (stream.len() - 1) / disk_size;
    let mut directory = Vec::new();
    for ((name, body), &position) in entries.iter().zip(&positions) {
        let disk = position / disk_size;
        let mut offset = position - disk * disk_size;
        if disk == 0 && !marker_counted {
            offset -= 4;
        }
        directory.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        directory.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        directory.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
        directory.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        directory.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        directory.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        directory.extend_from_slice(&[0; 4]); // extra and comment lengths
        directory.extend_from_slice(&u16::try_from(disk).unwrap().to_le_bytes());
        directory.extend_from_slice(&[0; 6]); // attributes
        directory.extend_from_slice(&u32::try_from(offset).unwrap().to_le_bytes());
        directory.extend_from_slice(name.as_bytes());
    }
    let last_start = last_disk * disk_size;
    let mut end = Vec::new();
    end.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    end.extend_from_slice(&u16::try_from(last_disk).unwrap().to_le_bytes());
    end.extend_from_slice(&u16::try_from(last_disk).unwrap().to_le_bytes());
    let count = u16::try_from(entries.len()).unwrap();
    end.extend_from_slice(&count.to_le_bytes());
    end.extend_from_slice(&count.to_le_bytes());
    end.extend_from_slice(&u32::try_from(directory.len()).unwrap().to_le_bytes());
    end.extend_from_slice(
        &u32::try_from(stream.len() - last_start)
            .unwrap()
            .to_le_bytes(),
    );
    end.extend_from_slice(&0u16.to_le_bytes());
    for disk in 0..last_disk {
        let data = &stream[disk * disk_size..(disk + 1) * disk_size];
        fs::write(dir.join(format!("{stem}.z{:02}", disk + 1)), data).unwrap();
    }
    let mut last = stream[last_start..].to_vec();
    last.extend_from_slice(&directory);
    last.extend_from_slice(&end);
    fs::write(dir.join(format!("{stem}.zip")), last).unwrap();
    last_disk + 1
}

#[test]
fn a_zip_with_z01_parts_lists_and_extracts() {
    let sb = Sandbox::new("split-z01");
    let files = vec![
        ("a.txt".to_owned(), b"hello".to_vec()),
        ("dir/b.bin".to_owned(), noise(300, 3)),
        ("c.txt".to_owned(), b"the end".to_vec()),
    ];
    for (marker_counted, stem) in [(true, "counted"), (false, "left-out")] {
        let disks = write_spanned(&sb.0, stem, &files, 200, marker_counted);
        assert_eq!(disks, 3);
        let zip = sb.0.join(format!("{stem}.zip"));
        assert_eq!(kind_of(&zip), ArchiveKind::Zip);
        let listing = list_path(ArchiveKind::Zip, &zip, 10, &fake_big5).unwrap();
        assert_eq!((listing.files, listing.size), (3, 312));
        let tree = super::tree::tree_of(&zip);
        assert_eq!(
            super::tree::paths(&tree),
            ["a.txt", "c.txt", "dir/", "dir/b.bin"]
        );
        let out = sb.0.join(format!("out-{stem}"));
        let summary = extract_set(&zip, &out, 1).unwrap();
        assert_eq!((summary.files, summary.cancelled), (3, false));
        assert_files(&out, &files);
    }

    // A part gone: the first one missing is named, and nothing is extracted.
    let zip = sb.0.join("counted.zip");
    let z02 = sb.0.join("counted.z02");
    let kept = fs::read(&z02).unwrap();
    fs::remove_file(&z02).unwrap();
    let gone = sb.0.join("gone");
    let result = extract_set(&zip, &gone, 1);
    assert!(is_missing(&result, "counted.z02"), "{result:?}");
    assert!(!gone.join("a.txt").exists());
    assert!(matches!(
        list_path(ArchiveKind::Zip, &zip, 10, &fake_big5),
        Err(ArchiveError::MissingPart { .. })
    ));
    fs::remove_file(sb.0.join("counted.z01")).unwrap();
    let result = extract_set(&zip, &gone, 1);
    assert!(is_missing(&result, "counted.z01"), "{result:?}");
    fs::write(&z02, kept).unwrap();
}

#[test]
fn a_zip_on_many_disks_extracts_on_several_threads() {
    let sb = Sandbox::new("split-z01-parallel");
    let files: Vec<(String, Vec<u8>)> = (0..40u32)
        .map(|i| (format!("f{i}.bin"), noise(150, i + 100)))
        .collect();
    let disks = write_spanned(&sb.0, "many", &files, 1000, true);
    assert!(disks > 5, "{disks}");
    let zip = sb.0.join("many.zip");
    for workers in [1, 4] {
        let out = sb.0.join(format!("out{workers}"));
        let summary = extract_set(&zip, &out, workers).unwrap();
        assert_eq!(summary.files, 40);
        assert_files(&out, &files);
    }
}

/// Sets other programs made (7-Zip, WinRAR): every archive in the folder `ARKE_SPLIT_DIR`,
/// extracted on one and on four threads, holds what is in its `src`. By hand.
#[test]
#[ignore = "needs split archives made by other programs in ARKE_SPLIT_DIR"]
fn real_sets_extract() {
    let dir = PathBuf::from(std::env::var_os("ARKE_SPLIT_DIR").expect("ARKE_SPLIT_DIR"));
    let sb = Sandbox::new("split-real");
    let mut sets = 0;
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        let path = entry.path();
        if !path.is_file() || archive_kind(&entry.file_name().to_string_lossy()).is_none() {
            continue;
        }
        sets += 1;
        for workers in [1, 4] {
            let out = sb.0.join(format!("{sets}-{workers}"));
            extract_set(&path, &out, workers).unwrap();
            for name in ["f1.bin", "f2.bin", "f3.bin", "f4.bin", "f5.bin", "f6.bin"] {
                let want = fs::read(dir.join("src").join(name)).unwrap();
                assert!(
                    fs::read(out.join(name)).unwrap() == want,
                    "{name} of {path:?}"
                );
            }
            assert_eq!(fs::read(out.join(r"sub\測試.txt")).unwrap(), b"hello");
        }
    }
    assert!(sets > 0);
}

#[test]
fn an_ordinary_zip_never_looks_for_parts() {
    let sb = Sandbox::new("split-none");
    let zip = sb.0.join("plain.zip");
    write_zip(&zip, &[(b"a.txt", b"hello")]);
    // A file that looks like its first disk is none of its business.
    fs::write(sb.0.join("plain.z01"), b"not a disk").unwrap();
    let out = sb.0.join("out");
    let summary = extract_set(&zip, &out, 1).unwrap();
    assert_eq!(summary.files, 1);
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"hello");
}
