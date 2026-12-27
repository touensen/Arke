// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of queries: cancelling and narrowing.

use super::*;
use crate::index_query::{BestBy, NameMatch, Wanted};
use crate::index_service::search::{can_narrow, can_store, refines};

/// A cancelled query returns nothing instead of partial results.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cancelled_searches_return_nothing() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(fs, opts(None), || {});
    wait("built", || ready(&svc));
    let run = |cancel: bool| {
        svc.search_until(
            "report",
            Clock::default(),
            NameMatch::Any,
            10,
            false,
            &AtomicBool::new(cancel),
        )
        .map(|hits| hits.len())
    };
    assert_eq!(run(false), Some(1));
    assert_eq!(run(true), None);
}

/// Narrowing while typing (#396): a similar search never searches within an exact one's
/// matches (that would miss names with the letters spread out), while an exact search can
/// search within a similar one's (it keeps every fuzzy match, exact names included).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn similar_searches_dont_narrow_from_exact_ones() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![
            Entry::new("report.txt", EntryKind::File, 1, None, 0),
            Entry::new("r_e_p_o_r_t.txt", EntryKind::File, 1, None, 0),
        ],
    );
    let svc = IndexService::start(fs, opts(None), || {});
    wait("built", || ready(&svc));
    let run = |input: &str, names: NameMatch| {
        let cancel = AtomicBool::new(false);
        let hits = svc.search_until(input, Clock::default(), names, 10, false, &cancel);
        let mut found: Vec<String> = hits
            .unwrap_or_default()
            .iter()
            .filter_map(|h| Some(h.path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        found.sort();
        found
    };
    assert_eq!(run("repo", NameMatch::Exact), ["report.txt"]);
    assert_eq!(run("report", NameMatch::Similar), ["r_e_p_o_r_t.txt"]);
    assert_eq!(run("report.", NameMatch::Exact), ["report.txt"]);
    assert_eq!(run("report.t", NameMatch::Similar), ["r_e_p_o_r_t.txt"]);
}

/// D#1496: more match than are listed. In the order of their dates or sizes, those at its top are
/// the ones that come, however well their names match; also narrowed, and among later changes.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_hits_are_picked_by_what_they_are_listed_by() {
    let day = |days: u64| std::time::UNIX_EPOCH + Duration::from_secs(days * 86_400);
    let song = |name: &str, size: u64, days: u64| {
        Entry::new(name, EntryKind::File, size, Some(day(days)), 0)
    };
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![
            song("a.mp3", 5, 100),
            song("b.mp3", 1 << 40, 200),
            song("a song with a long name.mp3", 7, 900),
            song("another song with a long name.mp3", 6, 800),
        ],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("built", || ready(&svc));
    let run = |input: &str, best: BestBy| {
        let wanted = Wanted {
            names: NameMatch::Exact,
            best,
        };
        let cancel = AtomicBool::new(false);
        let hits = svc.search_until(input, Clock::default(), wanted, 2, false, &cancel);
        let hits = hits.unwrap_or_default();
        let name = |h: &crate::index::IndexHit| {
            h.path.file_name().map(|n| n.to_string_lossy().into_owned())
        };
        hits.iter().filter_map(name).collect::<Vec<_>>()
    };
    assert_eq!(run(".mp3", BestBy::Match), ["a.mp3", "b.mp3"]);
    let newest = [
        "a song with a long name.mp3",
        "another song with a long name.mp3",
    ];
    for input in [".mp", ".mp3", "*.mp3"] {
        assert_eq!(run(input, BestBy::Newest), newest, "{input}");
        assert_eq!(run(input, BestBy::Oldest), ["a.mp3", "b.mp3"], "{input}");
        assert_eq!(run(input, BestBy::Largest), ["b.mp3", newest[0]], "{input}");
        assert_eq!(
            run(input, BestBy::Smallest),
            ["a.mp3", newest[1]],
            "{input}"
        );
    }

    fs.add_entry(
        Path::new(r"C:\a"),
        song("the newest of the songs.mp3", 1, 1_000),
    );
    fs.emit(
        Path::new(r"C:\"),
        &crate::fs::WatchEvent::Changed(vec![PathBuf::from(r"C:\a\the newest of the songs.mp3")]),
    );
    wait("the new one", || {
        run(".mp3", BestBy::Newest) == ["the newest of the songs.mp3", newest[0]]
    });
}

#[test]
fn narrowing_only_follows_plain_extensions() {
    assert!(refines("car", "carg"));
    assert!(refines("car ", "car go"));
    assert!(!refines("carg", "car"));
    assert!(!refines("", "a"));
    assert!(!can_store("ca"), "too short");
    assert!(!can_store("cargo t"), "last term too short");
    assert!(can_store("cargo toml"));
    assert!(can_narrow("cargo t"), "can search within cargo results");
    assert!(!can_narrow("ext:rs"));
    assert!(!can_narrow(r"src\main"));
    assert!(!can_narrow("!test"));
}
