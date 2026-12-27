// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the index of a set of drives: a saved file per drive, added and removed drives, merges
//! of one drive, and an index of several drives saved before.

use super::*;
use crate::fs::WatchEvent;
use crate::index::IndexHit;
use crate::index_query::NameMatch;
use crate::index_service::set::{drive_file, newest_header};

/// Two drives, `C:\Users\me` with a report and `D:\data` with a sheet.
fn two_drives() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\Users\me",
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    fs.insert_dir(
        r"D:\data",
        vec![Entry::new("sheet.xlsx", EntryKind::File, 1, None, 0)],
    );
    fs
}

/// Options of a set over `roots`, saved at `cache`; a saved index stays fresh for the test.
fn set_opts(cache: &Path, roots: &[&str]) -> IndexOptions {
    IndexOptions {
        roots: roots.iter().map(PathBuf::from).collect(),
        refresh_after: Duration::from_hours(1),
        ..opts(Some(cache.to_path_buf()))
    }
}

fn found_in(set: &IndexSet, query: &str) -> Vec<String> {
    let mut out: Vec<String> = set
        .search(query, Clock::default(), 10, false)
        .iter()
        .map(|h| h.path.display().to_string())
        .collect();
    out.sort();
    out
}

/// Waits until both drives' items are found.
fn wait_both(set: &IndexSet) {
    wait("both drives", || {
        found_in(set, "report.docx").len() == 1 && found_in(set, "sheet.xlsx").len() == 1
    });
    wait("ready", || {
        let s = set.status();
        s.count.is_some() && s.scanning.is_none()
    });
}

/// When the newest index saved at `file` (or its alternate, which a merge writes while `file` is
/// mapped) was built.
fn built_at(file: &Path) -> std::time::SystemTime {
    newest_header(file).unwrap().1.built_at
}

