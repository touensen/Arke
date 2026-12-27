// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of following the change journal, across restarts and gaps.

use super::*;
use crate::index_service::journal::gap_wait;

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn journal_catches_up_on_changes_made_while_closed() {
    let (_, cache, _tmp) = temp_cache("catchup");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(7);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc));
        wait("journal caught up", || svc.status().live);
        assert_eq!(fs.watcher_count(Path::new(r"C:\")), 0, "journal, no watch");
    }
    // While Arke is closed: add one, delete one, move a folder in.
    fs.add_file(me, "new-report.md", 1);
    journal.push(me.join("new-report.md"), false);
    fs.remove(me, "report.docx");
    journal.push(me.join("report.docx"), false);
    fs.insert_dir(
        me.join("moved"),
        vec![Entry::new("inner-report.txt", EntryKind::File, 1, None, 0)],
    );
    journal.push(me.join("moved"), true);

    let calls = fs.read_dir_calls();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("offline changes replayed", || {
        let f = found(&svc, "report");
        f.iter().any(|p| p.ends_with("new-report.md"))
            && f.iter().any(|p| p.ends_with("inner-report.txt"))
            && !f.iter().any(|p| p.ends_with("report.docx"))
    });
    assert!(svc.status().live);
    assert_eq!(
        fs.read_dir_calls() - calls,
        1,
        "only the moved-in folder was listed, no rewalk"
    );

    // While running: the journal delivers live.
    fs.add_file(me, "live-report.txt", 1);
    journal.push(me.join("live-report.txt"), false);
    wait("live change", || found(&svc, "live-report").len() == 1);
    drop(svc);
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn journal_gaps_trigger_a_rebuild() {
    let (_, cache, _tmp) = temp_cache("gap");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(1);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc));
    }
    // Journal recreated while closed (new ID): saved position doesn't connect, so rebuild.
    journal.recreate(2);
    fs.add_file(Path::new(r"C:\a"), "unlogged-report.txt", 1);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("found after rebuild", || found(&svc, "unlogged").len() == 1);
    wait("following new journal", || svc.status().live);

    // Journal cleared while running: rebuild too.
    let calls = journal.follow_calls();
    fs.add_file(Path::new(r"C:\a"), "second-report.txt", 1);
    journal.recreate(3);
    wait("second rebuild", || found(&svc, "second-report").len() == 1);
    wait("journal refollowed", || journal.follow_calls() > calls);
    drop(svc);
}

/// #343: the index service going away (stopped, updated) isn't a journal gap. Following
/// starts again from the last position, which still gets the changes made meanwhile, and
/// nothing is walked again.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_service_going_away_is_followed_again_not_rebuilt() {
    let (_, cache, _tmp) = temp_cache("refollow");
    let fs = FakeFs::new();
    let a = Path::new(r"C:\a");
    fs.insert_dir(
        a,
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(1);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("first build", || ready(&svc) && svc.status().live);
    let walked = fs.read_dir_calls();
    let calls = journal.follow_calls();
    let rebuilds = svc.rebuilds();

    journal.disconnect();
    // Changed while the service is away: still in the journal.
    fs.add_file(a, "meanwhile-report.txt", 1);
    journal.push(a.join("meanwhile-report.txt"), false);
    wait("followed again", || journal.follow_calls() > calls);
    wait("the change made meanwhile", || {
        found(&svc, "meanwhile-report").len() == 1
    });
    wait("live again", || svc.status().live);
    assert_eq!(fs.read_dir_calls(), walked, "nothing walked again");
    assert_eq!(svc.rebuilds(), rebuilds, "no rebuild");
    drop(svc);
}

