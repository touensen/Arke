// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A search of an index with changes since its build (the delta) finds just what a search of a
//! fresh build of the same files finds: every kind of query, and words typed letter by letter
//! (each narrowing the one before).

use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use crate::index::IndexHit;

/// The clock the queries run at (`dm:` counts back from it).
const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn when(days_ago: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs((NOW - days_ago * DAY) as u64)
}

fn f(name: &str, size: u64, days_ago: i64) -> Entry {
    Entry::new(name, EntryKind::File, size, Some(when(days_ago)), 0)
}

fn d(name: &str) -> Entry {
    Entry::new(name, EntryKind::Dir, 0, Some(when(30)), 0)
}

const KB: u64 = 1024;
const MB: u64 = 1024 * 1024;

fn files() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\",
        vec![
            d("docs"),
            d("photos"),
            d("music"),
            d("code"),
            d("old"),
            f("report-2026.pdf", 700 * KB, 4),
        ],
    );
    fs.insert_dir(
        r"C:\docs",
        vec![
            f("report.docx", 30 * KB, 2),
            f("Report final.pdf", 2 * MB, 40),
            f("notes.txt", KB, 0),
            f("季報告.xlsx", 50 * KB, 5),
            f("budget.xlsx", 20 * MB, 100),
            d("sub"),
        ],
    );
    fs.insert_dir(
        r"C:\docs\sub",
        vec![f("deep-report.md", 2 * KB, 1), f("readme.txt", 0, 1)],
    );
    fs.insert_dir(
        r"C:\photos",
        vec![
            f("IMG_0001.jpg", 3 * MB, 3),
            f("IMG_0002.JPG", 4 * MB, 400),
            f("cover.png", 500 * KB, 1),
            f("holiday.mp4", 200 * MB, 10),
            d("raw"),
        ],
    );
    fs.insert_dir(r"C:\photos\raw", vec![f("dsc0001.nef", 25 * MB, 3)]);
    fs.insert_dir(
        r"C:\music",
        vec![f("song.mp3", 5 * MB, 60), f("album.zip", 80 * MB, 1)],
    );
    fs.insert_dir(
        r"C:\code",
        vec![f("main.rs", 4 * KB, 0), f("app.exe", 12 * MB, 0)],
    );
    fs.insert_dir(
        r"C:\old",
        vec![
            f("archive.7z", 1024 * MB, 800),
            f("report-old.doc", 10 * KB, 900),
        ],
    );
    fs
}

/// Every change a day brings, made to `fs` and told to `journal` as one read of it.
fn change(fs: &FakeFs, journal: &FakeJournal) {
    use crate::journal::Change;
    let at = |p: &str| Change::at(p, false);
    // A new file, one gone, one grown and touched.
    fs.add_entry(Path::new(r"C:\docs"), f("new-report.pdf", 3 * MB, 0));
    fs.remove(Path::new(r"C:\docs"), "notes.txt");
    fs.add_entry(Path::new(r"C:\photos"), f("cover.png", 5 * MB, 0));
    // A file renamed, and one renamed in letter case only.
    fs.remove(Path::new(r"C:\code"), "main.rs");
    fs.add_entry(Path::new(r"C:\code"), f("lib.rs", 4 * KB, 0));
    fs.remove(Path::new(r"C:\photos"), "IMG_0002.JPG");
    fs.add_entry(Path::new(r"C:\photos"), f("img_0002.jpg", 4 * MB, 400));
    // A new folder with a file, a folder deleted with what it holds, a folder renamed.
    fs.insert_dir(r"C:\music\live", vec![f("live-report.mp3", 6 * MB, 2)]);
    fs.remove_dir(Path::new(r"C:\docs\sub"));
    fs.rename_dir(Path::new(r"C:\old"), Path::new(r"C:\archive-old"));
    journal.push_batch(vec![
        at(r"C:\docs\new-report.pdf"),
        at(r"C:\docs\notes.txt"),
        at(r"C:\photos\cover.png"),
        at(r"C:\code\main.rs"),
        at(r"C:\code\lib.rs"),
        at(r"C:\photos\IMG_0002.JPG"),
        at(r"C:\photos\img_0002.jpg"),
        at(r"C:\music\live"),
        at(r"C:\music\live\live-report.mp3"),
        at(r"C:\docs\sub"),
    ]);
    journal.push_rename(r"C:\old", r"C:\archive-old");
}

