// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Live filter for the current folder, keeping the sort order: the names that have the text as
//! typed, and those that only have its letters in order (nucleo's fuzzy match) when asked for or
//! when there are no others ([`filter_by_query`]).
//!
//! Same syntax as fzf / Helix: space-separated terms (all must match), `'exact`, `^prefix`,
//! `suffix$`, `!exclude`. Case is ignored, whatever the term has: "Heronite" finds `heronite#2.0.0.zip`. Chinese names
//! also match by their pinyin, full or initials (`bg` finds 报告.docx, see `crate::pinyin`).
//!
//! 100k entries take ~10-20ms, so callers should run it in the background.

use nucleo::Matcher;
use nucleo::Utf32Str;
use nucleo::pattern::{AtomKind, CaseMatching, Normalization, Pattern};

use crate::entry::Entry;
use crate::index_query::{Query, exact_text, fuzzy_text, has_similar};

/// Matching entries in input order. `None` for a blank query, meaning "no filter".
pub fn filter_entries(entries: &[Entry], query: &str) -> Option<Vec<Entry>> {
    if query.trim().is_empty() {
        return None;
    }
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::default();
    let mut buf = Vec::new();
    Some(
        entries
            .iter()
            .filter(|e| name_matches(&pattern, e.shown_name(), &mut matcher, &mut buf))
            .cloned()
            .collect(),
    )
}

/// Whether `pattern` matches a listed name, as typed or by its pinyin (#217; only names with Han
/// characters that don't match as typed are spelled).
fn name_matches(pattern: &Pattern, name: &str, matcher: &mut Matcher, buf: &mut Vec<char>) -> bool {
    crate::pinyin::name_score(pattern, name, matcher, buf).is_some()
}

/// Whether `name` has the letters of every term of `pattern` in order, as typed or by its pinyin:
/// what [`name_matches`] says, sooner. nucleo's greedy walk finds them in one pass over the name
/// and leaves out the search for the best score, which a list that keeps its own order has no use
/// for.
fn has_letters(pattern: &Pattern, name: &str, matcher: &mut Matcher, buf: &mut Vec<char>) -> bool {
    let mut has = |text: &str| {
        let text = Utf32Str::new(text, buf);
        pattern.atoms.iter().all(|atom| {
            let letters = atom.needle_text();
            if atom.kind != AtomKind::Fuzzy || atom.negative || !letters.is_ascii() {
                return atom.score(text, matcher).is_some();
            }
            // What the atom sets for itself when it is scored.
            matcher.config.ignore_case = true;
            matcher.config.normalize = true;
            matcher.fuzzy_match_greedy(text, letters).is_some()
        })
    };
    has(name) || crate::pinyin::spellings(name).iter().any(|text| has(text))
}

/// The entries [`filter_by_query`] found: those with the text as typed, then the similar ones,
/// both in input order.
#[derive(Clone, Debug, Default)]
pub struct NameHits {
    /// All of them.
    pub entries: Vec<Entry>,
    /// How many of them, the last, only have the text's letters in order.
    pub similar: usize,
}

