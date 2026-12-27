// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of rebuilds: first builds, incremental rewalks, what is skipped, and why each started.

use std::time::SystemTime;

use super::*;
use crate::fs::WatchEvent;

/// Before the first index exists, searches see what the walk has found so far.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_first_build_is_searchable_before_it_ends() {
    let fs = FakeFs::new();
    let dir = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(r"C:\", vec![dir("a"), dir("b"), dir("slow")]);
    fs.insert_dir(r"C:\a", vec![file("found.txt")]);
    fs.insert_dir(r"C:\b", vec![file("other.txt")]);
    fs.set_delay(r"C:\b", Duration::from_millis(50));
    fs.insert_dir(r"C:\slow", vec![file("late.txt")]);
    fs.hang(r"C:\slow");
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        IndexOptions {
            threads: 3,
            ..opts(None)
        },
        || {},
    );
    wait("partial results", || {
        found(&svc, "found") == [r"C:\a\found.txt"]
    });
    assert!(svc.status().scanning.is_some(), "still walking");
    assert!(found(&svc, "late").is_empty());
    fs.release_all();
    wait("built", || ready(&svc));
    assert_eq!(found(&svc, "late"), [r"C:\slow\late.txt"]);
}

/// With `incremental`, a rewalk lists again only folders that may have changed; one the user
/// asks for lists everything.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn incremental_rebuilds_list_only_changed_folders() {
    let fs = FakeFs::new();
    let then = Some(std::time::UNIX_EPOCH + Duration::from_secs(1_000));
    let dir = |name: &str| Entry::new(name, EntryKind::Dir, 0, then, 0);
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(r"C:\", vec![dir("a"), dir("b")]);
    fs.insert_dir(r"C:\a", vec![file("a.txt")]);
    fs.insert_dir(r"C:\b", vec![file("b.txt")]);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        IndexOptions {
            incremental: true,
            refresh_after: Duration::from_hours(1),
            ..opts(None)
        },
        || {},
    );
    wait("built", || ready(&svc));
    let calls = fs.read_dir_calls();
    svc.shared.request_build(Rebuild::Stale);
    wait("rewalked", || svc.rebuilds() == 2 && ready(&svc));
    assert_eq!(
        fs.read_dir_calls() - calls,
        1,
        "only the root is listed again"
    );
    assert_eq!(found(&svc, "b.txt"), [r"C:\b\b.txt"]);
    svc.rebuild();
    wait("rebuilt", || svc.rebuilds() == 3 && ready(&svc));
    assert_eq!(fs.read_dir_calls() - calls, 4);
}

/// A rewalk while the share is offline keeps the index there is instead of an empty one.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_offline_share_keeps_its_index() {
    let fs = share_fs();
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, share_opts(None), || {});
    wait("built", || ready(&svc));
    fs.remove_dir(Path::new(r"\\nas\s"));
    svc.rebuild();
    wait("rewalked", || {
        svc.rebuilds() >= 2 && !svc.shared.building.load(Ordering::Acquire)
    });
    assert_eq!(svc.status().count, Some(3));
    assert_eq!(found(&svc, "plan"), [r"\\nas\s\docs\plan.txt"]);
}

/// Rewalks are incremental, but at least once a week a full walk catches what they can't
/// see (files changed in place in folders taken over).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn incremental_rewalks_still_walk_fully_every_week() {
    let fs = share_fs();
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, share_opts(None), || {});
    wait("built", || ready(&svc));
    let calls = fs.read_dir_calls();
    let week_ago = crate::index::unix_secs(SystemTime::now()) - FULL_WALK_EVERY.as_secs();
    *svc.shared.last_full_walk.lock() = Some(week_ago);
    svc.shared.request_build(Rebuild::Stale);
    wait("rewalked", || svc.rebuilds() == 2 && ready(&svc));
    assert_eq!(fs.read_dir_calls() - calls, 2, "everything listed again");
    let calls = fs.read_dir_calls();
    svc.shared.request_build(Rebuild::Stale);
    wait("refreshed", || svc.rebuilds() == 3 && ready(&svc));
    assert_eq!(fs.read_dir_calls() - calls, 1, "then incremental again");
}

