// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of queries: matching, ranking, the first pass, narrowing and cancelling.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use super::*;
use crate::fake::FakeFs;
use crate::index::search::{Needle, SAMPLE_NAMES, WORK_CREATED, char_mask, name_pattern};
use crate::index::storage::NAME_CHUNK;
use crate::index_query::{NameMatch, Query};
use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Matcher, Utf32Str};

/// Case is ignored, as in File Explorer, capitals typed or not (小眾軟體 #168): "Heronite"
/// finds `heronite#2.0.0.zip`, in every way names are matched.
#[test]
fn a_term_with_capitals_finds_a_lowercase_name() {
    let mut matcher = Matcher::default();
    let mut buf = Vec::new();
    for names in [NameMatch::Any, NameMatch::Similar, NameMatch::Exact] {
        let pattern = name_pattern("Heronite", names);
        assert!(
            pattern
                .score(Utf32Str::new("heronite#2.0.0.zip", &mut buf), &mut matcher)
                .is_some(),
            "{names:?}"
        );
    }
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ranks_highlights_hidden_and_folder_queries() {
    let index = sample();
    let hits = find(&index, "report", 10, false);
    // Shorter names first on equal score.
    assert_eq!(
        hits[0].path,
        PathBuf::from(r"C:\Users\me\Documents\report.docx")
    );
    let name = hits[0]
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let marked: String = hits[0]
        .highlights
        .iter()
        .map(|r| &name[r.clone()])
        .collect();
    assert_eq!(marked, "report");
    // Hidden files are excluded by default.
    assert!(find(&index, "secret", 10, false).is_empty());
    assert_eq!(find(&index, "secret", 10, true).len(), 1);
    // CJK: multi-byte names go through the same char mask and fuzzy match.
    assert_eq!(
        paths(&find(&index, "季告", 10, false)),
        [r"C:\Users\me\Documents\季報告.pdf"],
        "two CJK chars still match fuzzily"
    );
    assert_eq!(
        paths(&find(&index, "季報告", 10, false)),
        [r"C:\Users\me\Documents\季報告.pdf"]
    );
    // "folder\name": the last segment matches the name, the rest the containing folder.
    assert_eq!(
        paths(&find(&index, r"pict\report", 10, false)),
        [r"C:\Users\me\Pictures\report-cover.png"]
    );
    assert!(find(&index, "", 10, false).is_empty());
    // 1-2 chars must be contiguous ("co" matches only report-cover, not the spread-out c...o in
    // Documents).
    assert_eq!(
        paths(&find(&index, "co", 10, false)),
        [r"C:\Users\me\Pictures\report-cover.png"]
    );
}

/// #217: "This PC" finds Chinese names by full pinyin and by initials, Simplified and
/// Traditional, a character read two ways either way; names that match as typed come first,
/// the characters spelled are highlighted, and exact and similar searches split the matches
/// as they split names. The same from the saved file, item by item, and for changes since.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn chinese_names_are_found_by_pinyin() {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("docs")]);
    fs.insert_dir(
        r"C:\docs",
        vec![
            file("报告.docx"),
            file("2026季度報告.xlsx"),
            file("bg.png"),
            file("银行流水.pdf"),
            file("report.txt"),
        ],
    );
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
    let sorted = |hits: &[IndexHit]| {
        let mut found = paths(hits);
        found.sort();
        found
    };
    for ix in [&index, &copied] {
        let hits = find(ix, "bg", 10, false);
        assert_eq!(
            sorted(&hits),
            [
                r"C:\docs\2026季度報告.xlsx",
                r"C:\docs\bg.png",
                r"C:\docs\报告.docx"
            ]
        );
        assert_eq!(
            paths(&hits)[0],
            r"C:\docs\bg.png",
            "the name as typed first"
        );
        let report = hits.iter().find(|h| h.path.ends_with("报告.docx")).unwrap();
        assert_eq!(report.highlights, vec![0..6], "报告 highlighted");
        assert_eq!(
            sorted(&find(ix, "baogao", 10, false)),
            [r"C:\docs\2026季度報告.xlsx", r"C:\docs\报告.docx"]
        );
        assert_eq!(
            paths(&find(ix, "yhls", 10, false)),
            [r"C:\docs\银行流水.pdf"],
            "行 read hang"
        );
        assert!(find(ix, "xyz", 10, false).is_empty());
        for text in ["bg", "baogao", "bgao", "yinhang"] {
            for names in [NameMatch::Any, NameMatch::Exact, NameMatch::Similar] {
                let mut query = q(text);
                query.names = names;
                same_both_ways(ix, &query, false);
            }
        }
        let with = |text: &str, names: NameMatch| {
            let mut query = q(text);
            query.names = names;
            sorted(&ix.find(&query, 10, false, 2))
        };
        // `bgao` isn't in a spelling as typed, but its letters are in order.
        assert!(with("bgao", NameMatch::Exact).is_empty());
        assert_eq!(
            with("bgao", NameMatch::Similar),
            [r"C:\docs\2026季度報告.xlsx", r"C:\docs\报告.docx"]
        );
        assert_eq!(with("bg", NameMatch::Exact).len(), 3);
        assert!(with("bg", NameMatch::Similar).is_empty());
    }
    // Added since the build.
    let seen = Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 1,
        modified: 0,
    };
    let changes: Changes = vec![(PathBuf::from(r"C:\docs\新建报告.txt"), Some(seen))];
    let (index, delta) = with_changes(index, &changes);
    let hits = find_with(&index, &delta, "xjbg", 10, false);
    assert_eq!(paths(&hits), [r"C:\docs\新建报告.txt"]);
    assert_eq!(hits[0].highlights, vec![0..12]);
}

