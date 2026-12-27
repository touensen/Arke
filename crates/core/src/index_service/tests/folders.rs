// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of what the service answers about a folder: its items and sizes.

use super::*;
use crate::fs::WatchEvent;

fn items(svc: &IndexService) -> Option<usize> {
    let mut count = 0;
    svc.items_under(
        Path::new(r"\\nas\s"),
        false,
        &AtomicBool::new(false),
        &mut |_| {
            count += 1;
            std::ops::ControlFlow::Continue(())
        },
    )
    .map(|_| count)
}

/// A search may take a folder's items from the index only while the index is known to be
/// current: walked in this run with the watcher working. Not once the watcher lost events
/// (until a rewalk after watching again), and not for a saved index loaded at startup
/// before the rewalk that catches up on changes made meanwhile.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn items_come_from_the_index_only_while_it_is_current() {
    let (_, cache, _tmp) = temp_cache("current");
    let fs = share_fs();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        share_opts(Some(cache.clone())),
        || {},
    );
    wait("built", || ready(&svc));
    assert_eq!(items(&svc), Some(2));
    fs.emit(Path::new(r"\\nas\s"), &WatchEvent::Rescan);
    assert_eq!(items(&svc), None, "the watcher lost events");
    wait("rewalked", || svc.rebuilds() == 2 && ready(&svc));
    assert_eq!(items(&svc), Some(2), "watched again and walked");
    drop(svc);

    // Started again with the saved index: not current until the catch-up rewalk ends.
    fs.hang(r"\\nas\s");
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        share_opts(Some(cache)),
        || {},
    );
    wait("loaded", || svc.status().count.is_some());
    assert!(svc.status().scanning.is_some(), "catching up");
    assert_eq!(items(&svc), None);
    fs.release_all();
    wait("caught up", || ready(&svc));
    assert_eq!(items(&svc), Some(2));
    assert_eq!(svc.last_rebuild(), Some(Rebuild::Resumed));
    drop(svc);
}

/// An index cut off at the item limit never stands in for a walk: folders it didn't get to
/// would look empty.
#[test]
fn a_truncated_index_is_not_used_for_items() {
    let svc = IndexService::start(
        share_fs() as Arc<dyn Fs>,
        IndexOptions {
            max_items: Some(2),
            ..share_opts(None)
        },
        || {},
    );
    wait("built", || ready(&svc));
    assert_eq!(items(&svc), None);
}