/// Skip build folders: `node_modules` and Rust `target` are not entered (the folder itself is
/// findable); a `target` without `Cargo.toml` is indexed normally. Watch events inside are
/// ignored.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn skips_build_folders_when_asked() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\proj",
        vec![
            Entry::new("node_modules", EntryKind::Dir, 0, None, 0),
            Entry::new("target", EntryKind::Dir, 0, None, 0),
            Entry::new("Cargo.toml", EntryKind::File, 1, None, 0),
            Entry::new("main-report.rs", EntryKind::File, 1, None, 0),
        ],
    );
    fs.insert_dir(
        r"C:\proj\node_modules",
        vec![Entry::new("lib-report.js", EntryKind::File, 1, None, 0)],
    );
    fs.insert_dir(
        r"C:\proj\target",
        vec![Entry::new("build-report.o", EntryKind::File, 1, None, 0)],
    );
    fs.insert_dir(
        r"C:\photos",
        vec![Entry::new("target", EntryKind::Dir, 0, None, 0)],
    );
    fs.insert_dir(
        r"C:\photos\target",
        vec![Entry::new("trip-report.jpg", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        IndexOptions {
            skip_build_dirs: true,
            ..opts(None)
        },
        || {},
    );
    wait("index built", || ready(&svc));
    let mut hits = found(&svc, "report");
    hits.sort();
    assert_eq!(
        hits,
        [
            r"C:\photos\target\trip-report.jpg",
            r"C:\proj\main-report.rs"
        ]
    );
    assert_eq!(found(&svc, "node_modules"), [r"C:\proj\node_modules"]);

    fs.add_file(Path::new(r"C:\proj\target"), "new-report.o", 1);
    fs.add_file(Path::new(r"C:\proj"), "new-report.md", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![
            PathBuf::from(r"C:\proj\target\new-report.o"),
            PathBuf::from(r"C:\proj\new-report.md"),
        ]),
    );
    wait("new file in project", || {
        found(&svc, "new-report").len() == 1
    });
    assert_eq!(found(&svc, "new-report"), [r"C:\proj\new-report.md"]);
}