/// What changed while a rebuild ran is recorded into the index it made, however many changes
/// that is (the journal hands them over at once when it ends): on a slow disk they used to be the
/// reason for the next rebuild, whose end was the same, over and over.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn changes_made_during_a_rebuild_do_not_start_the_next() {
    let (_, cache, _tmp) = temp_cache("again");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(3);
    // More than BURST_MAX files made at once.
    let burst = |what: &str| {
        let changes = (0..=BURST_MAX)
            .map(|i| {
                let name = format!("{what}-{i}.txt");
                fs.add_file(me, &name, 1);
                crate::journal::Change::at(me.join(name), false)
            })
            .collect();
        journal.push_batch(changes);
    };
    let settled = |svc: &IndexService| {
        ready(svc)
            && svc.status().live
            && svc.shared.pending.lock().is_empty()
            && !svc.shared.draining.load(Ordering::Acquire)
    };
    let has_last_of = |svc: &IndexService, what: &str| {
        let name = format!("{what}-{BURST_MAX}.txt");
        found(svc, &name).contains(&me.join(&name).display().to_string())
    };

    // During the first build, which nothing follows yet.
    fs.hang(me);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("the walk is at the folder", || fs.listings_of(me) == 1);
    burst("first");
    fs.release(me);
    wait("built and caught up", || settled(&svc));
    assert!(has_last_of(&svc, "first"));

    // During one while changes are followed, in two parts.
    fs.hang(me);
    let listed = fs.listings_of(me);
    svc.rebuild();
    wait("the walk is at the folder again", || {
        fs.listings_of(me) > listed
    });
    burst("second");
    burst("third");
    fs.release(me);
    wait("rebuilt and caught up", || {
        settled(&svc) && svc.rebuilds() == 2
    });
    for what in ["first", "second", "third"] {
        assert!(has_last_of(&svc, what), "{what}");
    }
    // Long enough for the periodic check to start one that was scheduled.
    std::thread::sleep(DEFERRED_RETRY * 10);
    assert_eq!(
        svc.rebuilds(),
        2,
        "none but the first and the one asked for"
    );
}

/// What the index has under folder `dir`, as paths relative to it, sorted (none when it doesn't
/// have the folder).
fn under(svc: &IndexService, dir: &Path) -> Vec<String> {
    let mut rels = Vec::new();
    svc.items_under(dir, true, &AtomicBool::new(false), &mut |item| {
        rels.push(item.rel.to_owned());
        std::ops::ControlFlow::Continue(())
    });
    rels.sort();
    rels
}

