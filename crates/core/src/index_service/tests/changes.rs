// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of recording changes from folder watches and the journal.

use super::*;
use crate::fs::WatchEvent;

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn builds_in_background_then_follows_changes() {
    let fs = FakeFs::new();
    let me = Path::new(r"C:\Users\me");
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    assert_eq!(found(&svc, "report"), [r"C:\Users\me\report.docx"]);

    // Created: watch event -> background stat -> searchable.
    fs.add_file(me, "new-report.md", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("new-report.md")]),
    );
    wait("new file appears", || found(&svc, "new-report").len() == 1);

    // Deleted: no longer found.
    fs.remove(me, "report.docx");
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("report.docx")]),
    );
    wait("deleted file gone", || {
        !found(&svc, "report")
            .iter()
            .any(|p| p.ends_with("report.docx"))
    });

    // Changes inside the recycle bin are ignored.
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![PathBuf::from(r"C:\$Recycle.Bin\S-1\$R1.docx")]),
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(found(&svc, "$R1").is_empty());
}

/// Without the journal, what the watcher saw while Arke ran is saved with the index: a file
/// added then is found after a restart that loads the saved index as is (fresh enough, no
/// walk), whether a periodic checkpoint or the one at quit (`save_changes`) has it.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn watched_changes_are_found_after_a_restart() {
    let (dir, cache, _tmp) = temp_cache("watched");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let fresh = || IndexOptions {
        refresh_after: Duration::from_hours(24),
        ..opts(Some(cache.clone()))
    };
    let add = |name: &str| {
        fs.add_file(me, name, 1);
        fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(vec![me.join(name)]));
    };
    {
        let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, fresh(), || {});
        wait("index built", || ready(&svc));
        add("new-report.md");
        wait("new file appears", || found(&svc, "new-report").len() == 1);
        wait("periodic checkpoint", || svc.checkpoint_is_current());
        assert!(dir.join("index.delta").exists());
        // Just before quitting: the periodic one would wait, the one at quit doesn't.
        add("late-note.txt");
        wait("late file appears", || found(&svc, "late-note").len() == 1);
        // Skipped while the stat of a change is still being applied: asked again then.
        wait("saved at quit", || {
            svc.save_changes();
            svc.checkpoint_is_current()
        });
    }
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, fresh(), || {});
    wait("loaded", || ready(&svc));
    assert_eq!(svc.last_rebuild(), None, "the saved index, as is, no walk");
    assert_eq!(found(&svc, "new-report"), [r"C:\Users\me\new-report.md"]);
    assert_eq!(found(&svc, "late-note"), [r"C:\Users\me\late-note.txt"]);
    assert_eq!(found(&svc, "report.docx"), [r"C:\Users\me\report.docx"]);
}

/// Temporary files made and deleted since the build leave no removal records behind; a file
/// the index has stays gone, and a new folder removed with what it held leaves nothing in
/// search.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn removals_of_what_the_index_never_had_are_dropped() {
    let fs = FakeFs::new();
    let me = Path::new(r"C:\Users\me");
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    // Items of the delta taken out again (made and deleted since the build).
    let removed = || svc.shared.delta.read().as_ref().map_or(0, |d| d.dead_len());
    let emit = |paths: Vec<PathBuf>| fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(paths));

    // A folder made after the build, with a file in it, then removed: its record stays, so the
    // file inside isn't found.
    let made = me.join("made");
    fs.add_entry(me, Entry::new("made", EntryKind::Dir, 0, None, 0));
    fs.insert_dir(
        &made,
        vec![Entry::new("inside.txt", EntryKind::File, 1, None, 0)],
    );
    emit(vec![made.clone(), made.join("inside.txt")]);
    wait("inside found", || found(&svc, "inside").len() == 1);
    fs.remove(me, "made");
    fs.remove_dir(&made);
    emit(vec![made]);
    wait("the removed folder's file gone", || {
        found(&svc, "inside").is_empty()
    });
    // The indexed file is deleted too.
    fs.remove(me, "report.docx");
    emit(vec![me.join("report.docx")]);
    wait("the indexed file gone", || found(&svc, "report").is_empty());

    // Temporary files: made, seen, deleted.
    for i in 0..6 {
        let name = format!("~tmp{i}.tmp");
        fs.add_file(me, &name, 1);
        emit(vec![me.join(&name)]);
        wait("seen", || found(&svc, &format!("~tmp{i}")).len() == 1);
        fs.remove(me, &name);
        emit(vec![me.join(&name)]);
        wait("gone", || found(&svc, &format!("~tmp{i}")).is_empty());
    }
    wait("the temporary ones forgotten", || removed() <= 2);
    assert!(
        found(&svc, "report").is_empty(),
        "the indexed file stays gone"
    );
    assert!(
        found(&svc, "inside").is_empty(),
        "nothing of the removed folder"
    );
    assert!(found(&svc, "~tmp").is_empty());
}