/// Every hit of `query` with its score, best first; hits of equal score by path, since which of
/// those comes first follows where each item sits (the main index or the delta), not the query.
fn hits(svc: &IndexService, query: &str) -> Vec<(i64, String)> {
    let clock = Clock {
        now: NOW,
        utc_offset: 0,
    };
    let found = svc.search(query, clock, 1000, false);
    let scores: Vec<i64> = found.iter().map(|h| i64::from(h.score())).collect();
    assert!(
        scores.windows(2).all(|w| w[0] >= w[1]),
        "{query:?}: not best first {scores:?}"
    );
    // What a hit says of its item too: its size and when it was written.
    let seen = |h: &IndexHit| {
        let secs = h
            .modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        format!("{} ({} B, {secs:?})", h.path.display(), h.size)
    };
    let mut out: Vec<(i64, String)> = found
        .iter()
        .map(|h| (i64::from(h.score()), seen(h)))
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out
}

/// The paths of `hits`.
fn paths_of(hits: &[(i64, String)]) -> Vec<&str> {
    hits.iter()
        .map(|(_, p)| p.split(" (").next().unwrap_or(p))
        .collect()
}

const QUERIES: &[&str] = &[
    "report",
    "REPORT",
    "repo",
    "report final",
    "new report",
    "'report.docx",
    "'report",
    "rprt",
    "report*",
    "*report*",
    "*.pdf",
    "*.*",
    "img_000?.jpg",
    "a*z",
    "ext:pdf",
    "ext:pdf;docx",
    "ext:jpg",
    "type:image",
    "type:video;audio",
    "type:archive",
    "type:document",
    "type:code",
    "type:app",
    "type:folder",
    "folder:",
    "folder: o",
    "file: report",
    "size:>1mb",
    "size:1mb..10mb",
    "size:large",
    "size:empty",
    "size:huge",
    "dm:today",
    "dm:7d",
    "dm:>2026-01-01",
    "ext:pdf dm:7d",
    "type:image size:>1mb",
    r"docs\report",
    r"music\live",
    r"archive-old\report",
    r"old\report",
    "季",
    "季報告",
    "notes",
    "sub",
    "deep",
    "main",
    "lib",
    "live",
    "cover size:>4mb",
];

/// What the index with its delta finds is what a fresh build finds, query by query, each with
/// the same score; and so for words typed a letter at a time, each search narrowing the one
/// before.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_delta_finds_what_a_fresh_build_finds() {
    let (_, cache, _tmp) = temp_cache("compare");
    let fs = files();
    let journal = FakeJournal::new(7);
    let changed = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("first build", || ready(&changed) && changed.status().live);
    let built = changed.rebuilds();
    change(&fs, &journal);
    // The changes are applied: caught up with the journal (`live`) only means they are queued.
    let applied = |service: &IndexService| {
        paths_of(&hits(service, "live-report")) == [r"C:\music\live\live-report.mp3"]
            && paths_of(&hits(service, "report-old")) == [r"C:\archive-old\report-old.doc"]
            && hits(service, "notes").is_empty()
    };
    wait("changes recorded", || applied(&changed));
    assert_eq!(
        changed.rebuilds(),
        built,
        "the changes are in the delta, no rebuild"
    );

    let fresh = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("fresh build", || ready(&fresh));

    let differ = compare(&changed, &fresh, "running");
    assert!(
        differ.is_empty(),
        "{} differ:\n{}",
        differ.len(),
        differ.join("\n")
    );

    // Started again: the saved index with its log of changes read back gives the same.
    drop(changed);
    let again = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    // Live as soon as the journal has said what it holds; what it brings again from the saved
    // positions is put in a moment later, so wait for the changes themselves too.
    wait("started again", || {
        ready(&again) && again.status().live && applied(&again)
    });
    let differ = compare(&again, &fresh, "started again");
    assert!(
        differ.is_empty(),
        "{} differ:\n{}",
        differ.len(),
        differ.join("\n")
    );
    drop(again);
    drop(fresh);
}

/// The queries where `changed` and `fresh` don't find the same, each with both answers.
fn compare(changed: &IndexService, fresh: &IndexService, when: &str) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut check = |what: String, query: &str| {
        let (got, want) = (hits(changed, query), hits(fresh, query));
        if got != want {
            wrong.push(format!(
                "{when}, {what}\n  delta: {got:?}\n  fresh: {want:?}"
            ));
        }
    };
    for query in QUERIES {
        check(format!("{query:?}"), query);
    }
    // Typed a letter at a time: each search narrows the matches of the one before.
    for word in ["report", "live-report", "img", "季報告"] {
        let chars: Vec<char> = word.chars().collect();
        for n in 1..=chars.len() {
            let typed: String = chars[..n].iter().collect();
            check(format!("typed {typed:?}"), &typed);
        }
    }
    wrong
}