/// Below a local drive the index stands in for a search's walk too (#563): the search lists
/// only the folders the index doesn't enter and finds what a walk finds. Once the index
/// isn't known to be current, the search walks, and still finds it all.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_search_below_a_local_drive_takes_the_index() {
    use crate::index::ItemSink;
    use crate::search::{SearchResults, SearchService, TreeSource};
    let fs = FakeFs::new();
    let dir = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(r"C:\", vec![dir("work")]);
    fs.insert_dir(
        r"C:\work",
        vec![dir("docs"), dir("node_modules"), file("plan.txt")],
    );
    fs.insert_dir(r"C:\work\docs", vec![file("plan-b.txt")]);
    fs.insert_dir(r"C:\work\node_modules", vec![file("plan-lib.js")]);
    let svc = Arc::new(IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        IndexOptions {
            roots: vec![PathBuf::from(r"C:\")],
            skip_build_dirs: true,
            ..share_opts(None)
        },
        || {},
    ));
    wait("built", || ready(&svc));
    let source: TreeSource = {
        let svc = Arc::clone(&svc);
        Arc::new(
            move |dir: &Path, show_hidden: bool, cancel: &AtomicBool, found: &mut ItemSink<'_>| {
                svc.items_under(dir, show_hidden, cancel, found)
            },
        )
    };
    let (tx, rx) = flume::unbounded::<SearchResults>();
    let search = SearchService::with_index(
        Arc::clone(&fs) as Arc<dyn Fs>,
        Arc::new(move |r| {
            let _ = tx.send(r);
        }),
        Some(source),
    );
    let find = |what: &str| {
        let g = search.start(PathBuf::from(r"C:\work"), false, what, Clock::default());
        let r = loop {
            let r = rx.recv_timeout(Duration::from_secs(5)).expect("no result");
            if r.generation == g && !r.searching {
                break r;
            }
        };
        let mut found: Vec<String> = r.hits.iter().map(|h| h.rel.to_string()).collect();
        found.sort();
        found
    };
    let all = [r"docs\plan-b.txt", r"node_modules\plan-lib.js", "plan.txt"];
    let listed = fs.read_dir_calls();
    assert_eq!(find("plan"), all);
    assert_eq!(
        fs.read_dir_calls() - listed,
        1,
        "only node_modules is listed"
    );

    fs.emit(Path::new(r"C:\"), &WatchEvent::Rescan);
    assert_eq!(find("plan"), all, "walked");
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folder_sizes_come_from_the_index_only_when_journaled_and_live() {
    let (_, cache, _tmp) = temp_cache("sizes");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me.join("docs"),
        vec![Entry::new("a.txt", EntryKind::File, 10, None, 0)],
    );
    let cancel = AtomicBool::new(false);
    let sizes = |svc: &IndexService| {
        svc.child_dir_sizes(me, &cancel)
            .map(|v| v.into_iter().map(|(n, s)| (n, s.bytes)).collect::<Vec<_>>())
    };
    {
        // Watching only: changes made while closed may be missing, so walk instead.
        let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
        wait("built", || ready(&svc));
        assert_eq!(sizes(&svc), None);
    }
    let journal = FakeJournal::new(3);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("journal caught up", || ready(&svc) && svc.status().live);
    assert_eq!(sizes(&svc), Some(vec![("docs".to_string(), 10)]));
    // A live change shows up without a walk.
    fs.add_file(&me.join("docs"), "b.txt", 5);
    journal.push(me.join("docs").join("b.txt"), false);
    let calls = fs.read_dir_calls();
    wait("live change", || {
        sizes(&svc) == Some(vec![("docs".to_string(), 15)])
    });
    assert_eq!(fs.read_dir_calls(), calls, "answered from the index");
    drop(svc);
}

/// The service lists other people's profile folders without contents, so an index built from
/// its listing has nothing in them: a count of the profiles folder walks them (`Default` can
/// be read, Bob's can't: "at least"), one inside them is walked instead. An index built by a
/// walk has what could be read already and counts it once.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn hidden_profiles_count_from_the_index() {
    use crate::dirsize::Profiles;
    use crate::journal::{LISTED_ROOT, Listed};
    let (dir, cache, _tmp) = temp_cache("profiles");
    let fs = FakeFs::new();
    let file = |name: &str, size| Entry::new(name, EntryKind::File, size, None, 0);
    let folder = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0x10);
    fs.insert_dir(
        r"C:\Users",
        vec![folder("me"), folder("Default"), folder("Bob")],
    );
    fs.insert_dir(r"C:\Users\me", vec![file("mine.txt", 10)]);
    // Bob's folder can't be listed (not in the fake).
    fs.insert_dir(r"C:\Users\Default", vec![file("NTUSER.DAT", 300)]);
    let profiles = Profiles {
        dir: PathBuf::from(r"C:\Users"),
        mine: Some(PathBuf::from(r"C:\Users\me")),
    };
    let cancel = AtomicBool::new(false);
    let item = |parent, name: &str, dir: bool, size| Listed {
        parent,
        name: name.into(),
        attributes: if dir { 0x10 } else { 0x20 },
        size,
        mtime: 0,
        link: false,
    };
    for listed in [true, false] {
        let _ = std::fs::remove_dir_all(&dir);
        let journal = FakeJournal::new(3);
        if listed {
            journal.set_listing(
                r"C:\",
                vec![
                    item(LISTED_ROOT, "Users", true, 0),
                    item(0, "me", true, 0),
                    item(0, "Default", true, 0),
                    item(0, "Bob", true, 0),
                    item(1, "mine.txt", false, 10),
                ],
            );
        }
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("journal caught up", || ready(&svc) && svc.status().live);
        let users = svc
            .usage_below(
                Path::new(r"C:\users"),
                0,
                Some(&profiles),
                &cancel,
                &mut |_| {},
            )
            .expect("from the index");
        assert_eq!(users.usage.bytes, 310, "listed: {listed}");
        if listed {
            assert!(users.usage.partial, "Bob's can't be read");
        }
        let mine = svc
            .usage_below(
                Path::new(r"C:\Users\me"),
                0,
                Some(&profiles),
                &cancel,
                &mut |_| {},
            )
            .expect("from the index");
        assert_eq!((mine.usage.bytes, mine.usage.partial), (10, false));
        let inside = svc.usage_below(
            Path::new(r"C:\Users\Default"),
            0,
            Some(&profiles),
            &cancel,
            &mut |_| {},
        );
        assert_eq!(inside, None, "walked instead");
        drop(svc);
    }
}