/// #310: renamed to change only the case, reported under the old spelling (which Windows
/// still finds). Search shows the name it has now, once.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_case_only_rename_is_found_under_its_new_name() {
    let fs = FakeFs::new();
    let me = Path::new(r"C:\Users\me");
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    fs.remove(me, "report.docx");
    fs.add_file(me, "Report.docx", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("report.docx")]),
    );
    wait("the new spelling", || {
        found(&svc, "report") == [r"C:\Users\me\Report.docx"]
    });
}

/// A folder replaced by a new one at the same path (`rm -rf build && mkdir build`, or an
/// updater moving a new `app` in place of the old one): the journal reports the folder itself,
/// but not the old contents, whose records name a parent that no longer exists. None of the
/// old contents may come back, after catching up or live.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_replaced_at_the_same_path_leaves_nothing_behind() {
    let (_, cache, _tmp) = temp_cache("replaced");
    let me = Path::new(r"C:\Users\me");
    let build = me.join("build");
    let app = me.join("app");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    let fs = FakeFs::new();
    fs.insert_dir(
        &build,
        vec![
            file("old-report.txt"),
            Entry::new("sub", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(build.join("sub"), vec![file("old-nested-report.txt")]);
    fs.insert_dir(&app, vec![file("old-app-report.txt")]);
    let journal = FakeJournal::new(5);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc));
        wait("journal caught up", || svc.status().live);
        assert_eq!(found(&svc, "report").len(), 3);
    }
    // While Arke is closed: `build` is deleted and made again, `app` is swapped for a new
    // folder moved in under the same name.
    fs.remove_dir(&build);
    journal.push(&build, false);
    fs.insert_dir(&build, vec![file("new-report.txt")]);
    journal.push(&build, false);
    journal.push(build.join("new-report.txt"), false);
    fs.remove_dir(&app);
    fs.insert_dir(&app, vec![file("new-app-report.txt")]);
    journal.push(&app, true);

    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("offline changes replayed", || {
        let f = found(&svc, "report");
        f.iter().any(|p| p.ends_with("new-report.txt"))
            && f.iter().any(|p| p.ends_with("new-app-report.txt"))
    });
    // Give any leftover a chance to show (the drain runs after a short settle).
    std::thread::sleep(Duration::from_millis(400));
    let mut f = found(&svc, "report");
    f.sort();
    assert_eq!(
        f,
        [
            app.join("new-app-report.txt").display().to_string(),
            build.join("new-report.txt").display().to_string(),
        ],
        "the old contents are gone after catching up"
    );

    // While running: replaced once more.
    fs.remove_dir(&build);
    journal.push(&build, false);
    fs.insert_dir(&build, vec![file("third-report.txt")]);
    journal.push(&build, false);
    journal.push(build.join("third-report.txt"), false);
    wait("live replacement", || {
        found(&svc, "report")
            .iter()
            .any(|p| p.ends_with("third-report.txt"))
    });
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !found(&svc, "report")
            .iter()
            .any(|p| p.ends_with(r"build\new-report.txt")),
        "the previous contents are gone live too"
    );
    drop(svc);
}

/// Lost watch events soon after a rebuild schedule one for later instead of being ignored
/// (until the next daily refresh, changes they hid stayed missing).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn lost_watch_events_soon_after_a_rebuild_are_caught_up_later() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let mut o = opts(None);
    o.refresh_after = Duration::from_hours(24);
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, o, || {});
    wait("first build", || ready(&svc));
    // A change the watcher missed, then its overflow, right after the build.
    fs.add_file(Path::new(r"C:\a"), "missed-report.txt", 1);
    fs.emit(Path::new(r"C:\"), &WatchEvent::Rescan);
    wait("caught up once the gap is up", || {
        found(&svc, "missed-report").len() == 1
    });
    assert_eq!(svc.last_rebuild(), Some(Rebuild::WatchOverflow));
}

/// #884: a folder reported changed over and over (a program adding to it every few seconds) is
/// listed again to find what left it at most once per wait, not on every change; what left is
/// still found once the wait is over.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_changing_all_the_time_is_listed_once_per_wait() {
    let me = Path::new(r"C:\Users\me");
    let big = me.join("big");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    let fs = FakeFs::new();
    fs.insert_dir(me, vec![Entry::new("big", EntryKind::Dir, 0, None, 0)]);
    fs.insert_dir(&big, vec![file("alpha.txt"), file("beta.txt")]);
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    let folder_changed = || fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(vec![big.clone()]));

    // Gone without a record of its own: found by listing the folder.
    fs.remove(&big, "beta.txt");
    folder_changed();
    wait("beta gone", || found(&svc, "beta").is_empty());

    // Listed a moment ago (as a folder of a million entries would make it wait): more changes
    // come, and none lists it before its turn.
    svc.shared
        .relist_after
        .lock()
        .insert(big.clone(), Instant::now() + Duration::from_secs(1));
    let calls = fs.read_dir_calls();
    fs.remove(&big, "alpha.txt");
    for _ in 0..5 {
        folder_changed();
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(fs.read_dir_calls(), calls, "not listed before its turn");
    assert_eq!(found(&svc, "alpha").len(), 1, "not yet");
    wait("alpha gone once its turn came", || {
        found(&svc, "alpha").is_empty()
    });
    assert_eq!(
        fs.read_dir_calls() - calls,
        1,
        "listed once for all the changes"
    );
}