/// Like [`filter_entries`], but with the search box syntax ([`Query`]): filters (`ext:`, `size:`,
/// `dm:`, `type:`...) narrow the list first, then the names that have the name text as typed are
/// found ([`exact_text`]), as a search of the subfolders finds them. The names that only have its
/// letters in order follow when `similar` asks for them, or when no name has it as typed. Content
/// search is not done here (it reads files; see [`crate::content`]), but folders drop out once it
/// has text; until then all entries are found. `None` when the query is empty, meaning "no filter".
pub fn filter_by_query(entries: &[Entry], query: &Query, similar: bool) -> Option<NameHits> {
    if query.is_empty() && query.content.is_none() {
        return None;
    }
    let accepted = entries.iter().filter(|e| entry_accepted(query, e));
    if query.text.trim().is_empty() {
        return Some(NameHits {
            entries: accepted.cloned().collect(),
            similar: 0,
        });
    }
    let parse = |text: &str| Pattern::parse(text, CaseMatching::Ignore, Normalization::Smart);
    let exact = parse(&exact_text(&query.text));
    let fuzzy = has_similar(&query.text).then(|| parse(&fuzzy_text(&query.text)));
    let mut matcher = Matcher::default();
    let mut buf = Vec::new();
    let mut found: Vec<Entry> = Vec::new();
    let mut others: Vec<&Entry> = Vec::new();
    for entry in accepted {
        let name = entry.shown_name();
        // Similar names only matter while none was found as typed, unless they are asked for. A
        // name that has the text as typed has its letters in order too, so one that hasn't is out
        // after a single look, whichever of the two is wanted.
        let letters = fuzzy.as_ref().filter(|_| similar || found.is_empty());
        if letters.is_some_and(|fuzzy| !has_letters(fuzzy, name, &mut matcher, &mut buf)) {
            continue;
        }
        if name_matches(&exact, name, &mut matcher, &mut buf) {
            found.push(entry.clone());
        } else if letters.is_some() {
            others.push(entry);
        }
    }
    if !(similar || found.is_empty()) {
        others.clear();
    }
    let count = others.len();
    found.extend(others.into_iter().cloned());
    Some(NameHits {
        entries: found,
        similar: count,
    })
}

/// Whether an entry passes the query's filters (not the name text).
pub fn entry_accepted(query: &Query, entry: &Entry) -> bool {
    let modified = entry
        .modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let is_dir = entry.is_dir_like();
    // Text to find inside files: only files have any. `content:` with no text yet asks for nothing,
    // and the list stays as it was.
    if is_dir && query.content_needle().is_some() {
        return false;
    }
    query.accepts(&entry.name, is_dir, entry.size, modified)
}

/// How one field of a row given to [`filter_fields`] matches the query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldMatch {
    /// Fuzzily, with the same syntax as [`filter_entries`]: for names.
    Fuzzy,
    /// Every word of the query somewhere in the field, case ignored: for paths, where a fuzzy
    /// match would find nearly anything.
    Words,
}

/// Indexes of the rows the query matches, in input order: a row matches when any of its fields
/// does, each field as `how` says at its place (fields past its end match fuzzily). For pages whose
/// items aren't folder entries (the Recycle Bin: name and original location). `None` for a blank
/// query, meaning "no filter". Like [`filter_entries`], large lists belong in the background.
pub fn filter_fields<R, F>(rows: &[R], how: &[FieldMatch], query: &str) -> Option<Vec<usize>>
where
    R: AsRef<[F]>,
    F: AsRef<str>,
{
    if query.trim().is_empty() {
        return None;
    }
    let fuzzy = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let words = Pattern::new(
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Substring,
    );
    let mut matcher = Matcher::default();
    let mut buf = Vec::new();
    Some(
        rows.iter()
            .enumerate()
            .filter(|(_, row)| {
                row.as_ref().iter().enumerate().any(|(at, field)| {
                    let pattern = match how.get(at) {
                        Some(FieldMatch::Words) => &words,
                        Some(FieldMatch::Fuzzy) | None => &fuzzy,
                    };
                    pattern
                        .score(Utf32Str::new(field.as_ref(), &mut buf), &mut matcher)
                        .is_some()
                })
            })
            .map(|(ix, _)| ix)
            .collect(),
    )
}

/// One path match: index in the input list and the matched **byte** ranges for highlighting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMatch {
    /// Index into the `candidates` slice.
    pub index: usize,
    /// Byte ranges in the candidate that matched the query.
    pub highlights: Vec<std::ops::Range<usize>>,
}

/// For Ctrl+T: fuzzy-matches a short list of paths (recent, frequent, tabs) in path mode,
/// sorted by score with ties kept in input order (more recent first). A few hundred items
/// take microseconds, so the UI thread is fine.
pub fn rank_paths(candidates: &[String], query: &str) -> Vec<PathMatch> {
    if query.trim().is_empty() {
        return (0..candidates.len())
            .map(|index| PathMatch {
                index,
                highlights: Vec::new(),
            })
            .collect();
    }
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
    let mut buf = Vec::new();
    let mut indices = Vec::new();
    let mut scored: Vec<(u32, PathMatch)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, text)| {
            indices.clear();
            let score =
                pattern.indices(Utf32Str::new(text, &mut buf), &mut matcher, &mut indices)?;
            Some((
                score,
                PathMatch {
                    index,
                    highlights: char_ranges_to_bytes(text, &mut indices),
                },
            ))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.index.cmp(&b.1.index)));
    scored.into_iter().map(|(_, m)| m).collect()
}

