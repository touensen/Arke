// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where a name has the words of a search as typed, for the lists to mark them (#1133, #1331).
//!
//! The words are read as the searches read them (nucleo's parsing of [`exact_text`]) and compared
//! as nucleo compares them: whatever the case, and whatever the accents unless the word has one.
//! So a name found as typed has each of its words marked, and a name that is only similar those it
//! really has. A word that isn't in a Chinese name as it is written marks the characters it spells
//! (`crate::pinyin`).

use std::ops::Range;

use nucleo::chars::{normalize, to_lower_case};
use nucleo::pattern::{AtomKind, CaseMatching, Normalization, Pattern};

use crate::filter::char_ranges_to_bytes;
use crate::index_query::exact_text;
use crate::pinyin::spellings_with_origins;

/// The words of a search, to look for in the names it lists.
#[derive(Clone, Debug)]
pub struct NameWords(Vec<Word>);

#[derive(Clone, Debug)]
struct Word {
    /// Its letters, case folded.
    letters: Vec<char>,
    /// Anywhere in the name, at its start (`^`), at its end (`$`) or the whole of it.
    place: AtomKind,
    /// Typed with an accent, so it is only found with it.
    accented: bool,
}

/// A letter of a name, as words are compared with it.
struct Letter {
    /// Its first byte in the name.
    at: usize,
    /// Its place among the name's chars.
    nth: usize,
    /// Case folded.
    folded: char,
    /// Case folded and without its accent.
    plain: char,
}

impl NameWords {
    /// The words of `text`, the name text of a query ([`crate::index_query::Query::text`]).
    /// `None` when it has none to find in a name: no text, or only words to leave out (`!old`).
    pub fn of(text: &str) -> Option<Self> {
        let text = exact_text(text);
        let pattern = Pattern::parse(&text, CaseMatching::Ignore, Normalization::Smart);
        let words: Vec<Word> = pattern
            .atoms
            .iter()
            .filter(|atom| !atom.negative)
            .filter_map(|atom| {
                let mut letters: Vec<char> = atom.needle_text().chars().collect();
                let mut place = atom.kind;
                // `docs\report`: what comes after the folders is in the name.
                if let Some(at) = letters.iter().rposition(|c| matches!(c, '\\' | '/')) {
                    letters.drain(..=at);
                    if place != AtomKind::Postfix {
                        place = AtomKind::Substring;
                    }
                }
                (!letters.is_empty()).then(|| Word {
                    accented: letters.iter().any(|&c| normalize(c) != c),
                    letters,
                    place,
                })
            })
            .collect();
        (!words.is_empty()).then_some(Self(words))
    }

    /// The bytes of `name` the words are in, in order and apart from one another.
    pub fn find(&self, name: &str) -> Vec<Range<usize>> {
        let own = letters(name);
        let mut spelled: Option<Vec<(Vec<Letter>, Vec<u32>)>> = None;
        let mut found: Vec<Range<usize>> = Vec::new();
        for word in &self.0 {
            let places = word.places(&own);
            if !places.is_empty() {
                found.extend(places.into_iter().map(|place| {
                    let end = own.get(place.end).map_or(name.len(), |next| next.at);
                    own[place.start].at..end
                }));
                continue;
            }
            // None for a name without Han characters, which costs one look at its bytes.
            let spelled = spelled.get_or_insert_with(|| {
                spellings_with_origins(name)
                    .into_iter()
                    .map(|spelling| (letters(&spelling.text), spelling.from))
                    .collect()
            });
            let chars = spelled.iter().find_map(|(text, from)| {
                let chars: Vec<u32> = word
                    .places(text)
                    .into_iter()
                    .flatten()
                    .filter_map(|k| from.get(text[k].nth).copied())
                    .collect();
                (!chars.is_empty()).then_some(chars)
            });
            if let Some(mut chars) = chars {
                found.extend(char_ranges_to_bytes(name, &mut chars));
            }
        }
        joined(found)
    }
}

impl Word {
    /// Where the word is in `name`, from which letter to which; none twice over the same letters.
    fn places(&self, name: &[Letter]) -> Vec<Range<usize>> {
        let len = self.letters.len();
        let mut places = Vec::new();
        let Some(last) = name.len().checked_sub(len) else {
            return places;
        };
        let (mut from, to) = match self.place {
            AtomKind::Prefix => (0, 0),
            AtomKind::Postfix => (last, last),
            AtomKind::Exact if last > 0 => return places,
            _ => (0, last),
        };
        let same = |c: char, letter: &Letter| {
            if self.accented {
                c == letter.folded
            } else {
                c == letter.plain
            }
        };
        while from <= to {
            let mut pairs = self.letters.iter().zip(&name[from..]);
            if pairs.all(|(&c, letter)| same(c, letter)) {
                places.push(from..from + len);
                from += len;
            } else {
                from += 1;
            }
        }
        places
    }
}

/// The letters of `text`.
fn letters(text: &str) -> Vec<Letter> {
    text.char_indices()
        .enumerate()
        .filter(|(_, (_, c))| !sits_on_a_letter(*c))
        .map(|(nth, (at, c))| {
            let (folded, plain) = if c.is_ascii() {
                (c.to_ascii_lowercase(), c.to_ascii_lowercase())
            } else {
                (to_lower_case(c), to_lower_case(normalize(c)))
            };
            Letter {
                at,
                nth,
                folded,
                plain,
            }
        })
        .collect()
}