/// Linux's tree watch running out of inotify watches: the status says so and the index isn't
/// current, but nothing is rebuilt for it (a walk would only watch as much again), the folders
/// still watched keep working, and the next walk watches again and clears it.
#[test]
#[cfg_attr(windows, ignore = "written with Unix paths")]
fn a_partial_watch_is_shown_and_not_rebuilt_for() {
    let root = Path::new("/data");
    let fs = FakeFs::new();
    fs.insert_dir(
        root,
        vec![Entry::new("plan.txt", EntryKind::File, 1, None, 0)],
    );
    let o = IndexOptions {
        roots: vec![root.to_path_buf()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));
    assert!(!svc.status().partial);

    fs.emit(root, &WatchEvent::Partial);
    wait("shown", || svc.status().partial);
    fs.add_file(root, "new-plan.txt", 1);
    fs.emit(root, &WatchEvent::Changed(vec![root.join("new-plan.txt")]));
    wait("a watched change still arrives", || {
        found(&svc, "new-plan").len() == 1
    });
    assert_eq!(svc.last_rebuild(), Some(Rebuild::NoIndex), "not rebuilt");

    svc.rebuild();
    wait("watched again by the walk", || {
        !svc.status().partial && svc.last_rebuild() == Some(Rebuild::Requested)
    });
}

/// #2009, #2007: a change inside a folder the build doesn't go into is dropped before it is
/// stat'ed, by the same rules the build went by: a hidden system folder, and with "skip build
/// folders" a `bin` beside a `.csproj`. Nothing of them is recorded or counted, and a batch of
/// nothing but such changes starts no thread (#2006).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn changes_inside_folders_the_build_skips_are_dropped() {
    let fs = FakeFs::new();
    let hidden_system = 0x2 | 0x4;
    let proj = Path::new(r"C:\proj");
    fs.insert_dir(
        r"C:\",
        vec![
            Entry::new("$Extend", EntryKind::Dir, 0, None, hidden_system),
            Entry::new("proj", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(
        r"C:\$Extend",
        vec![Entry::new(
            "$Deleted",
            EntryKind::Dir,
            0,
            None,
            hidden_system,
        )],
    );
    fs.insert_dir(
        proj,
        vec![
            Entry::new("app.csproj", EntryKind::File, 1, None, 0),
            Entry::new("bin", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(
        proj.join("bin"),
        vec![Entry::new("app.dll", EntryKind::File, 1, None, 0)],
    );
    let o = IndexOptions {
        skip_build_dirs: true,
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));
    assert!(found(&svc, "app.dll").is_empty(), "the build skipped bin");

    // Inside a build folder: dropped as it comes, so nothing is queued and no thread starts.
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![proj.join(r"bin\new.dll")]),
    );
    assert!(!svc.shared.draining.load(Ordering::Acquire));
    assert!(svc.shared.pending.lock().is_empty());

    // Inside a hidden system folder: dropped before the stat. Then a change that is recorded,
    // to know the batch went through.
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![PathBuf::from(r"C:\$Extend\$Deleted\00000001")]),
    );
    fs.add_file(proj, "readme.txt", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![proj.join("readme.txt")]),
    );
    wait("the recorded change found", || {
        found(&svc, "readme").len() == 1
    });
    assert_eq!(
        svc.shared.delta.read().as_ref().map(|d| d.len()),
        Some(1),
        "only the readme"
    );
    assert_eq!(svc.hot_folders(0, 10), [(proj.to_path_buf(), 1)]);
}
