// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the index status data: changes per folder over the last hour, and each root's
//! item count and last change (#884).

use super::*;
use crate::fs::WatchEvent;
use crate::index_service::HOT_FOLDERS_KEPT;
use crate::index_service::hot::HotFolders;

/// A table counting over a 60 s window (slices of 5 s) from `start`.
fn table(start: Instant) -> HotFolders {
    HotFolders::new(Duration::from_secs(60), start)
}

#[test]
fn changes_are_counted_per_folder_with_a_threshold_and_a_maximum() {
    let start = Instant::now();
    let mut hot = table(start);
    let counts = [(r"C:\a", 50), (r"C:\b", 30), (r"C:\c", 20), (r"C:\d", 5)];
    for (dir, n) in counts {
        for _ in 0..n {
            hot.add(Path::new(dir), start);
        }
    }
    let at = start + Duration::from_secs(1);
    // Most changed first, only those above the threshold (not equal to it).
    assert_eq!(
        hot.busiest(20, 10, at),
        [(PathBuf::from(r"C:\a"), 50), (PathBuf::from(r"C:\b"), 30)]
    );
    assert_eq!(hot.busiest(19, 10, at).len(), 3);
    assert_eq!(hot.busiest(0, 10, at).len(), 4);
    // At most `max`, keeping the busiest.
    assert_eq!(
        hot.busiest(0, 2, at),
        [(PathBuf::from(r"C:\a"), 50), (PathBuf::from(r"C:\b"), 30)]
    );
    assert!(hot.busiest(0, 0, at).is_empty());
    assert!(hot.busiest(50, 10, at).is_empty());
}

#[test]
fn old_counts_age_out_of_the_window() {
    let start = Instant::now();
    let mut hot = table(start);
    let dir = Path::new(r"C:\busy");
    for _ in 0..10 {
        hot.add(dir, start);
    }
    // Half a window later, more.
    let later = start + Duration::from_secs(30);
    for _ in 0..4 {
        hot.add(dir, later);
    }
    let total = |hot: &HotFolders, at: Instant| hot.busiest(0, 1, at).first().map(|(_, n)| *n);
    assert_eq!(total(&hot, later), Some(14), "both still inside the window");
    // Past the window for the first ten, not for the last four.
    assert_eq!(total(&hot, start + Duration::from_secs(70)), Some(4));
    // Past the window for all.
    assert_eq!(total(&hot, start + Duration::from_secs(120)), None);
    // And a change after a long quiet time starts from nothing.
    hot.add(dir, start + Duration::from_secs(300));
    assert_eq!(total(&hot, start + Duration::from_secs(301)), Some(1));
}

#[test]
fn the_table_stays_small_and_keeps_the_busiest() {
    let start = Instant::now();
    let mut hot = table(start);
    let busy = Path::new(r"C:\busy");
    for _ in 0..100 {
        hot.add(busy, start);
    }
    for i in 0..HOT_FOLDERS_KEPT * 3 {
        hot.add(Path::new(&format!(r"C:\once\{i}")), start);
        assert!(hot.len() <= HOT_FOLDERS_KEPT);
    }
    assert_eq!(hot.busiest(50, 5, start), [(busy.to_path_buf(), 100)]);
}