/// Each drive is indexed and saved on its own, and searched as one.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn each_drive_has_its_own_file() {
    let (dir, cache, _tmp) = temp_cache("set-files");
    let fs = two_drives();
    let set = IndexSet::start(fs, set_opts(&cache, &[r"C:\", r"D:\"]), || {});
    wait_both(&set);
    for (root, name) in [(r"C:\", "index-drive-c.bin"), (r"D:\", "index-drive-d.bin")] {
        let file = drive_file(&cache, Path::new(root));
        assert_eq!(file, dir.join(name));
        assert_eq!(
            Index::read_header(&file).unwrap().roots,
            [PathBuf::from(root)]
        );
    }
    assert!(!cache.exists(), "no file of all drives");
    assert_eq!(set.rebuilds(), 2);
    assert_eq!(
        set.root_status()
            .iter()
            .map(|s| s.root.clone())
            .collect::<Vec<_>>(),
        [PathBuf::from(r"C:\"), PathBuf::from(r"D:\")]
    );
}

/// A drive added later is built alone: the other's index is loaded as it was saved. A drive gone
/// leaves the others as they were, and its file stays for when it comes back.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn adding_or_removing_a_drive_leaves_the_others() {
    let (_, cache, _tmp) = temp_cache("set-add");
    let fs = two_drives();
    let c = drive_file(&cache, Path::new(r"C:\"));
    let d = drive_file(&cache, Path::new(r"D:\"));
    {
        let set = IndexSet::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            set_opts(&cache, &[r"C:\"]),
            || {},
        );
        wait("C:", || found_in(&set, "report.docx").len() == 1);
        assert!(!d.exists());
    }
    let c_built = built_at(&c);
    {
        let set = IndexSet::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            set_opts(&cache, &[r"C:\", r"D:\"]),
            || {},
        );
        wait_both(&set);
        assert_eq!(set.rebuilds(), 1, "only D: built");
        assert_eq!(built_at(&c), c_built, "C: not written again");
        assert!(d.exists());
    }
    let d_built = built_at(&d);
    let set = IndexSet::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        set_opts(&cache, &[r"C:\"]),
        || {},
    );
    wait("C: alone", || found_in(&set, "report.docx").len() == 1);
    assert!(found_in(&set, "sheet.xlsx").is_empty());
    assert_eq!(set.rebuilds(), 0);
    assert_eq!(built_at(&c), c_built);
    assert_eq!(built_at(&d), d_built, "kept while the drive is away");
}

/// Changes on one drive merge into its file alone; the other drive's file isn't written.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merge_rewrites_only_its_drive() {
    let (_, cache, _tmp) = temp_cache("set-merge");
    let fs = two_drives();
    let me = Path::new(r"C:\Users\me");
    let set = IndexSet::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        set_opts(&cache, &[r"C:\", r"D:\"]),
        || {},
    );
    wait_both(&set);
    let c = drive_file(&cache, Path::new(r"C:\"));
    let d = drive_file(&cache, Path::new(r"D:\"));
    let (c_built, d_built) = (built_at(&c), built_at(&d));
    for i in 0..=OVERLAY_MAX {
        let name = format!("note-{i}.txt");
        fs.add_file(me, &name, 1);
        fs.emit(
            Path::new(r"C:\"),
            &WatchEvent::Changed(vec![me.join(&name)]),
        );
        wait("change recorded", || {
            set.merges() > 0 || found_in(&set, &name).len() == 1
        });
    }
    wait("merged", || set.merges() == 1);
    wait("C: written", || built_at(&c) > c_built);
    assert_eq!(built_at(&d), d_built, "D: not written");
    assert_eq!(set.rebuilds(), 2, "the first builds only");
    // A fuzzy query: `note-13.txt` has the letters of `note-3.txt` in order too.
    assert!(found_in(&set, "note-3.txt").contains(&r"C:\Users\me\note-3.txt".to_owned()));
    assert_eq!(found_in(&set, "sheet.xlsx"), [r"D:\data\sheet.xlsx"]);
}

/// Saves an index of both drives as one file, as before 0.14.1.
fn saved_together(fs: &Arc<FakeFs>, cache: &Path) {
    let svc = IndexService::start(
        Arc::clone(fs) as Arc<dyn Fs>,
        set_opts(cache, &[r"C:\", r"D:\"]),
        || {},
    );
    wait("saved together", || {
        ready(&svc) && found(&svc, "sheet").len() == 1
    });
}

/// An index of several drives saved before is used as it is, without a rebuild; its next merge
/// writes a file per drive, and the drives go on from those.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_index_saved_together_is_used_then_split_at_a_merge() {
    let (_, cache, _tmp) = temp_cache("set-upgrade");
    let fs = two_drives();
    saved_together(&fs, &cache);
    let together = built_at(&cache);
    let me = Path::new(r"C:\Users\me");
    let set = IndexSet::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        set_opts(&cache, &[r"C:\", r"D:\"]),
        || {},
    );
    wait_both(&set);
    assert_eq!(set.rebuilds(), 0, "used as it is");
    let c = drive_file(&cache, Path::new(r"C:\"));
    let d = drive_file(&cache, Path::new(r"D:\"));
    assert!(!c.exists() && !d.exists());
    for i in 0..=OVERLAY_MAX {
        let name = format!("note-{i}.txt");
        fs.add_file(me, &name, 1);
        fs.emit(
            Path::new(r"C:\"),
            &WatchEvent::Changed(vec![me.join(&name)]),
        );
        wait("change recorded", || {
            c.exists() || found_in(&set, &name).len() == 1
        });
    }
    wait("split", || c.exists() && d.exists());
    assert!(built_at(&c) > together && built_at(&d) > together);
    // Each drive's own index now, its own items only.
    let c_index = Index::open(&c).unwrap();
    assert_eq!(c_index.roots(), [PathBuf::from(r"C:\")]);
    let d_index = Index::open(&d).unwrap();
    assert_eq!(d_index.roots(), [PathBuf::from(r"D:\")]);
    assert_eq!(d_index.len(), 3, r"D:\, data, sheet.xlsx");
    drop((c_index, d_index));
    wait_both(&set);
    // A fuzzy query: `note-13.txt` has the letters of `note-3.txt` in order too.
    wait("notes", || {
        found_in(&set, "note-3.txt").contains(&r"C:\Users\me\note-3.txt".to_owned())
    });
    assert_eq!(set.rebuilds(), 0, "split, not walked");
    drop(set);
    // The next start takes the drives' files and lets the one of both go.
    let set = IndexSet::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        set_opts(&cache, &[r"C:\", r"D:\"]),
        || {},
    );
    wait_both(&set);
    assert_eq!(set.rebuilds(), 0);
    assert!(!cache.exists(), "the file of both drives is gone");
}

/// An index of several drives saved before, one of which is gone at a start: split into a file
/// per drive at once, without walking either.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_index_saved_together_is_split_when_a_drive_goes() {
    let (_, cache, _tmp) = temp_cache("set-gone");
    let fs = two_drives();
    saved_together(&fs, &cache);
    let walked = fs.read_dir_calls();
    let set = IndexSet::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        set_opts(&cache, &[r"C:\"]),
        || {},
    );
    wait("C:", || found_in(&set, "report.docx").len() == 1);
    assert!(found_in(&set, "sheet.xlsx").is_empty());
    assert_eq!(set.rebuilds(), 0, "split, not walked");
    assert_eq!(fs.read_dir_calls(), walked);
    assert!(!cache.exists());
    let d = drive_file(&cache, Path::new(r"D:\"));
    assert_eq!(
        Index::open(&d).unwrap().len(),
        3,
        "kept for when D: is back"
    );
}

/// The drives are searched at once, and the best hits of all come back as one list: the same
/// as each drive's best put together, best first, at most `limit`.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_drives_are_searched_at_once_best_first() {
    let (_, cache, _tmp) = temp_cache("set-search");
    let fs = FakeFs::new();
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(
        r"C:\Users\me",
        vec![file("report.docx"), file("old-report-draft.docx")],
    );
    fs.insert_dir(
        r"D:\data",
        vec![file("report.txt"), file("quarterly-report-final.pdf")],
    );
    let set = IndexSet::start(fs, set_opts(&cache, &[r"C:\", r"D:\"]), || {});
    wait("both drives", || found_in(&set, "report").len() == 4);
    let cancel = AtomicBool::new(false);
    for limit in [1, 2, 3, 10] {
        let together = set
            .search_until(
                "report",
                Clock::default(),
                NameMatch::Any,
                limit,
                false,
                &cancel,
            )
            .unwrap();
        let mut each: Vec<IndexHit> = set
            .parts()
            .iter()
            .flat_map(|part| {
                part.search_until(
                    "report",
                    Clock::default(),
                    NameMatch::Any,
                    limit,
                    false,
                    &cancel,
                )
                .unwrap()
            })
            .collect();
        each.sort_by_key(|hit| std::cmp::Reverse(hit.score()));
        each.truncate(limit);
        assert_eq!(together, each, "limit {limit}");
        assert!(
            together.windows(2).all(|w| w[0].score() >= w[1].score()),
            "best first"
        );
    }
}

/// Whether two drives' first builds run at once: each drive's folder hangs, and a build that
/// reached its own while the other's hangs ran beside it.
fn built_at_once(drives: Vec<RootDrive>) -> bool {
    let (_, cache, _tmp) = temp_cache("set-turns");
    let fs = two_drives();
    let (c, d) = (Path::new(r"C:\Users\me"), Path::new(r"D:\data"));
    fs.hang(c);
    fs.hang(d);
    let set = IndexSet::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        IndexOptions {
            drives,
            ..set_opts(&cache, &[r"C:\", r"D:\"])
        },
        || {},
    );
    let listed = || fs.listings_of(c) + fs.listings_of(d);
    wait("a build reached its folder", || listed() >= 1);
    // Time for the other to get there too, unless it waits for its turn.
    std::thread::sleep(Duration::from_millis(200));
    let at_once = listed() >= 2;
    fs.release_all();
    wait_both(&set);
    at_once
}

/// Drives on different disks build at once; the partitions of one hard disk take turns; drives
/// without a seek penalty build at once, as one build of all of them went.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn drives_build_at_once_unless_they_share_a_hard_disk() {
    let seeking = |disk: &str| RootDrive::Seeking(disk.to_owned());
    assert!(built_at_once(vec![seeking("disk0"), seeking("disk1")]));
    assert!(built_at_once(vec![
        RootDrive::Parallel,
        RootDrive::Parallel
    ]));
    assert!(!built_at_once(vec![seeking("disk0"), seeking("disk0")]));
}