/// One item of [`generated`]: path, name, hidden, folder, size.
type Truth = (String, String, bool, bool, u64);

/// An index with repeated names, names of both prefix lengths, non-ASCII and hidden ones,
/// and what it should hold.
fn generated() -> (Index, Vec<Truth>) {
    let fs = FakeFs::new();
    let mut truth: Vec<Truth> = vec![(r"C:\".into(), r"C:\".into(), false, true, 0)];
    let long = "long".repeat(40);
    // `insert_dir` adds each folder to its parent's listing itself (adding it again would list
    // it twice).
    for i in 0..20u64 {
        let folder = format!("proj{i}");
        truth.push((format!(r"C:\{folder}"), folder.clone(), false, true, 0));
        let mut entries = vec![dir("sub")];
        truth.push((format!(r"C:\{folder}\sub"), "sub".into(), false, true, 0));
        let mut add = |name: String, size: u64, hidden: bool| {
            let attributes = if hidden { 0x2 } else { 0 };
            entries.push(Entry::new(
                name.as_str(),
                EntryKind::File,
                size,
                None,
                attributes,
            ));
            truth.push((format!(r"C:\{folder}\{name}"), name, hidden, false, size));
        };
        add("index.js".into(), 10 + i, false);
        add("package.json".into(), 20 + i, false);
        add(format!("季報告-{i}.pdf"), 30 + i, false);
        add(format!("secret-{i}.txt"), 40 + i, true);
        add(format!("{long}-{i}.log"), 50 + i, false);
        // Over 4 GiB: kept in the big size table.
        add(format!("disk-{i}.vhdx"), (5 << 32) + i, false);
        for j in 0..30 {
            add(format!("report-{i}-{j}.txt"), 1000 * i + j, false);
        }
        fs.insert_dir(format!(r"C:\{folder}"), entries);
        let name = format!("report {i}.docx");
        fs.insert_dir(
            format!(r"C:\{folder}\sub"),
            vec![Entry::new(name.as_str(), EntryKind::File, 7, None, 0)],
        );
        truth.push((format!(r"C:\{folder}\sub\{name}"), name, false, false, 7));
    }
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    (index, truth)
}

/// What a search must find: every name the pattern matches, with its score (computed here
/// straight from the names, without the index).
fn expected(truth: &[Truth], text: &str, show_hidden: bool) -> Vec<(u32, String, u64)> {
    let pattern = name_pattern(text, NameMatch::Any);
    let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
    let mut buf = Vec::new();
    let mut out: Vec<(u32, String, u64)> = truth
        .iter()
        .filter(|t| show_hidden || !t.2)
        .filter_map(|(path, name, _, _, size)| {
            crate::pinyin::name_score(&pattern, name, &mut matcher, &mut buf)
                .map(|score| (score, path.clone(), *size))
        })
        .collect();
    out.sort();
    out
}

/// Searches find exactly what the names say, whether the index was just built, read back or
/// mapped from its file, and every path, size and flag comes back as stored.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn queries_find_the_same_on_a_generated_index() {
    let (built, truth) = generated();
    assert_eq!(built.len(), truth.len());
    let mut want_paths: Vec<String> = truth.iter().map(|t| t.0.clone()).collect();
    want_paths.sort();
    assert_eq!(all_paths(&built), want_paths);
    // index.js, package.json and sub are stored once each.
    let distinct: HashSet<&str> = truth.iter().map(|t| t.1.as_str()).collect();
    let pool: usize = distinct.iter().map(|n| entry_bytes(n)).sum();
    assert_eq!(built.name_bytes(), pool);

    let dir = std::env::temp_dir().join(format!("arke-index-generated-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    let mut bytes = Vec::new();
    built.write_to(&mut bytes).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
    let mapped = Index::open(&path).unwrap();
    assert_eq!(all_paths(&mapped), want_paths);
    let queries = [
        "report",
        "index.js",
        "季報告",
        "longlong",
        "secret",
        "sub",
        "docx",
        "vhdx",
        "pkg",
        "zzzz",
        "jbg",
        "jibaogao",
    ];
    for text in queries {
        for show_hidden in [false, true] {
            let hits = find(&built, text, 10_000, show_hidden);
            let mut got: Vec<(u32, String, u64)> = hits
                .iter()
                .map(|h| (h.score, h.path.display().to_string(), h.size))
                .collect();
            assert!(hits.windows(2).all(|w| w[0].score >= w[1].score), "{text}");
            got.sort();
            assert_eq!(
                got,
                expected(&truth, text, show_hidden),
                "{text} {show_hidden}"
            );
            for hit in &hits {
                let path = hit.path.display().to_string();
                let is_dir = truth.iter().any(|t| t.0 == path && t.3);
                assert_eq!(hit.is_dir, is_dir, "{path}");
            }
            assert_eq!(find(&copied, text, 10_000, show_hidden), hits, "{text}");
            assert_eq!(find(&mapped, text, 10_000, show_hidden), hits, "{text}");
            // A smaller limit keeps the best ones, in the same order.
            let top = find(&mapped, text, 5, show_hidden);
            assert_eq!(top[..], hits[..hits.len().min(5)], "{text}");
        }
    }
    drop(mapped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first pass over the distinct names finds exactly what matching item by item does,
/// for every kind of query, after live changes, and saved and loaded again.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_first_pass_over_names_finds_the_same() {
    let (index, _) = generated();
    let queries = [
        "report",
        "REPORT",
        "Report",
        "季報告",
        "longlong",
        "index.js",
        r"proj3\report",
        r"sub\docx",
        "report ext:txt",
        "ext:vhdx",
        "report size:>1010",
        "rep !docx",
        "zzzz",
        // Pinyin (#217): initials, full, and with a filter.
        "jbg",
        "jibaogao",
        "bg ext:pdf",
    ];
    let check = |index: &Index| {
        for text in queries {
            for names in [NameMatch::Any, NameMatch::Exact, NameMatch::Similar] {
                let mut query = q(text);
                query.names = names;
                for show_hidden in [false, true] {
                    same_both_ways(index, &query, show_hidden);
                }
            }
        }
    };
    check(&index);

    // Live changes folded in: added, renamed in case, removed.
    let seen = |size| Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size,
        modified: 0,
    };
    let changes: Changes = vec![
        (PathBuf::from(r"C:\proj1\new-report.md"), Some(seen(5))),
        (PathBuf::from(r"C:\proj2\Index.js"), Some(seen(6))),
        (PathBuf::from(r"C:\proj4\report-4-7.txt"), None),
    ];
    let (index, delta) = with_changes(index, &changes);
    let merged = index
        .merged(
            Some(&delta),
            None,
            &BuildRules::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
        .index;
    check(&merged);
    let found = |index: &Index, text: &str| paths(&same_both_ways(index, &q(text), false));
    assert!(found(&merged, "new-report").contains(&r"C:\proj1\new-report.md".to_owned()));
    assert!(found(&merged, "Index.js").contains(&r"C:\proj2\Index.js".to_owned()));
    assert!(!found(&merged, "report-4-7").contains(&r"C:\proj4\report-4-7.txt".to_owned()));

    // Saved, then read back and mapped.
    let dir = std::env::temp_dir().join(format!("arke-index-passes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    let mut bytes = Vec::new();
    merged.write_to(&mut bytes).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
    let mapped = Index::open(&path).unwrap();
    check(&copied);
    check(&mapped);
    for text in queries {
        assert_eq!(
            find(&mapped, text, 10_000, true),
            find(&merged, text, 10_000, true),
            "{text}"
        );
    }
    drop(mapped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A query of short terms that most names have skips the first pass and finds what it finds;
/// a rare letter, a longer term or a filter-only query keep their way.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn broad_short_queries_match_item_by_item() {
    let (index, _) = generated();
    let pays = |text: &str| {
        let (_, name) = split_query(text);
        index.first_pass_pays(name, Some(Needle::new(name)))
    };
    // Nearly every generated name has an `e` (report-…, index.js, package.json, secret-…).
    assert!(!pays("e"));
    assert!(!pays("re"));
    assert!(!pays(r"proj\e"));
    // Rare letters, and terms long enough to match fuzzily.
    assert!(pays("z"));
    assert!(pays("vh"));
    assert!(pays("report"));
    assert!(pays("e report"));
    // The sample spreads over every piece of a pool of several.
    let big = flat(3 * NAME_CHUNK as u32 + 5);
    assert_eq!(big.name_marks.len(), 4);
    let (passed, sampled) = big.mask_share(Needle::new("r"));
    assert!(sampled > SAMPLE_NAMES / 2, "{sampled}");
    // `C:\` has no `r`; every report_… does.
    assert_eq!(passed, sampled - 1);
    assert_eq!(big.mask_share(Needle::new("z")).0, 0);

    for text in ["e", "re", "E", "e ext:txt", "e !txt", "z", r"proj3\e", "季"] {
        for names in [NameMatch::Any, NameMatch::Exact, NameMatch::Similar] {
            let mut query = q(text);
            query.names = names;
            for show_hidden in [false, true] {
                let search = || {
                    index.search(&Search {
                        query: &query,
                        limit: 10_000,
                        show_hidden,
                        threads: 3,
                        within: None,
                        collect_matched: true,
                        cancel: None,
                    })
                };
                let (two_pass, per_item) = (
                    forced_first_pass(true, search),
                    forced_first_pass(false, search),
                );
                assert_eq!(two_pass.hits, per_item.hits, "{text:?}");
                assert_eq!(two_pass.matched, per_item.matched, "{text:?}");
                assert_eq!(search().hits, two_pass.hits, "{text:?}");
            }
        }
    }
}

/// #1648: a name with a char outside ASCII (a full-width mark, an emoji) that ends with the text
/// typed has it as typed: `.png` is an exact match, not a similar one.
#[test]
fn text_at_the_end_of_a_non_ascii_name_matches_exactly() {
    let mut matcher = Matcher::default();
    let mut buf = Vec::new();
    let pattern = name_pattern(".png", NameMatch::Exact);
    for name in ["72_娜维娅！_x.png", "4_🌷_x.png", "x_😀.png", "plain.png"] {
        let found = pattern.score(Utf32Str::new(name, &mut buf), &mut matcher);
        assert!(found.is_some(), "{name}");
    }
}

/// #1648 in the index: the same names, found as typed.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn non_ascii_names_ending_with_the_text_are_exact_matches() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\",
        vec![
            file("72_娜维娅！_x.png"),
            file("4_🌷_x.png"),
            file("plain.png"),
            file("other.txt"),
        ],
    );
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let mut found = paths(&index.find(
        &Query {
            names: NameMatch::Exact,
            ..q(".png")
        },
        50,
        false,
        2,
    ));
    found.sort();
    assert_eq!(
        found,
        [r"C:\4_🌷_x.png", r"C:\72_娜维娅！_x.png", r"C:\plain.png"]
    );
}

/// #396: an exact search lists the names that have the text as typed, a similar one the
/// other fuzzy matches only; together they are what a fuzzy search finds. A folder part
/// counts too: a name as typed in a folder that only matches fuzzily is a similar match.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn exact_and_similar_searches_split_the_fuzzy_matches() {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("tools"), dir("misc")]);
    fs.insert_dir(
        r"C:\tools",
        vec![file("validrive.exe"), file("ValiDrive-manual.pdf")],
    );
    fs.insert_dir(
        r"C:\misc",
        vec![
            file("vacation_list_drive.txt"),
            file("validrive.exe"),
            file("other.txt"),
        ],
    );
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let with = |text: &str, names: NameMatch| {
        let mut found = paths(&index.find(&Query { names, ..q(text) }, 50, false, 2));
        found.sort();
        found
    };
    let exact = [
        r"C:\misc\validrive.exe",
        r"C:\tools\ValiDrive-manual.pdf",
        r"C:\tools\validrive.exe",
    ];
    assert_eq!(with("validrive", NameMatch::Exact), exact);
    assert_eq!(
        with("validrive", NameMatch::Similar),
        [r"C:\misc\vacation_list_drive.txt"]
    );
    assert_eq!(with("validrive", NameMatch::Any).len(), 4);
    // Short terms are substrings in every mode: nothing similar to add.
    assert!(with("va", NameMatch::Similar).is_empty());
    // The folder part as typed for exact matches, fuzzily for similar ones.
    assert_eq!(
        with(r"tools\validrive", NameMatch::Exact),
        [r"C:\tools\ValiDrive-manual.pdf", r"C:\tools\validrive.exe"]
    );
    assert!(with(r"tls\validrive", NameMatch::Exact).is_empty());
    assert_eq!(
        with(r"tls\validrive", NameMatch::Similar),
        [r"C:\tools\ValiDrive-manual.pdf", r"C:\tools\validrive.exe"]
    );
    assert!(with(r"tools\validrive", NameMatch::Similar).is_empty());
    // Filters alone have no similar matches.
    assert!(with("ext:exe", NameMatch::Similar).is_empty());
    assert_eq!(with("ext:exe", NameMatch::Exact).len(), 2);

    // Files added since the build split the same way.
    let seen = Some(Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 1,
        modified: 0,
    });
    let changes: Changes = vec![
        (PathBuf::from(r"C:\new\validrive-old.exe"), seen),
        (PathBuf::from(r"C:\new\vxalidrive.zip"), seen),
    ];
    let (_, delta) = with_changes(index, &changes);
    let added = |names: NameMatch| {
        let query = Query {
            names,
            ..q("validrive")
        };
        let found = delta.search(&Search {
            query: &query,
            limit: 10,
            show_hidden: false,
            threads: 2,
            within: None,
            collect_matched: false,
            cancel: None,
        });
        paths(&found.hits)
    };
    assert_eq!(added(NameMatch::Exact), [r"C:\new\validrive-old.exe"]);
    assert_eq!(added(NameMatch::Similar), [r"C:\new\vxalidrive.zip"]);
}

/// How many match in all, however few are asked for (#953); not told with a folder's name in the
/// query, which only the best candidates are held to.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn matches_past_the_limit_are_counted() {
    let fs = FakeFs::new();
    let mut files: Vec<Entry> = (0..30).map(|i| file(&format!("report{i}.txt"))).collect();
    files.push(file("notes.txt"));
    fs.insert_dir(r"C:\", files);
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let count = |text: &str| {
        let query = Query {
            names: NameMatch::Exact,
            ..q(text)
        };
        let found = index.search(&Search {
            query: &query,
            limit: 5,
            show_hidden: false,
            threads: 2,
            within: None,
            collect_matched: false,
            cancel: None,
        });
        assert!(found.hits.len() <= 5);
        found.count
    };
    assert_eq!(count("report"), Some(30));
    assert_eq!(count("ext:txt"), Some(31));
    assert_eq!(count("nothing"), Some(0));
    assert_eq!(count(r"c\report"), None);
}

/// Exact names are left out while scanning, not afterwards: many exact matches scoring
/// better than the similar one don't take all the places kept.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn similar_matches_leave_exact_names_out_while_scanning() {
    let fs = FakeFs::new();
    let mut files: Vec<Entry> = (0..30).map(|i| file(&format!("report{i}.txt"))).collect();
    files.push(file("r_e_p_o_r_t.txt"));
    fs.insert_dir(r"C:\", files);
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let query = Query {
        names: NameMatch::Similar,
        ..q("report")
    };
    assert_eq!(
        paths(&index.find(&query, 5, false, 2)),
        [r"C:\r_e_p_o_r_t.txt"]
    );
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn filters_by_extension_size_date_and_kind() {
    let fs = FakeFs::new();
    let day = |d: u64| Some(UNIX_EPOCH + Duration::from_secs(1_790_000_000 + d * 86_400));
    fs.insert_dir(
        r"C:\docs",
        vec![
            Entry::new("big.pdf", EntryKind::File, 20 << 20, day(10), 0),
            Entry::new("small.pdf", EntryKind::File, 100, day(1), 0),
            Entry::new("notes.txt", EntryKind::File, 5, day(12), 0),
            Entry::new("pdfs", EntryKind::Dir, 0, day(3), 0),
        ],
    );
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let names = |text: &str| -> Vec<String> {
        find(&index, text, 10, false)
            .iter()
            .map(|h| h.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };
    // Filters only: newest first.
    assert_eq!(names("ext:pdf"), ["big.pdf", "small.pdf"]);
    assert_eq!(names("*.pdf size:>1mb"), ["big.pdf"]);
    assert_eq!(names("pdf folder:"), ["pdfs"]);
    assert_eq!(names("pdf file:"), ["big.pdf", "small.pdf"]);
    assert_eq!(names("size:<1kb"), ["notes.txt", "small.pdf"]);
    let hit = &find(&index, "big", 1, false)[0];
    assert_eq!(hit.size, 20 << 20);
    assert_eq!(hit.modified, day(10));
    // Size and time survive a save and reload.
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    let back = Index::read_from(&mut bytes.as_slice()).unwrap();
    assert_eq!(find(&back, "*.pdf size:>1mb", 5, false)[0].size, 20 << 20);
    assert_eq!(back.built_at(), index.built_at());
}

/// The char mask may let extra names through but must never reject a name nucleo accepts.
#[test]
fn char_mask_never_rejects_a_real_match() {
    let names = [
        "Report-2026.PDF",
        "café menu.txt",
        "Ünïcödé.md",
        "季報告-第3季.xlsx",
        "ΑΒΓ notes",
        "main_test.rs",
        "a b c",
        "日本語のファイル.txt",
    ];
    let queries = [
        "rep",
        "REP",
        "r26",
        "cafe",
        "café",
        "unicode",
        "季報",
        "報3",
        "αβγ",
        "ΑΒΓ",
        "mts",
        "main test",
        "^main",
        "'test",
        "rs$",
        "!foo",
        "abc",
        "日本ファ",
        "zzz",
        "c m",
    ];
    let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
    let mut buf = Vec::new();
    for query in queries {
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let needle = Needle::new(query);
        for name in names {
            let real = pattern
                .score(Utf32Str::new(name, &mut buf), &mut matcher)
                .is_some();
            if real {
                assert!(
                    needle.may_match(char_mask(name)),
                    "{query:?} wrongly rejected {name:?}"
                );
            }
        }
    }
    // And it does reject things.
    assert!(!Needle::new("zzz").may_match(char_mask("main_test.rs")));
    assert!(!Needle::new("季報").may_match(char_mask("report.pdf")));
    assert!(Needle::new("report").may_match(char_mask("Report-2026.PDF")));
}

/// Searching only within the previous matches gives the same results as a full search.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn narrowing_gives_the_same_results() {
    let index = sample();
    let search = |text: &str, within: Option<&[u32]>| {
        let query = q(text);
        index.search(&Search {
            query: &query,
            limit: 50,
            show_hidden: true,
            threads: 2,
            within,
            collect_matched: true,
            cancel: None,
        })
    };
    let first = search("rep", None);
    let matched = first.matched.unwrap();
    assert!(matched.windows(2).all(|w| w[0] < w[1]), "ascending");
    let narrowed = search("repo", Some(&matched));
    let fresh = search("repo", None);
    assert_eq!(paths(&narrowed.hits), paths(&fresh.hits));
    assert_eq!(narrowed.matched, fresh.matched);
    assert!(!narrowed.hits.is_empty());
}

#[test]
fn cancel_stops_early() {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("a")]);
    fs.insert_dir(r"C:\a", vec![file("x")]);
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(true),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    // Only the root itself.
    assert_eq!(index.len(), 1);
}

/// Typing on: the caller cancels the previous query, which stops scanning and reports so
/// (no partial results that look complete, nothing kept for narrowing).
#[test]
fn cancelled_queries_stop_scanning() {
    let index = flat(200_000);
    let query = q("rprt");
    let search = |cancel: &AtomicBool| {
        index.search(&Search {
            query: &query,
            limit: 50,
            show_hidden: false,
            threads: 4,
            within: None,
            collect_matched: true,
            cancel: Some(cancel),
        })
    };
    let done = search(&AtomicBool::new(false));
    assert!(!done.cancelled);
    assert_eq!(done.hits.len(), 50);
    assert_eq!(done.matched.map(|m| m.len()), Some(200_000));
    let gave_up = search(&AtomicBool::new(true));
    assert!(gave_up.cancelled);
    assert!(gave_up.hits.is_empty() && gave_up.matched.is_none());
}

/// Queries run on threads kept between them, each reusing its scratch space, instead of a
/// fresh thread (and matcher) per core for every keystroke.
#[test]
fn queries_reuse_scan_threads() {
    let index = flat(100_000);
    let cpus = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    for text in ["r", "re", "rep", "repo", "repor", "report"].repeat(5) {
        assert!(!index.find(&q(text), 10, false, cpus).is_empty(), "{text}");
    }
    let created = WORK_CREATED.load(Ordering::Relaxed);
    assert!(
        created <= cpus,
        "30 queries on {cpus} threads made {created} scratch spaces"
    );
}