/// Build folders the index skips are walked together after its part: the totals are those of
/// a full walk, the running totals grow while that goes on (starting from the index's part),
/// a count with nothing skipped doesn't report, and cancelling gives up.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn usage_below_walks_skipped_folders_together_and_reports() {
    let (_, cache, _tmp) = temp_cache("unindexed");
    let fs = FakeFs::new();
    let file = |name: &str, size| Entry::new(name, EntryKind::File, size, None, 0);
    let folder = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0x10);
    fs.insert_dir(r"C:\", vec![folder("proj"), folder("docs")]);
    fs.insert_dir(
        r"C:\proj",
        vec![
            file("main.rs", 10),
            file("Cargo.toml", 1),
            folder("target"),
            folder("sub"),
        ],
    );
    fs.insert_dir(r"C:\proj\target", vec![file("a.o", 1000), folder("deep")]);
    fs.insert_dir(r"C:\proj\target\deep", vec![file("b.o", 200)]);
    fs.insert_dir(
        r"C:\proj\sub",
        vec![file("s.rs", 5), folder("node_modules")],
    );
    fs.insert_dir(r"C:\proj\sub\node_modules", vec![file("x.js", 30)]);
    fs.insert_dir(r"C:\docs", vec![file("a.pdf", 50)]);
    fs.set_delay(r"C:\proj\target", Duration::from_millis(350));
    let journal = FakeJournal::new(3);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        IndexOptions {
            skip_build_dirs: true,
            ..journal_opts(&cache, &journal)
        },
        || {},
    );
    wait("journal caught up", || ready(&svc) && svc.status().live);
    let cancel = AtomicBool::new(false);
    let mut reports: Vec<crate::dirsize::Space> = Vec::new();
    let space = svc
        .usage_below(Path::new(r"C:\"), 4096, None, &cancel, &mut |s| {
            reports.push(s.clone());
        })
        .expect("from the index");
    let walk = crate::dirsize::usage(&*fs, Path::new(r"C:\"), 4096, &cancel, &mut |_| {}).unwrap();
    assert_eq!(space.usage, walk.usage, "same as walking everything");
    let by_name = |s: &crate::dirsize::Space| {
        let mut v: Vec<_> = s.children.iter().map(|(p, b)| (p.clone(), *b)).collect();
        v.sort();
        v
    };
    assert_eq!(by_name(&space), by_name(&walk));
    assert!(
        !reports.is_empty(),
        "reported while walking the skipped folders"
    );
    assert!(reports.iter().all(|r| r.usage.bytes <= space.usage.bytes));
    assert!(
        reports.iter().all(|r| r.usage.bytes >= 66),
        "the index part is in it"
    );
    assert!(
        reports
            .windows(2)
            .all(|w| w[0].usage.bytes <= w[1].usage.bytes)
    );

    // Nothing skipped below: no report.
    let mut quiet = 0;
    let docs = svc
        .usage_below(Path::new(r"C:\docs"), 0, None, &cancel, &mut |_| quiet += 1)
        .expect("from the index");
    assert_eq!((docs.usage.bytes, quiet), (50, 0));

    // Cancelled during the walk: gives up.
    let stop = AtomicBool::new(false);
    let stopped = svc.usage_below(Path::new(r"C:\"), 0, None, &stop, &mut |_| {
        stop.store(true, Ordering::Relaxed);
    });
    assert_eq!(stopped, None);
    drop(svc);
}

/// Built from the service's listing, the index counts the build folders it skips: a whole
/// drive is counted without walking anything, the same as walking it. One that changes after
/// the build is walked when counted (so the change counts) and that walk stands in from then
/// on, until it changes again; a restart that resumes from a checkpoint still knows it
/// changed.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn skipped_build_folders_count_from_the_listing_and_follow_changes() {
    let (dir, cache, _tmp) = temp_cache("skipped-totals");
    let fs = FakeFs::new();
    let file = |name: &str, size| Entry::new(name, EntryKind::File, size, None, 0);
    let folder = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0x10);
    fs.insert_dir(r"C:\", vec![folder("proj"), folder("docs")]);
    fs.insert_dir(
        r"C:\proj",
        vec![
            file("main.rs", 10),
            file("Cargo.toml", 1),
            folder("target"),
            folder("sub"),
        ],
    );
    fs.insert_dir(r"C:\proj\target", vec![file("a.o", 1000), folder("deep")]);
    fs.insert_dir(r"C:\proj\target\deep", vec![file("b.o", 200)]);
    fs.insert_dir(
        r"C:\proj\sub",
        vec![file("s.rs", 5), folder("node_modules")],
    );
    fs.insert_dir(r"C:\proj\sub\node_modules", vec![file("x.js", 30)]);
    fs.insert_dir(r"C:\docs", vec![file("a.pdf", 50)]);
    let journal = FakeJournal::new(3);
    journal.set_listing_from(fs.as_ref(), r"C:\");
    let options = || IndexOptions {
        skip_build_dirs: true,
        ..journal_opts(&cache, &journal)
    };
    let cancel = AtomicBool::new(false);
    let walk =
        || crate::dirsize::usage(&*fs, Path::new(r"C:\"), 4096, &cancel, &mut |_| {}).unwrap();
    let by_name = |s: &crate::dirsize::Space| {
        let mut v: Vec<_> = s.children.iter().map(|(p, b)| (p.clone(), *b)).collect();
        v.sort();
        v
    };
    let target = Path::new(r"C:\proj\target");
    {
        let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options(), || {});
        wait("journal caught up", || ready(&svc) && svc.status().live);
        let count = || {
            svc.usage_below(Path::new(r"C:\"), 4096, None, &cancel, &mut |_| {})
                .expect("from the index")
        };
        let want = walk();
        let calls = fs.read_dir_calls();
        let space = count();
        assert_eq!(fs.read_dir_calls(), calls, "nothing walked");
        assert_eq!(space.usage, want.usage);
        assert_eq!(by_name(&space), by_name(&want));
        let sizes = svc.child_dir_sizes(Path::new(r"C:\proj"), &cancel).unwrap();
        assert_eq!(fs.read_dir_calls(), calls, "folder sizes too");
        assert!(sizes.contains(&(
            "target".to_string(),
            crate::dirsize::DirSize {
                bytes: 1200,
                files: 2,
                partial: false,
            }
        )));

        // A build writes into target: it is walked once, then its walk counts.
        fs.add_file(target, "c.o", 7);
        journal.push(target.join("c.o"), false);
        let want = walk();
        let calls = fs.read_dir_calls();
        let space = count();
        assert_eq!(space.usage, want.usage, "the change counts");
        assert_eq!(by_name(&space), by_name(&want));
        assert_eq!(
            fs.read_dir_calls(),
            calls + 2,
            "target and target\\deep walked"
        );
        let calls = fs.read_dir_calls();
        assert_eq!(count().usage, want.usage);
        assert_eq!(fs.read_dir_calls(), calls, "the walk stands in");
        // Gone from node_modules: walked again for the change.
        fs.remove(Path::new(r"C:\proj\sub\node_modules"), "x.js");
        journal.push(r"C:\proj\sub\node_modules\x.js", false);
        let want = walk();
        assert_eq!(count().usage, want.usage);
        wait("checkpoint with the changes", || {
            svc.checkpoint_is_current()
        });
        assert!(dir.join("index.delta").exists());
    }
    // Closed, the journal wraps: the next start resumes from the checkpoint, which says
    // target changed after the build (its walk wasn't kept).
    journal.forget_all();
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options(), || {});
    wait("resumed", || ready(&svc) && svc.status().live);
    let want = walk();
    let calls = fs.read_dir_calls();
    let space = svc
        .usage_below(Path::new(r"C:\"), 4096, None, &cancel, &mut |_| {})
        .expect("from the index");
    assert_eq!(space.usage, want.usage, "no stale totals after the restart");
    assert_eq!(
        fs.read_dir_calls(),
        calls + 3,
        "target, its deep and node_modules walked"
    );
    drop(svc);
}
