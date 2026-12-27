// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What is extracted keeps the dates the archive has for it, files and folders (#1544).

use super::*;
use std::time::{Duration, SystemTime};

/// A clock eight hours ahead of UTC.
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the zip writer's time callback"
)]
pub(super) fn east_of_utc(at: SystemTime) -> Option<[u16; 6]> {
    let secs = at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    let local = i64::try_from(secs).unwrap() + 8 * 3600;
    let (y, m, d) = crate::time::civil_from_days(local.div_euclid(86_400));
    let of_day = local.rem_euclid(86_400);
    Some([y, m, d, of_day / 3600, of_day / 60 % 60, of_day % 60].map(|n| n as u16))
}

/// The items of [`dated_tree`] and how many days before 2024 each is dated.
const ITEMS: [(&str, u64); 4] = [
    ("d", 10),
    ("d/a.txt", 400),
    ("d/sub", 20),
    ("d/sub/b.txt", 3),
];

fn date(days_before: u64) -> SystemTime {
    // An even second: a zip keeps two of them apart at best.
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_704_067_200 + 4 - days_before * 86_400)
}

/// A folder `d` with a file and a subfolder with another, every one dated.
fn dated_tree(root: &Path) {
    fs::create_dir_all(root.join("d/sub")).unwrap();
    let (files, folders): (Vec<_>, Vec<_>) =
        ITEMS.into_iter().partition(|(name, _)| name.contains('.'));
    for (name, days) in files {
        let mut file = File::create(root.join(name)).unwrap();
        file.write_all(name.as_bytes()).unwrap();
        file.set_modified(date(days)).unwrap();
    }
    let folders: Vec<_> = folders
        .into_iter()
        .map(|(name, days)| (PathBuf::from(name), date(days)))
        .collect();
    super::super::dates::set_folders(root, &folders);
    assert_dates(root, "the tree itself");
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

fn assert_dates(out: &Path, what: &str) {
    for (name, days) in ITEMS {
        assert_eq!(modified(&out.join(name)), date(days), "{what}: {name}");
    }
}

fn extracted(sb: &Sandbox, archive: &Path, workers: usize) -> PathBuf {
    let name = archive.file_name().unwrap().to_string_lossy();
    let out = sb.0.join(format!("out-{name}-{workers}"));
    let cancel = AtomicBool::new(false);
    let options = ExtractOptions {
        workers,
        ..opts(&cancel, &|_| {})
    };
    extract(archive, &out, archive_kind(&name).unwrap(), &options).unwrap();
    out
}

/// A zip Arke made has local times only.
#[test]
fn a_zip_gives_back_the_dates_it_was_made_with() {
    let sb = Sandbox::new("dates-zip");
    dated_tree(&sb.0);
    // Enough files for several threads.
    for i in 0..40 {
        let file = File::create(sb.0.join(format!("d/sub/{i}"))).unwrap();
        file.set_modified(date(i)).unwrap();
    }
    let folders = [
        (PathBuf::from("d"), date(10)),
        (PathBuf::from("d/sub"), date(20)),
    ];
    super::super::dates::set_folders(&sb.0, &folders);
    let zip = sb.0.join("made.zip");
    let cancel = AtomicBool::new(false);
    let options = CompressOptions {
        cancel: &cancel,
        progress: &|_| {},
        local_time: &east_of_utc,
    };
    compress(&[sb.0.join("d")], &zip, &options).unwrap();
    for workers in [1, 4] {
        let out = extracted(&sb, &zip, workers);
        assert_dates(&out, "zip");
        for i in 0..40 {
            assert_eq!(modified(&out.join(format!("d/sub/{i}"))), date(i));
        }
        // Moved up one level, as the app does with the one folder of an archive (#450).
        flatten_single_folder(&out).unwrap();
        assert_eq!(modified(&out.join("sub")), date(20));
    }
}

#[test]
fn a_tar_gives_back_its_dates() {
    let sb = Sandbox::new("dates-tar");
    dated_tree(&sb.0);
    let path = sb.0.join("made.tar");
    let mut tar = tar::Builder::new(File::create(&path).unwrap());
    tar.append_dir_all("d", sb.0.join("d")).unwrap();
    tar.finish().unwrap();
    drop(tar);
    assert_dates(&extracted(&sb, &path, 1), "tar");
}

/// The formats Windows' own tar.exe writes: a zip with the exact UTC times beside the local ones,
/// a 7z, and an xz tar through each of the two system readers.
#[cfg(windows)]
#[test]
fn archives_of_windows_tar_give_back_their_dates() {
    let Some(tar) = system_tar() else {
        return;
    };
    let sb = Sandbox::new("dates-system");
    dated_tree(&sb.0);
    for (name, format) in [
        ("made.zip", "zip"),
        ("made.7z", "7zip"),
        ("made.tar.xz", "pax"),
    ] {
        let path = sb.0.join(name);
        let xz = format == "pax";
        let made = run_tar(&[
            "--format".as_ref(),
            format.as_ref(),
            if xz { "-cJf" } else { "-cf" }.as_ref(),
            path.as_os_str(),
            "-C".as_ref(),
            sb.0.as_os_str(),
            "d".as_ref(),
        ]);
        // An older tar.exe doesn't write them all.
        if !made {
            continue;
        }
        let out = extracted(&sb, &path, 1);
        for (item, days) in ITEMS {
            // tar.exe keeps fractions, the file system's own steps of 100 ns.
            assert_eq!(modified(&out.join(item)), date(days), "{name}: {item}");
        }
        if xz {
            let cancel = AtomicBool::new(false);
            let options = opts(&cancel, &|_| {});
            let kind = ArchiveKind::TarXz;
            let streamed = sb.0.join("streamed");
            let places = Places::everything(&streamed);
            bsdtar::extract(&tar, kind, &path, &places, &options).unwrap();
            assert_dates(&streamed, "through tar.exe's stream");
            let staged = sb.0.join("staged");
            let places = Places::everything(&staged);
            bsdtar::extract_staged(&tar, kind, &path, None, &places, &options).unwrap();
            assert_dates(&staged, "extracted by tar.exe");
        }
    }
}

/// What the dates cost: many small files in many folders, with and without them (a zip of local
/// times only, whose dates can't be told without a clock).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(clippy::print_stderr, reason = "the result")]
fn dates_cost_next_to_nothing() {
    let sb = Sandbox::new("dates-speed");
    let zip = sb.0.join("many.zip");
    let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
    let time = zip::DateTime::from_date_and_time(2020, 2, 2, 2, 2, 2).unwrap();
    let options = SimpleFileOptions::default().last_modified_time(time);
    for i in 0..200 {
        if i % 10 == 0 {
            let folder = format!("d{}", i / 10);
            writer.add_directory(folder, options).unwrap();
        }
        let name = format!("d{}/{i}.txt", i / 10);
        writer.start_file(name, options).unwrap();
        writer.write_all(&[b'x'; 2000]).unwrap();
    }
    writer.finish().unwrap();
    let cancel = AtomicBool::new(false);
    let run = |local_time: &(dyn Fn(SystemTime) -> Option<[u16; 6]> + Sync), workers| {
        let out = sb.0.join("out");
        let options = ExtractOptions {
            local_time,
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
        for _ in 0..7 {
            without.push(run(&|_| None, workers));
            with.push(run(&east_of_utc, workers));
        }
        without.sort();
        with.sort();
        eprintln!(
            "{workers} threads, 200 files, median: {:?} without dates, {:?} with",
            without[3], with[3]
        );
    }
}

/// A folder that was there is the user's: it isn't dated by the archive, only what is new is.
#[test]
fn a_folder_already_there_keeps_its_own_date() {
    let sb = Sandbox::new("dates-there");
    dated_tree(&sb.0);
    let path = sb.0.join("made.tar");
    let mut tar = tar::Builder::new(File::create(&path).unwrap());
    tar.append_dir_all("d", sb.0.join("d")).unwrap();
    tar.append_dir_all("new", sb.0.join("d/sub")).unwrap();
    tar.finish().unwrap();
    drop(tar);
    let out = sb.0.join("out");
    fs::create_dir_all(out.join("D")).unwrap();
    let cancel = AtomicBool::new(false);
    extract(&path, &out, ArchiveKind::Tar, &opts(&cancel, &|_| {})).unwrap();
    assert_ne!(modified(&out.join("D")), date(10));
    assert_eq!(modified(&out.join("new")), date(20));
    assert_eq!(modified(&out.join("new/b.txt")), date(3));
}