/// nucleo returns char positions (possibly duplicated, unsorted); convert to merged byte ranges.
pub(crate) fn char_ranges_to_bytes(
    text: &str,
    chars: &mut Vec<u32>,
) -> Vec<std::ops::Range<usize>> {
    chars.sort_unstable();
    chars.dedup();
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let mut wanted = chars.iter().peekable();
    for (ci, (bi, ch)) in text.char_indices().enumerate() {
        let Some(&&next) = wanted.peek() else {
            break;
        };
        if usize::try_from(next).ok() != Some(ci) {
            continue;
        }
        wanted.next();
        let end = bi + ch.len_utf8();
        match out.last_mut() {
            Some(last) if last.end == bi => last.end = end,
            _ => out.push(bi..end),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;

    #[test]
    fn rank_paths_scores_and_highlights() {
        // CJK path segments check that char positions become multi-byte ranges correctly.
        let list: Vec<String> = [
            r"C:\Users\me\Downloads",
            r"D:\相簿\2026",
            r"D:\相簿\2026\十月",
            r"C:\Projects\garden-planner",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        // Blank query: everything, original order.
        assert_eq!(rank_paths(&list, " ").len(), 4);
        let ranked = rank_paths(&list, "相簿 2026");
        let order: Vec<usize> = ranked.iter().map(|m| m.index).collect();
        assert_eq!(order, [1, 2]);
        // Highlight ranges are byte ranges on char boundaries.
        for m in &ranked {
            let text = &list[m.index];
            for r in &m.highlights {
                assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
            }
            let marked: String = m.highlights.iter().map(|r| &text[r.clone()]).collect();
            assert_eq!(marked, "相簿2026");
        }
        assert_eq!(rank_paths(&list, "gardplan")[0].index, 3);
        assert!(rank_paths(&list, "zzz").is_empty());
    }

    /// Names match fuzzily, locations by the words typed: "res" finds the item from Pictures, not
    /// the one from C:\Users\me\Documents that a fuzzy match would also take (r…e…s).
    #[test]
    fn fields_match_by_name_or_by_location() {
        let rows = [
            ["report.docx", r"C:\Users\me\Documents"],
            ["photo.jpg", r"C:\Users\me\Pictures"],
            ["notes.txt", r"D:\work\docs"],
        ];
        let how = [FieldMatch::Fuzzy, FieldMatch::Words];
        assert_eq!(filter_fields(&rows, &how, " "), None, "blank: no filter");
        assert_eq!(
            filter_fields(&rows, &how, "rpt"),
            Some(vec![0]),
            "fuzzy name"
        );
        assert_eq!(filter_fields(&rows, &how, "pictures"), Some(vec![1]));
        assert_eq!(filter_fields(&rows, &how, "res"), Some(vec![1]));
        assert_eq!(
            filter_fields(&rows, &how, "d:"),
            Some(vec![2]),
            "case ignored"
        );
        assert_eq!(filter_fields(&rows, &how, "zzz"), Some(Vec::new()));
        // Fields past `how` match fuzzily.
        assert_eq!(filter_fields(&rows, &[], "res"), Some(vec![0, 1]));
    }

    fn names(list: &[Entry]) -> Vec<&str> {
        list.iter().map(|e| &*e.name).collect()
    }

    /// What the box lists for `query` before similar results are opened.
    fn filter_by_query(entries: &[Entry], query: &Query) -> Option<Vec<Entry>> {
        super::filter_by_query(entries, query, false).map(|hits| hits.entries)
    }

    /// The names with the text as typed come first, the similar ones only when asked for or when
    /// there is nothing else; each part keeps the folder's order, whatever comes first in it.
    #[test]
    fn similar_names_follow_the_ones_as_typed() {
        let list: Vec<Entry> = [
            "a-4-8-0.txt",
            "The Show 480P.mkv",
            "x4x8x0.txt",
            "old 480.avi",
            "zebra.txt",
        ]
        .iter()
        .map(|n| Entry::new(*n, EntryKind::File, 0, None, 0))
        .collect();
        let run = |text: &str, similar: bool| {
            let query = Query::parse(text, crate::index_query::Clock::default());
            let hits = super::filter_by_query(&list, &query, similar).unwrap();
            let names: Vec<String> = hits.entries.iter().map(|e| e.name.to_string()).collect();
            (names, hits.similar)
        };
        let owned = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
        let exact = ["The Show 480P.mkv", "old 480.avi"];
        assert_eq!(run("480", false), (owned(&exact), 0));
        assert_eq!(
            run("480", true),
            (
                owned(&[
                    "The Show 480P.mkv",
                    "old 480.avi",
                    "a-4-8-0.txt",
                    "x4x8x0.txt"
                ]),
                2
            )
        );
        // None as typed: the similar ones without asking, and none for a text that has none.
        assert_eq!(run("shw480", false), (owned(&["The Show 480P.mkv"]), 1));
        assert_eq!(run("'shw480", true), (Vec::new(), 0));
        assert_eq!(run("ext:avi", true), (owned(&["old 480.avi"]), 0));
        assert_eq!(run("480 ext:txt", false).1, 2);
    }

    /// Asked in one pass, the letters are found in the same names the fuzzy match finds them in.
    #[test]
    fn the_letters_are_found_where_the_fuzzy_match_finds_them() {
        let names = [
            "Report final.txt",
            "r_e_p_o_r_t",
            "résumé.pdf",
            "RESUME",
            "报告 2026.docx",
            "ＲＥＰＯＲＴ.txt",
            "4_🌷_x.png",
            "e\u{301}te\u{301}.png",
            "rep",
            "",
        ];
        let texts = [
            "rep",
            "rpt",
            "report",
            "resume",
            "résumé",
            "bg26",
            "baogao",
            "报告",
            "x.png",
            "ete",
            "ｒｅｐ",
            "^rep",
            "txt$",
            "rep !fin",
            "fin rep",
        ];
        for text in texts {
            let pattern = Pattern::parse(
                &fuzzy_text(text),
                CaseMatching::Ignore,
                Normalization::Smart,
            );
            let (mut matcher, mut buf) = (Matcher::default(), Vec::new());
            for name in names {
                assert_eq!(
                    has_letters(&pattern, name, &mut matcher, &mut buf),
                    name_matches(&pattern, name, &mut matcher, &mut buf),
                    "{text} in {name}"
                );
            }
        }
    }

    /// A folder named by its desktop.ini is found by the name shown, not the one on disk (#370).
    #[test]
    fn a_shown_name_is_what_the_filter_matches() {
        let list = vec![
            Entry::new("Documents", EntryKind::Dir, 0, None, 1).with_shown(Some("文件".into())),
            Entry::new("Docs backup", EntryKind::Dir, 0, None, 0),
        ];
        assert_eq!(
            names(&filter_entries(&list, "文件").unwrap()),
            ["Documents"]
        );
        let by_file_name = filter_entries(&list, "documents").unwrap();
        assert!(
            !names(&by_file_name).contains(&"Documents"),
            "{:?}",
            names(&by_file_name)
        );
    }

    /// #1254: the folder's filter takes Explorer wildcards (they are filters of the query).
    #[test]
    fn wildcards_filter_whole_names() {
        let list: Vec<Entry> = ["Cargo.toml", "a.PNG", "b.png", "src", "ab"]
            .iter()
            .map(|n| Entry::new(*n, EntryKind::File, 0, None, 0))
            .collect();
        let run = |text: &str| {
            let query = Query::parse(text, crate::index_query::Clock::default());
            filter_by_query(&list, &query).unwrap_or_default()
        };
        assert_eq!(run("*.*").len(), 5);
        assert_eq!(names(&run("*.png")), ["a.PNG", "b.png"]);
        assert_eq!(names(&run("?.png")), ["a.PNG", "b.png"]);
        assert_eq!(names(&run("a*b")), ["ab"]);
    }

    #[test]
    fn fuzzy_keeps_order_and_supports_syntax() {
        let list: Vec<Entry> = [
            "Cargo.toml",
            "README.md",
            "report_2026.docx",
            "src",
            "cargo-lock.txt",
        ]
        .iter()
        .map(|n| Entry::new(*n, EntryKind::File, 0, None, 0))
        .collect();
        assert!(filter_entries(&list, "  ").is_none());
        // Fuzzy: c-r-g in order is enough; original order kept.
        assert_eq!(
            names(&filter_entries(&list, "crg").unwrap()),
            ["Cargo.toml", "cargo-lock.txt"]
        );
        // Case is ignored, uppercase in the term or not.
        assert_eq!(
            names(&filter_entries(&list, "Crg").unwrap()),
            ["Cargo.toml", "cargo-lock.txt"]
        );
        assert_eq!(
            names(&filter_entries(&list, "README").unwrap()),
            ["README.md"]
        );
        assert_eq!(
            names(&filter_entries(&list, "readme").unwrap()),
            ["README.md"]
        );
        assert_eq!(names(&filter_entries(&list, "^src").unwrap()), ["src"]);
        assert_eq!(
            names(&filter_entries(&list, ".md$").unwrap()),
            ["README.md"]
        );
        assert_eq!(
            names(&filter_entries(&list, "report").unwrap()),
            ["report_2026.docx"]
        );
        assert_eq!(
            names(&filter_entries(&list, "cargo !lock").unwrap()),
            ["Cargo.toml"]
        );
    }
    /// #217: Chinese names match by full pinyin and by initials, Simplified and Traditional, with
    /// the search box syntax too; other names are left as they were.
    #[test]
    fn chinese_names_match_by_pinyin() {
        use crate::index_query::Clock;
        let list: Vec<Entry> = [
            "报告.docx",
            "報告 2026.pdf",
            "银行流水.xlsx",
            "bg.png",
            "report.txt",
            "照片",
        ]
        .iter()
        .map(|n| Entry::new(*n, EntryKind::File, 0, None, 0))
        .collect();
        assert_eq!(
            names(&filter_entries(&list, "bg").unwrap()),
            ["报告.docx", "報告 2026.pdf", "bg.png"]
        );
        assert_eq!(
            names(&filter_entries(&list, "baogao").unwrap()),
            ["报告.docx", "報告 2026.pdf"]
        );
        assert_eq!(
            names(&filter_entries(&list, "yinhang").unwrap()),
            ["银行流水.xlsx"],
            "the other reading of 行"
        );
        assert_eq!(
            names(&filter_entries(&list, "bg 2026").unwrap()),
            ["報告 2026.pdf"],
            "mixed with Latin"
        );
        assert_eq!(
            names(&filter_entries(&list, "报告").unwrap()),
            ["报告.docx"]
        );
        assert_eq!(names(&filter_entries(&list, "zp").unwrap()), ["照片"]);
        let q = |s: &str| Query::parse(s, Clock::default());
        assert_eq!(
            names(&filter_by_query(&list, &q("bg ext:pdf")).unwrap()),
            ["報告 2026.pdf"]
        );
        assert!(filter_entries(&list, "xyz").unwrap().is_empty());
    }

    #[test]
    fn query_filters_then_matches_names() {
        use crate::index_query::Clock;
        let mb = 1024 * 1024;
        let list = vec![
            Entry::new("photos", EntryKind::Dir, 0, None, 0),
            Entry::new("trip.jpg", EntryKind::File, 3 * mb, None, 0),
            Entry::new("thumb.jpg", EntryKind::File, 10, None, 0),
            Entry::new("trip notes.txt", EntryKind::File, 10, None, 0),
        ];
        let q = |s: &str| Query::parse(s, Clock::default());
        assert!(filter_by_query(&list, &q(" ")).is_none());
        assert_eq!(
            names(&filter_by_query(&list, &q("type:image")).unwrap()),
            ["trip.jpg", "thumb.jpg"]
        );
        assert_eq!(
            names(&filter_by_query(&list, &q("trip size:>1mb")).unwrap()),
            ["trip.jpg"]
        );
        assert_eq!(
            names(&filter_by_query(&list, &q("folder:")).unwrap()),
            ["photos"]
        );
        // Content search leaves the list as it is until its text is typed, then keeps files only.
        for blank in ["content:", r#"content:"""#, r#"content:" ""#] {
            let shown = filter_by_query(&list, &q(blank)).unwrap();
            assert_eq!(names(&shown), names(&list), "{blank}");
        }
        assert!(!entry_accepted(&q("content:x"), &list[0]));
        assert!(entry_accepted(&q("content:x"), &list[1]));
        // Unknown terms stay fuzzy name text (fzf syntax still works).
        assert_eq!(
            names(&filter_by_query(&list, &q("trip !notes")).unwrap()),
            ["trip.jpg"]
        );
        // Case is ignored in the name text, with other filters too.
        assert_eq!(
            names(&filter_by_query(&list, &q("TRIP size:>1mb")).unwrap()),
            ["trip.jpg"]
        );
    }

    /// What a key typed in the box costs in a folder of 100,000 items, query by query (`cargo
    /// nextest run --release --workspace -E "test(folder_filter_speed)" --run-ignored all
    /// --no-capture`).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn folder_filter_speed() {
        let list: Vec<Entry> = (0..100_000u32)
            .map(|i| {
                let n = i.wrapping_mul(2_654_435_761) % 1_000_000;
                let name = match i % 5 {
                    0 => format!("Report {n} final.txt"),
                    1 => format!("img_{n:06}.JPG"),
                    2 => format!("notes-{n}.md"),
                    3 => format!("報告 {n}.docx"),
                    _ => format!("Data{n}"),
                };
                Entry::new(name, EntryKind::File, 0, None, 0)
            })
            .collect();
        // Many names as typed, few, only similar ones (`rprt`), none, and two words.
        for text in [
            "report", "img_04", "jpg", "rprt", "ntsmd", "zzz", "rp", "baogao", "報告", "final 12",
        ] {
            let query = Query::parse(text, crate::index_query::Clock::default());
            let mut found = 0;
            let mut took: Vec<std::time::Duration> = (0..15)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let hits = filter_by_query(&list, &query);
                    let took = started.elapsed();
                    found = hits.map_or(0, |hits| hits.len());
                    took
                })
                .collect();
            took.sort_unstable();
            println!("{text}: {:.2?}, {found} names", took[took.len() / 2]);
        }
    }

    /// Text that starts with digits is found as typed like any other: whatever the case of the
    /// letters after them, and at the very end of a name (#1364). As the exact searches match it.
    #[test]
    fn digits_before_letters_match_in_any_case() {
        let found = |text: &str, name: &str| {
            let pattern = Pattern::parse(
                &crate::index_query::exact_text(text),
                CaseMatching::Ignore,
                Normalization::Smart,
            );
            name_matches(&pattern, name, &mut Matcher::default(), &mut Vec::new())
        };
        assert!(found("1080p", "Film 1080p.mkv"), "the same case");
        assert!(found("1080p", "Film 1080P.mkv"), "a capital in the name");
        assert!(found("480p", "Show 480p"), "the end of the name");
        assert!(found("11a", "1-111a.txt"), "the digits start one later");
        assert!(!found("1080p", "Film 1080.p.mkv"));
    }

    /// A Scoop cache file is found by the product's name as typed, capitals and all.
    #[test]
    fn a_term_with_capitals_finds_a_lowercase_name() {
        use crate::index_query::Clock;
        let list: Vec<Entry> = ["heronite#2.0.0#abcdef.zip", "other.zip"]
            .iter()
            .map(|n| Entry::new(*n, EntryKind::File, 0, None, 0))
            .collect();
        let q = Query::parse("Heronite", Clock::default());
        assert_eq!(
            names(&filter_by_query(&list, &q).unwrap()),
            ["heronite#2.0.0#abcdef.zip"]
        );
    }
}