/// Excluded folders: findable themselves, contents not indexed (case-insensitive), watch events
/// inside ignored. Changing the exclusions invalidates the saved index.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn excluded_folders_are_not_indexed_and_invalidate_the_cache() {
    let (_, cache, _tmp) = temp_cache("excluded");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\",
        vec![
            Entry::new("Games", EntryKind::Dir, 0, None, 0),
            Entry::new("Work", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(
        r"C:\Games",
        vec![Entry::new("level-report.dat", EntryKind::File, 1, None, 0)],
    );
    fs.insert_dir(
        r"C:\Work",
        vec![Entry::new("q3-report.docx", EntryKind::File, 1, None, 0)],
    );
    let excluded = |list: &[&str]| IndexOptions {
        excluded: list.iter().map(PathBuf::from).collect(),
        ..opts(Some(cache.clone()))
    };
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            excluded(&[r"c:\games\"]),
            || {},
        );
        wait("index built", || ready(&svc));
        assert_eq!(found(&svc, "report"), [r"C:\Work\q3-report.docx"]);
        assert_eq!(found(&svc, "games"), [r"C:\Games"]);
        fs.add_file(Path::new(r"C:\Games"), "new-report.sav", 1);
        fs.add_file(Path::new(r"C:\Work"), "new-report.md", 1);
        fs.emit(
            Path::new(r"C:\"),
            &WatchEvent::Changed(vec![
                PathBuf::from(r"C:\Games\new-report.sav"),
                PathBuf::from(r"C:\Work\new-report.md"),
            ]),
        );
        wait("new file", || !found(&svc, "new-report").is_empty());
        assert_eq!(found(&svc, "new-report"), [r"C:\Work\new-report.md"]);
    }
    // Removing the exclusion while closed: the folder is listed again (by a rebuild, or without
    // one when the checkpoint says which exclusions the index followed).
    let svc = IndexService::start(fs, excluded(&[]), || {});
    wait("rebuild", || found(&svc, "level-report").len() == 1);
    drop(svc);
}

/// Leaving a folder out while the index is in use takes what is inside it out of the index there
/// is, without a rebuild, and the folder can come back the same way.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn exclusions_change_while_the_index_answers() {
    let (_, cache, _tmp) = temp_cache("live-excluded");
    let fs = FakeFs::new();
    let dir = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(r"C:\", vec![dir("Games"), dir("Work")]);
    fs.insert_dir(r"C:\Games", vec![file("level-report.dat")]);
    fs.insert_dir(r"C:\Work", vec![file("q3-report.docx")]);
    let allowed = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let can_build = Arc::clone(&allowed);
    let options = IndexOptions {
        can_build: Arc::new(move || can_build.load(Ordering::Relaxed)),
        refresh_after: Duration::from_hours(1),
        ..opts(Some(cache))
    };
    let svc = IndexService::start(fs, options, || {});
    wait("index built", || ready(&svc));
    assert_eq!(found(&svc, "report").len(), 2);
    let built = svc.rebuilds();

    // Not even a build allowed: leaving a folder out needs none.
    allowed.store(false, Ordering::Relaxed);
    svc.set_excluded(vec![PathBuf::from(r"C:\Games")]);
    wait("left out", || {
        found(&svc, "report") == [r"C:\Work\q3-report.docx"]
    });
    assert_eq!(
        found(&svc, "games"),
        [r"C:\Games"],
        "the folder itself stays"
    );
    assert_eq!(svc.rebuilds(), built, "no rebuild");
    svc.set_excluded(vec![PathBuf::from(r"c:\games\")]);
    assert_eq!(svc.rebuilds(), built, "the same folder: nothing to do");

    // Added back: listed again, no rebuild either.
    svc.set_excluded(Vec::new());
    wait("back again", || found(&svc, "report").len() == 2);
    assert_eq!(svc.rebuilds(), built);
}

/// Who asks for the status only when told of a change, as the app does, has the right one in the
/// end: not "building" from while the index was brought in line with other exclusions.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_last_change_told_of_finds_it_ready() {
    let fs = FakeFs::new();
    let dir = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(r"C:\", vec![dir("Games"), dir("Work")]);
    fs.insert_dir(r"C:\Games", vec![file("level-report.dat")]);
    fs.insert_dir(r"C:\Work", vec![file("q3-report.docx")]);
    let service = Arc::new(Mutex::new(std::sync::Weak::<IndexService>::new()));
    let was_ready = Arc::new(AtomicBool::new(false));
    let on_change = {
        let (service, was_ready) = (Arc::clone(&service), Arc::clone(&was_ready));
        move || {
            let svc = service.lock().upgrade();
            if let Some(svc) = svc {
                was_ready.store(ready(&svc), Ordering::Release);
            }
        }
    };
    let options = IndexOptions {
        refresh_after: Duration::from_hours(1),
        ..opts(None)
    };
    let svc = Arc::new(IndexService::start(fs, options, on_change));
    wait("index built", || ready(&svc));
    *service.lock() = Arc::downgrade(&svc);

    svc.set_excluded(vec![PathBuf::from(r"C:\Games")]);
    wait("left out", || {
        found(&svc, "report") == [r"C:\Work\q3-report.docx"]
    });
    wait("told once it is ready", || {
        was_ready.load(Ordering::Acquire)
    });
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn exclusion_rules_compare_paths_loosely() {
    let rules = BuildRules {
        skip_build_dirs: false,
        excluded: vec![PathBuf::from(r"D:\Media\"), PathBuf::from(r"E:\")],
        ..BuildRules::default()
    };
    assert!(rules.is_inside_excluded(Path::new(r"d:\media\a.mp4")));
    assert!(!rules.is_inside_excluded(Path::new(r"D:\Media")));
    assert!(!rules.is_inside_excluded(Path::new(r"D:\Media2\a.mp4")));
    assert!(rules.is_inside_excluded(Path::new(r"E:\x")));
    assert_eq!(BuildRules::default().fingerprint(), 0);
    let same = BuildRules {
        skip_build_dirs: true,
        excluded: vec![PathBuf::from(r"e:\"), PathBuf::from(r"d:\media")],
        ..BuildRules::default()
    };
    assert_eq!(rules.fingerprint(), same.fingerprint());
    assert_ne!(rules.fingerprint(), 0);
}

/// Tight resources (`can_build` says no): no walk, status shows deferred; catches up once
/// allowed.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn defers_building_while_resources_are_tight() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let ok = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&ok);
    let svc = IndexService::start(
        fs,
        IndexOptions {
            can_build: Arc::new(move || gate.load(Ordering::Relaxed)),
            ..opts(None)
        },
        || {},
    );
    wait("deferred", || svc.status().waiting);
    assert_eq!(svc.status().count, None, "no walk");
    ok.store(true, Ordering::Relaxed);
    wait("builds once resources allow", || {
        ready(&svc) && !svc.status().waiting
    });
    assert_eq!(found(&svc, "report"), [r"C:\a\report.docx"]);
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn serves_the_cached_index_while_rebuilding() {
    let tmp_dir = tempfile::tempdir().unwrap();
    let dir = tmp_dir.path().to_path_buf();
    let cache = dir.join("index.bin");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\old",
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    {
        let svc = IndexService::start(fs, opts(Some(cache.clone())), || {});
        wait("first build", || ready(&svc));
    }
    assert!(cache.exists());

    // Second start: disk changed and the walk hangs, so the saved index answers with old data.
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\new",
        vec![Entry::new("new-report.txt", EntryKind::File, 1, None, 0)],
    );
    fs.hang(r"C:\");
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(Some(cache)), || {});
    wait("cache loaded", || svc.status().count.is_some());
    assert!(svc.status().scanning.is_some(), "rebuilding meanwhile");
    assert_eq!(found(&svc, "report"), [r"C:\old\old-report.txt"]);

    // Rebuild done: swapped for the new one (a moment after the status says so).
    fs.release_all();
    wait("the new index", || {
        ready(&svc) && found(&svc, "report") == [r"C:\new\new-report.txt"]
    });
    drop(svc);
}

/// A rebuild asked for while one runs isn't dropped: it follows the running one (a journal gap
/// during a merge used to leave the drive with no change source until restart).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_rebuild_asked_for_during_one_follows_it() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("first build", || ready(&svc));
    let before = svc.rebuilds();
    fs.set_delay(r"C:\a", Duration::from_millis(200));
    svc.rebuild();
    wait("rebuilding", || svc.status().scanning.is_some());
    svc.rebuild();
    wait("both rebuilds ran", || svc.rebuilds() == before + 2);
    wait("done", || ready(&svc));
}

/// #1242: a rebuild that reaches its memory budget is let go: the index it was to replace keeps
/// serving, and it is tried again later.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_rebuild_past_its_memory_budget_keeps_the_index() {
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        (0..50_000)
            .map(|i| Entry::new(format!("f{i}.txt").as_str(), EntryKind::File, 1, None, 0))
            .collect(),
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("first build", || ready(&svc));
    let items = svc.shared.index.read().as_ref().map(|i| i.len());
    fs.add_file(me, "new.txt", 1);
    // SAFETY: nextest runs each test in a process of its own, and this one reads the variable
    // only on the rebuild it starts next.
    unsafe { std::env::set_var("ARKE_INDEX_BUDGET_MB", "1") };
    svc.rebuild();
    wait("let go and scheduled again", || {
        !svc.shared.building.load(Ordering::Acquire) && svc.shared.scheduled.lock().is_some()
    });
    // SAFETY: as above.
    unsafe { std::env::remove_var("ARKE_INDEX_BUDGET_MB") };
    assert_eq!(svc.last_rebuild(), Some(Rebuild::Requested));
    assert_eq!(
        svc.shared.index.read().as_ref().map(|i| i.len()),
        items,
        "the index it was to replace serves on"
    );
    assert_eq!(found(&svc, "f49999.txt"), [r"C:\Users\me\f49999.txt"]);
}

/// The status never waits for what holds the index or its changes: the UI thread asks for it
/// while a thread at low I/O priority records changes, which can take seconds on a busy disk.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_status_does_not_wait_for_changes_being_recorded() {
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    let before = svc.status().count.unwrap();
    fs.add_file(me, "new.txt", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("new.txt")]),
    );
    wait("the new file counted", || {
        svc.status().count == Some(before + 1)
    });

    let recording = svc.shared.delta.write();
    let installing = svc.shared.index.write();
    let status = std::thread::scope(|scope| {
        let (tx, rx) = flume::bounded(1);
        let svc = &svc;
        scope.spawn(move || tx.send(svc.status()));
        let status = rx.recv_timeout(Duration::from_secs(5));
        // So that one that waits ends too.
        drop(installing);
        drop(recording);
        status
    });
    assert_eq!(
        status.map(|s| s.count),
        Ok(Some(before + 1)),
        "answered while both locks were held"
    );
}

/// Every rebuild carries its reason (it goes into the log line): first build, too many
/// changes at once, asked for, settings changed. Too many changes since the build no longer
/// rebuild: they are folded into the index without walking.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn rebuilds_say_why() {
    let (_, cache, _tmp) = temp_cache("reasons");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            opts(Some(cache.clone())),
            || {},
        );
        wait("first build", || ready(&svc));
        assert_eq!(svc.last_rebuild(), Some(Rebuild::NoIndex));

        // Changes trickle in until the delta holds more than OVERLAY_MAX records: merged, not
        // walked again.
        let walked = fs.read_dir_calls();
        for i in 0..=OVERLAY_MAX {
            let name = format!("note-{i}.txt");
            fs.add_file(me, &name, 1);
            fs.emit(
                Path::new(r"C:\"),
                &WatchEvent::Changed(vec![me.join(&name)]),
            );
            wait("change recorded", || {
                svc.merges() > 0 || found(&svc, &format!("note-{i}.txt")).len() == 1
            });
        }
        wait("merged", || svc.merges() == 1 && ready(&svc));
        assert_eq!(fs.read_dir_calls(), walked, "no rewalk");
        assert_eq!(svc.last_rebuild(), Some(Rebuild::NoIndex));
        assert_eq!(svc.shared.delta.read().as_ref().map(|d| d.len()), Some(0));
        assert_eq!(found(&svc, "note-20.txt"), [r"C:\Users\me\note-20.txt"]);

        // More than BURST_MAX at once, long after the last build: rebuilt.
        *svc.shared.last_build.lock() = None;
        let burst: Vec<PathBuf> = (0..=BURST_MAX)
            .map(|i| {
                let name = format!("burst-{i}.txt");
                fs.add_file(me, &name, 1);
                me.join(name)
            })
            .collect();
        fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(burst));
        wait("burst rebuild", || {
            svc.last_rebuild() == Some(Rebuild::TooManyChanges(BURST_MAX + 1))
        });
        wait("rebuilt", || {
            ready(&svc) && found(&svc, "burst-3.txt").contains(&r"C:\Users\me\burst-3.txt".into())
        });
        svc.rebuild();
        wait("asked", || svc.last_rebuild() == Some(Rebuild::Requested));
        wait("rebuilt", || ready(&svc));
    }
    // Saved with build folders indexed; now they are skipped: brought in line, no rebuild.
    let skipping = |skip_build_dirs| {
        IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            IndexOptions {
                skip_build_dirs,
                // Fresh enough to be used as it is.
                refresh_after: Duration::from_hours(24),
                ..opts(Some(cache.clone()))
            },
            || {},
        )
    };
    fs.insert_dir(
        me.join("node_modules"),
        vec![Entry::new("left-pad.js", EntryKind::File, 1, None, 0)],
    );
    let svc = skipping(true);
    wait("loaded", || ready(&svc));
    assert_eq!(svc.last_rebuild(), None);
    svc.rebuild();
    wait("rebuilt skipping them", || {
        svc.last_rebuild() == Some(Rebuild::Requested) && ready(&svc)
    });
    drop(svc);
    // Saved with build folders skipped; now they are gone into: listed again, unless how much
    // they hold isn't known, as for a walk, which doesn't count what it skips: rebuilt then.
    let svc = skipping(false);
    wait("settings rebuild", || ready(&svc));
    assert_eq!(svc.last_rebuild(), Some(Rebuild::SettingsChanged));
    drop(svc);
    assert_eq!(
        Rebuild::OverlayFull(100_001).to_string(),
        "100001 changes since the last build"
    );
    assert_eq!(Rebuild::JournalGap.to_string(), "journal gap");
}
