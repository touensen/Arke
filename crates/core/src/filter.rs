//! Live filter for the current folder: nucleo fuzzy match on names, keeping the sort order.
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
use crate::index_query::Query;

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

/// Like [`filter_entries`], but with the search box syntax ([`Query`]): filters (`ext:`, `size:`,
/// `dm:`, `type:`...) narrow the list first, then the name text matches fuzzily. Content search is
/// not done here (it reads files; see [`crate::content`]), but folders drop out when it is on.
/// `None` when the query is empty, meaning "no filter".
pub fn filter_by_query(entries: &[Entry], query: &Query) -> Option<Vec<Entry>> {
    if query.is_empty() && query.content.is_none() {
        return None;
    }
    let pattern = (!query.text.trim().is_empty())
        .then(|| Pattern::parse(&query.text, CaseMatching::Ignore, Normalization::Smart));
    let mut matcher = Matcher::default();
    let mut buf = Vec::new();
    Some(
        entries
            .iter()
            .filter(|e| entry_accepted(query, e))
            .filter(|e| {
                pattern
                    .as_ref()
                    .is_none_or(|p| name_matches(p, e.shown_name(), &mut matcher, &mut buf))
            })
            .cloned()
            .collect(),
    )
}

/// Whether an entry passes the query's filters (not the name text).
pub fn entry_accepted(query: &Query, entry: &Entry) -> bool {
    let modified = entry
        .modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let is_dir = entry.is_dir_like();
    // `content:` is still being typed (no text yet): files only, like when it has text.
    if is_dir && query.content.is_some() {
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
        // Content search keeps files only, even before the text is typed.
        assert_eq!(
            names(&filter_by_query(&list, &q("content:")).unwrap()).len(),
            3
        );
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