/// Each drive's busiest folders are listed, however much busier the system drive is.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn busiest_folders_are_listed_for_every_drive() {
    let (a, b, x) = (
        PathBuf::from(r"C:\a"),
        PathBuf::from(r"C:\b"),
        PathBuf::from(r"D:\x"),
    );
    let fs = FakeFs::new();
    for dir in [&a, &b, &x] {
        fs.insert_dir(dir, Vec::new());
    }
    let options = IndexOptions {
        roots: vec![PathBuf::from(r"C:\"), PathBuf::from(r"D:\")],
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options, || {});
    wait("index built", || ready(&svc));
    let emit = |dir: &Path, count: usize| {
        let root = dir.ancestors().last().unwrap_or(dir).to_path_buf();
        for i in 0..count {
            let name = format!("file{i}.txt");
            fs.add_file(dir, &name, 1);
            fs.emit(&root, &WatchEvent::Changed(vec![dir.join(&name)]));
        }
    };
    emit(&a, 6);
    emit(&b, 4);
    emit(&x, 1);
    let total = || svc.hot_folders(0, 10).iter().map(|(_, n)| *n).sum::<u32>();
    wait("changes counted", || total() == 11);
    assert_eq!(svc.hot_folders(0, 2), [(a.clone(), 6), (b, 4)]);
    assert_eq!(svc.hot_folders_per_root(0, 1), [(a, 6), (x, 1)]);
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_service_counts_what_it_records_but_not_excluded_folders() {
    let me = Path::new(r"C:\Users\me");
    let (busy, quiet, skipped) = (me.join("busy"), me.join("quiet"), me.join("skipped"));
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![
            Entry::new("busy", EntryKind::Dir, 0, None, 0),
            Entry::new("quiet", EntryKind::Dir, 0, None, 0),
            Entry::new("skipped", EntryKind::Dir, 0, None, 0),
        ],
    );
    for dir in [&busy, &quiet, &skipped] {
        fs.insert_dir(dir, Vec::new());
    }
    let options = IndexOptions {
        excluded: vec![skipped.clone()],
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options, || {});
    wait("index built", || ready(&svc));
    let emit = |dir: &Path, count: usize| {
        for i in 0..count {
            let name = format!("file{i}.txt");
            fs.add_file(dir, &name, 1);
            fs.emit(
                Path::new(r"C:\"),
                &WatchEvent::Changed(vec![dir.join(&name)]),
            );
        }
    };
    // Fewer than the test build's OVERLAY_MAX (20) in all, or the changes are merged.
    emit(&busy, 12);
    emit(&quiet, 3);
    emit(&skipped, 12);
    let total = || svc.hot_folders(0, 10).iter().map(|(_, n)| *n).sum::<u32>();
    wait("changes counted", || total() == 15);
    assert_eq!(
        svc.hot_folders(0, 10),
        [(busy.clone(), 12), (quiet, 3)],
        "nothing counted for the excluded folder"
    );
    // The threshold and the maximum, through the service.
    assert_eq!(svc.hot_folders(3, 10), [(busy.clone(), 12)]);
    assert_eq!(svc.hot_folders(0, 1), [(busy, 12)]);
    assert!(svc.hot_folders(12, 10).is_empty());
    // Two hours later they're all gone.
    let later = Instant::now() + Duration::from_hours(2);
    assert!(svc.hot_folders_at(0, 10, later).is_empty());
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn each_root_has_its_item_count_and_time_of_the_last_change() {
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![
            Entry::new("a.txt", EntryKind::File, 1, None, 0),
            Entry::new("b.txt", EntryKind::File, 1, None, 0),
        ],
    );
    fs.insert_dir(Path::new(r"D:\"), Vec::new());
    let options = IndexOptions {
        roots: vec![PathBuf::from(r"C:\"), PathBuf::from(r"D:\")],
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options, || {});
    wait("index built", || ready(&svc));
    // Counted in the background: first without the numbers, then with them.
    wait("counted", || {
        svc.root_status().iter().all(|r| r.items.is_some())
    });
    let first = svc.root_status();
    assert_eq!(first[0].root, PathBuf::from(r"C:\"));
    assert_eq!(first[1].root, PathBuf::from(r"D:\"));
    let c_items = first[0].items.expect("counted");
    assert!(
        c_items >= 4,
        "C:\\ holds Users, me and two files: {c_items}"
    );
    assert!(first[1].items.expect("counted") <= 1, "D:\\ is empty");
    let built = first[0].changed_at.expect("an index was built");
    assert_eq!(first[1].changed_at, Some(built), "nothing changed since");

    // A change under C:\ moves its time (and only its time).
    fs.add_file(me, "c.txt", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("c.txt")]),
    );
    wait("C changed", || {
        svc.root_status()[0].changed_at.is_some_and(|at| at > built)
    });
    let after = svc.root_status();
    assert_eq!(after[1].changed_at, Some(built), "D:\\ didn't change");
    assert_eq!(
        after[0].items,
        Some(c_items),
        "counted for the index as built"
    );
}