/// An accent or a variant mark written as a char of its own after its letter. nucleo matches a
/// letter by its first char, so these are passed over, and marked along with it.
const fn sits_on_a_letter(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{20d0}'..='\u{20ff}' | '\u{fe00}'..='\u{fe0f}')
}

/// `ranges` in order, those that touch or overlap made one.
fn joined(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match out.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => out.push(range),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{Entry, EntryKind};
    use crate::filter::filter_by_query;
    use crate::index_query::{Clock, Query};

    /// What of `name` is marked for `text`, the parts with `|` between them.
    fn marked(text: &str, name: &str) -> String {
        let parts: Vec<&str> = NameWords::of(text)
            .map_or_else(Vec::new, |words| words.find(name))
            .into_iter()
            .map(|range| &name[range])
            .collect();
        parts.join("|")
    }

    #[test]
    fn words_are_marked_wherever_the_name_has_them() {
        for (text, name, want) in [
            ("report", "Report of the reports.txt", "Report|report"),
            ("1080p", "Film 1080P.mkv", "1080P"),
            // Several words; those that touch or overlap are one mark.
            ("2026 rep", "report 2026.txt", "rep|2026"),
            ("rep port", "report.txt", "report"),
            // A similar name: none of its letters.
            ("report", "r_e_p_o_r_t.txt", ""),
            // The marks of the search's syntax.
            ("^rep", "rep rep.txt", "rep"),
            (".txt$", "a.txt.txt", ".txt"),
            ("'rep", "my rep", "rep"),
            ("^rep$", "rep", "rep"),
            ("^rep$", "reps", ""),
            ("rep !old", "rep old", "rep"),
            ("!old", "rep old", ""),
            (r"docs\rep", "report", "rep"),
            (r"docs\", "docs", ""),
            ("", "report", ""),
            // Accents and case, as the search has them.
            ("resume", "Mon Résumé.pdf", "Résumé"),
            ("résumé", "RÉSUMÉ resume", "RÉSUMÉ"),
            ("cafe", "cafe\u{301}s", "cafe\u{301}"),
            // Full-width letters, emoji and right-to-left names.
            ("ｒｅｐ", "２０２６ＲＥＰ.txt", "ＲＥＰ"),
            ("x.png", "4_🌷_x.png", "x.png"),
            ("🌷", "4_🌷_x.png", "🌷"),
            ("דוח", "סיכום דוח 2026.pdf", "דוח"),
            // Chinese, as written and as spelled.
            ("报告", "季度报告.docx", "报告"),
            ("bg docx", "季度报告.docx", "报告|docx"),
            ("baogao", "季度报告.docx", "报告"),
            ("jdbg 26", "2026季度报告.docx", "26季度报告"),
        ] {
            assert_eq!(marked(text, name), want, "{text} in {name}");
        }
    }

    /// Whatever the filter finds as typed has something to mark, and marks are whole characters.
    #[test]
    fn a_name_found_as_typed_has_its_words_marked() {
        let names = [
            "Report final.txt",
            "Ünïcode Ärger.md",
            "4_🌷_x.png",
            "报告 2026.docx",
            "e\u{301}te\u{301}.png",
            "ＲＥＰＯＲＴ.txt",
            "تقرير 2026.pdf",
            "zz",
        ];
        let list: Vec<Entry> = names
            .iter()
            .map(|n| Entry::new(*n, EntryKind::File, 0, None, 0))
            .collect();
        for text in [
            "rep",
            "unicode",
            "arger",
            "x.png",
            "bg",
            "te",
            "2026",
            "تقرير",
            "ｒｅｐ",
            "z",
        ] {
            let query = Query::parse(text, Clock::default());
            let hits = filter_by_query(&list, &query, false).unwrap();
            let exact = hits.entries.len() - hits.similar;
            assert!(exact > 0, "{text} finds nothing");
            for entry in &hits.entries[..exact] {
                assert!(!marked(text, &entry.name).is_empty(), "{text}: {entry:?}");
            }
        }
    }

    /// What the marks of one name cost, which a search's rows ask for every frame (`cargo nextest
    /// run --release --workspace -E "test(name_words_speed)" --run-ignored all --no-capture`).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn name_words_speed() {
        for (text, name) in [
            (
                "report",
                "Quarterly report for the board, final version 3.docx",
            ),
            (
                "résumé",
                "Quarterly report for the board, final version 3.docx",
            ),
            ("报告", "2026年第三季度财务报告（最终版）.docx"),
            ("baogao", "2026年第三季度财务报告（最终版）.docx"),
        ] {
            let started = std::time::Instant::now();
            let words = NameWords::of(text).unwrap();
            let mut marks = 0;
            for _ in 0..10_000 {
                marks += words.find(name).len();
            }
            let each = started.elapsed() / 10_000;
            println!("{text}: {each:.2?} a name, {} marks", marks / 10_000);
        }
    }
}