/// A folder far larger than a rebuild's limit renamed and moved elsewhere, as the index service
/// pairs it: what it holds is found at its new place and not the old, folder sizes follow, and
/// nothing is listed again or rebuilt. Then changes inside it land where it is now, also one made
/// just before it moved.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_renamed_folder_moves_without_listing_it() {
    let (_, cache, _tmp) = temp_cache("rename");
    let fs = FakeFs::new();
    let big = Path::new(r"C:\data\big");
    let count = 10 * BURST_MAX;
    fs.insert_many(big, count);
    fs.insert_dir(
        big.join("sub"),
        vec![Entry::new("deep-report.txt", EntryKind::File, 7, None, 0)],
    );
    fs.insert_dir(
        r"C:\other",
        vec![Entry::new("keep.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(3);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("first build", || ready(&svc) && svc.status().live);
    let listed = fs.read_dir_calls();
    let rebuilds = svc.rebuilds();

    // Changed inside it, then moved, in one read of the journal: the change is reported at the
    // old place.
    fs.add_file(&big.join("sub"), "late-report.txt", 3);
    let moved = Path::new(r"C:\other\moved");
    fs.rename_dir(big, moved);
    journal.push_batch(vec![
        crate::journal::Change::at(big.join(r"sub\late-report.txt"), false),
        crate::journal::Change::renamed(big, moved),
    ]);
    wait("found where it is now", || {
        found(&svc, "deep-report") == [r"C:\other\moved\sub\deep-report.txt"]
    });
    wait("the change before the move, where it is now", || {
        found(&svc, "late-report") == [r"C:\other\moved\sub\late-report.txt"]
    });
    assert_eq!(fs.read_dir_calls(), listed, "nothing listed again");
    assert_eq!(svc.rebuilds(), rebuilds, "no rebuild");
    assert_eq!(
        found(&svc, "file_000123"),
        [r"C:\other\moved\file_000123.txt"]
    );
    assert_eq!(
        found(&svc, r"moved\file_000123"),
        [r"C:\other\moved\file_000123.txt"],
        "by the folder it is in now"
    );
    assert!(
        found(&svc, r"big\file_000123").is_empty(),
        "not the old one"
    );

    // Sizes and the items under a folder go by where it is now.
    let cancel = AtomicBool::new(false);
    let sizes = svc
        .child_dir_sizes(Path::new(r"C:\other"), &cancel)
        .unwrap();
    let files = u64::try_from(count).unwrap();
    assert_eq!(
        sizes
            .iter()
            .map(|(name, size)| (name.as_str(), size.files, size.bytes))
            .collect::<Vec<_>>(),
        [("moved", files + 2, files * (files - 1) / 2 + 7 + 3)]
    );
    let data = svc.child_dir_sizes(Path::new(r"C:\data"), &cancel).unwrap();
    assert!(data.is_empty(), "nothing left where it was: {data:?}");
    assert_eq!(
        under(&svc, &moved.join("sub")),
        ["deep-report.txt", "late-report.txt"]
    );
    assert_eq!(under(&svc, big), Vec::<String>::new());

    // Changed again where it is now.
    fs.add_file(moved, "new-report.txt", 1);
    journal.push(moved.join("new-report.txt"), false);
    wait("a change inside it", || {
        found(&svc, "new-report") == [r"C:\other\moved\new-report.txt"]
    });
    assert_eq!(fs.read_dir_calls(), listed);
    drop(svc);
}

/// Moved into a folder the rules leave out, a folder is taken out with what it holds, without
/// listing it; moved out of one again, it is listed, it alone.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_moved_into_an_excluded_one_is_taken_out() {
    let (_, cache, _tmp) = temp_cache("rename-excluded");
    let fs = FakeFs::new();
    let big = Path::new(r"C:\data\big");
    fs.insert_many(big, 10);
    let vault = Path::new(r"C:\vault");
    fs.insert_dir(
        vault,
        vec![Entry::new("secret.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(4);
    let opts = IndexOptions {
        excluded: vec![vault.to_path_buf()],
        ..journal_opts(&cache, &journal)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts, || {});
    wait("first build", || ready(&svc) && svc.status().live);
    assert_eq!(found(&svc, "file_000003").len(), 1);
    let listed = fs.read_dir_calls();

    let hidden = vault.join("big");
    fs.rename_dir(big, &hidden);
    journal.push_rename(big, &hidden);
    wait("taken out", || found(&svc, "file_000003").is_empty());
    assert_eq!(fs.read_dir_calls(), listed, "nothing listed");

    let back = Path::new(r"C:\data\back");
    fs.rename_dir(&hidden, back);
    journal.push_rename(&hidden, back);
    wait("listed where it is now", || {
        found(&svc, "file_000003") == [r"C:\data\back\file_000003.txt"]
    });
    assert_eq!(fs.listings_of(back), 1, "the folder moved out, listed once");
    assert_eq!(fs.read_dir_calls(), listed + 1, "it alone");
    drop(svc);
}

/// A folder made since the build lives only in the delta: excluded then, what it holds is taken
/// out all the same, without a rebuild, and the folder itself is still found.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_made_since_the_build_is_left_out_when_excluded() {
    let (_, cache, _tmp) = temp_cache("exclude-new");
    let fs = FakeFs::new();
    fs.insert_many(Path::new(r"C:\data\old"), 3);
    let journal = FakeJournal::new(4);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("first build", || ready(&svc) && svc.status().live);
    let built = svc.rebuilds();

    let later = Path::new(r"C:\data\later");
    fs.insert_dir(
        later,
        vec![Entry::new("late-report.txt", EntryKind::File, 1, None, 0)],
    );
    journal.push_batch(vec![
        crate::journal::Change::at(later, false),
        crate::journal::Change::at(later.join("late-report.txt"), false),
    ]);
    wait("recorded", || found(&svc, "late-report").len() == 1);

    svc.set_excluded(vec![later.to_path_buf()]);
    wait("left out", || found(&svc, "late-report").is_empty());
    assert_eq!(
        found(&svc, "later"),
        [r"C:\data\later"],
        "the folder itself stays"
    );
    assert_eq!(svc.rebuilds(), built, "no rebuild");
    drop(svc);
}

/// A folder the index doesn't go into (hidden and system) inside a folder that moves: the folders
/// left out are known by where they are now, so a folder of that name made again where the old
/// one was has its changes kept.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_left_out_moves_along_with_its_folder() {
    let (_, cache, _tmp) = temp_cache("rename-pruned");
    let fs = FakeFs::new();
    let big = Path::new(r"C:\data\big");
    fs.insert_dir(
        big,
        vec![
            Entry::new("sys", EntryKind::Dir, 0, None, 0x2 | 0x4),
            Entry::new("big-report.txt", EntryKind::File, 1, None, 0),
        ],
    );
    fs.insert_dir(
        big.join("sys"),
        vec![Entry::new("inner.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(5);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("first build", || ready(&svc) && svc.status().live);
    let moved = Path::new(r"C:\data\moved");
    fs.rename_dir(big, moved);
    journal.push_rename(big, moved);
    wait("moved", || {
        found(&svc, "big-report") == [r"C:\data\moved\big-report.txt"]
    });
    // A plain folder where the one left out was.
    fs.insert_dir(
        big.join("sys"),
        vec![Entry::new("later-report.txt", EntryKind::File, 1, None, 0)],
    );
    journal.push_batch(vec![
        crate::journal::Change::at(big, false),
        crate::journal::Change::at(big.join("sys"), false),
        crate::journal::Change::at(big.join(r"sys\later-report.txt"), false),
    ]);
    wait("kept where the old one was", || {
        found(&svc, "later-report") == [r"C:\data\big\sys\later-report.txt"]
    });
    drop(svc);
}

/// A service slow to answer (one asked again in an older version) while the start resumes a
/// saved index and its log: an exclusion set meanwhile is brought in line once the start is
/// done, changes are followed, and the index doesn't stay "updating".
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_exclusion_set_while_the_start_waits_for_the_service_is_aligned() {
    let (_, cache, _tmp) = temp_cache("slow-service");
    let fs = FakeFs::new();
    let hot = Path::new(r"C:\data\hot");
    let keep = Path::new(r"C:\keep");
    fs.insert_dir(
        hot,
        vec![Entry::new("hot-report.txt", EntryKind::File, 1, None, 0)],
    );
    fs.insert_dir(
        keep,
        vec![Entry::new("keep-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(6);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc) && svc.status().live);
        // A change, so there is a log of changes to resume with.
        fs.add_file(keep, "logged-report.txt", 1);
        journal.push(keep.join("logged-report.txt"), false);
        wait("the change", || found(&svc, "logged-report").len() == 1);
        svc.save_changes();
    }
    journal.hold_cursor();
    let asked = journal.cursor_calls();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("the start asks the service", || {
        journal.cursor_calls() > asked
    });
    assert!(svc.status().scanning.is_some(), "held while it waits");
    svc.set_excluded(vec![hot.to_path_buf()]);
    journal.release_cursor();
    wait("following", || svc.status().live);
    wait("the exclusion brought in line", || {
        found(&svc, "hot-report").is_empty()
    });
    wait("not updating", || svc.status().scanning.is_none());
    assert_eq!(found(&svc, "logged-report"), [r"C:\keep\logged-report.txt"]);
    assert_eq!(svc.rebuilds(), 0, "resumed, not rebuilt");
    fs.add_file(keep, "live-report.txt", 1);
    journal.push(keep.join("live-report.txt"), false);
    wait("a change now", || found(&svc, "live-report").len() == 1);
    drop(svc);
}

/// A drive that doesn't answer when its watch is opened (a network, cloud or virtual one): the
/// start goes on without the watch after a while instead of holding the index for good (shown as
/// updating), an exclusion is brought in line, and the watch is kept once the drive answers.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drive_slow_to_watch_does_not_hold_the_start() {
    let (_, cache, _tmp) = temp_cache("slow-watch");
    let fs = FakeFs::new();
    let root = Path::new(r"X:\");
    fs.insert_dir(
        r"X:\hot",
        vec![Entry::new("hot-report.txt", EntryKind::File, 1, None, 0)],
    );
    fs.insert_dir(
        r"X:\keep",
        vec![Entry::new("keep-report.txt", EntryKind::File, 1, None, 0)],
    );
    let drive_opts = || IndexOptions {
        roots: vec![root.to_path_buf()],
        refresh_after: Duration::from_hours(1),
        ..opts(Some(cache.clone()))
    };
    {
        let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, drive_opts(), || {});
        wait("first build", || ready(&svc));
    }
    fs.hang_watch(root);
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, drive_opts(), || {});
    wait("started without the watch", || ready(&svc));
    assert_eq!(svc.rebuilds(), 0, "the saved index, not walked again");
    svc.set_excluded(vec![PathBuf::from(r"X:\hot")]);
    wait("brought in line", || found(&svc, "hot-report").is_empty());
    assert_eq!(found(&svc, "keep-report"), [r"X:\keep\keep-report.txt"]);
    fs.release(root);
    wait("watched once it answers", || fs.watcher_count(root) == 1);
    drop(svc);
}

/// A step that holds the index long is logged once, with the step: here the start waiting for a
/// journal position from a service that doesn't answer.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_start_held_long_says_where_it_waits() {
    let (_, cache, _tmp) = temp_cache("held-long");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("a-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(8);
    journal.hold_cursor();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("held long and said so", || {
        let step = svc.shared.step.lock();
        step.warned && step.what == "start: asking the index service for journal positions"
    });
    journal.release_cursor();
    wait("built", || ready(&svc));
    drop(svc);
}

/// Journal gaps that keep coming back wait longer each time, up to a limit.
#[test]
fn repeated_journal_gaps_wait_longer() {
    assert_eq!(gap_wait(0), GAP_FIRST_DELAY);
    assert_eq!(gap_wait(1), GAP_BACKOFF);
    assert_eq!(gap_wait(2), GAP_BACKOFF * 2);
    assert_eq!(gap_wait(3), GAP_BACKOFF * 4);
    assert_eq!(gap_wait(50), GAP_BACKOFF_MAX);
}
