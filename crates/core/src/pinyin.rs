// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Pinyin spellings of Chinese names (#217): `baogao` or `bg` finds 报告.docx and 報告.docx.
//!
//! A name with Han characters is also matched as its spellings: each Han character replaced by
//! its reading (full pinyin, `baogao.docx`) or by the reading's first letter (initials,
//! `bg.docx`), everything else kept as it is. A character read more than one way gives a few
//! more spellings (银行: `yinxing`, `yinhang`). Simplified and Traditional characters each have
//! their own readings, so both are found the same way.
//!
//! A match of the name itself always counts first: spellings are only tried when the name doesn't
//! match, and score a quarter lower ([`spelled_score`]), so `bg.png` ranks above 报告.docx for
//! `bg`. Names without Han characters never get here (one check of the name's bytes, or of the
//! index's char mask, which the index already has).
//!
//! The readings: `data/pinyin.txt` (every character of U+4E00-U+9FFF, generated from the Unicode
//! CLDR Han-Latin transform by `tools/gen-pinyin.ps1`) and `data/pinyin-more.txt` (characters read
//! more than one way, by hand). Read into a table of 2 bytes per character the first time a name
//! with Han characters is spelled (about 42 KB, under a millisecond).

use std::sync::LazyLock;

use nucleo::pattern::Pattern;
use nucleo::{Matcher, Utf32Str};

/// The characters with readings: CJK Unified Ideographs, which hold every Han character of
/// everyday Simplified and Traditional Chinese.
const FIRST: u32 = 0x4E00;
const LAST: u32 = 0x9FFF;

/// The most common reading of each character, a line per reading: `bao 包宝保报...`.
const READINGS: &str = include_str!("../data/pinyin.txt");
/// Characters read more than one way, a line each: `行 xing hang`, the most likely first.
const MORE: &str = include_str!("../data/pinyin-more.txt");

/// Most spellings of a name: full pinyin and initials of the likely reading, and of a few others.
pub(crate) const MAX_SPELLINGS: usize = 8;
/// Most ways of reading a name's characters spelled ([`choices`]).
const MAX_CHOICES: usize = 4;
/// Longest spelling kept, in bytes (as long as the index keeps a name).
const MAX_LEN: usize = 0x3FFF;

/// Set in [`Table::first`] for a character listed in [`MORE`].
const IN_MORE: u16 = 0x8000;

struct Table {
    /// Every reading once.
    syllables: Vec<&'static str>,
    /// Per character from [`FIRST`]: its reading's place in `syllables` plus one (0: none),
    /// with [`IN_MORE`] when it has more readings.
    first: Vec<u16>,
    /// The characters with more readings and all their readings, by character.
    more: Vec<(char, Vec<&'static str>)>,
}

static TABLE: LazyLock<Table> = LazyLock::new(Table::read);

impl Table {
    fn read() -> Self {
        let mut first = vec![0u16; (LAST - FIRST + 1) as usize];
        let mut syllables = Vec::new();
        for line in READINGS
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let Some((syllable, chars)) = line.split_once(' ') else {
                continue;
            };
            syllables.push(syllable);
            let Ok(n) = u16::try_from(syllables.len()) else {
                break;
            };
            for c in chars.chars() {
                if let Some(cell) = slot(c).and_then(|at| first.get_mut(at)) {
                    *cell = n;
                }
            }
        }
        let mut more = Vec::new();
        for line in MORE
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let mut words = line.split_whitespace();
            let Some(c) = words.next().and_then(|w| w.chars().next()) else {
                continue;
            };
            let readings: Vec<&'static str> = words.collect();
            if let Some(cell) = slot(c).and_then(|at| first.get_mut(at))
                && !readings.is_empty()
            {
                *cell |= IN_MORE;
                more.push((c, readings));
            }
        }
        more.sort_by_key(|(c, _)| *c);
        Self {
            syllables,
            first,
            more,
        }
    }

    /// The readings of `c`, the most likely first; none for anything but a Han character.
    fn readings(&self, c: char) -> &[&'static str] {
        let Some(&n) = slot(c).and_then(|at| self.first.get(at)) else {
            return &[];
        };
        if n & IN_MORE != 0
            && let Ok(at) = self.more.binary_search_by_key(&c, |(m, _)| *m)
        {
            return &self.more[at].1;
        }
        match n & !IN_MORE {
            0 => &[],
            n => self
                .syllables
                .get(usize::from(n - 1))
                .map_or(&[][..], std::slice::from_ref),
        }
    }
}

/// The first letter of `c`'s most likely reading, uppercase (报 and 報: `B`); `None` for
/// anything but a Han character. Grouping by name files a Chinese name under it (#1403), the
/// letter the name's initials search for (#217).
pub(crate) fn initial(c: char) -> Option<char> {
    slot(c)?;
    TABLE
        .readings(c)
        .first()
        .and_then(|reading| reading.chars().next())
        .map(|letter| letter.to_ascii_uppercase())
}

/// Where `c` is in [`Table::first`], if it is a character the table covers.
fn slot(c: char) -> Option<usize> {
    let cp = u32::from(c);
    (FIRST..=LAST).contains(&cp).then(|| (cp - FIRST) as usize)
}

/// Whether `name` has a character the table covers. ASCII names cost one check.
pub(crate) fn has_han(name: &str) -> bool {
    !name.is_ascii() && name.chars().any(|c| slot(c).is_some())
}

/// One way to spell a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spelling {
    /// The name with its Han characters spelled out.
    pub(crate) text: String,
    /// For each char of `text`, which char of the name it comes from (only from
    /// [`spellings_with_origins`]).
    pub(crate) from: Vec<u32>,
}

/// The pinyin spellings of `name` (none when it has no Han character), at most
/// [`MAX_SPELLINGS`], none twice: full pinyin, then initials, for each way of reading it
/// ([`choices`]).
pub(crate) fn spellings(name: &str) -> Vec<String> {
    spell(name, false).into_iter().map(|s| s.text).collect()
}

/// [`spellings`] with where each char comes from, for highlighting what matched.
pub(crate) fn spellings_with_origins(name: &str) -> Vec<Spelling> {
    spell(name, true)
}

fn spell(name: &str, origins: bool) -> Vec<Spelling> {
    if !has_han(name) {
        return Vec::new();
    }
    let table = &*TABLE;
    let chars: Vec<char> = name.chars().collect();
    let readings: Vec<&[&str]> = chars.iter().map(|&c| table.readings(c)).collect();
    if readings.iter().all(|r| r.is_empty()) {
        return Vec::new();
    }
    let mut out: Vec<Spelling> = Vec::new();
    for choice in choices(&readings) {
        for initials in [false, true] {
            let mut text = String::with_capacity(name.len() * 2);
            let mut from = Vec::new();
            for (i, (&c, r)) in chars.iter().zip(&readings).enumerate() {
                let at = u32::try_from(i).unwrap_or(u32::MAX);
                if let Some(&reading) = r.get(usize::from(choice.get(i).copied().unwrap_or(0))) {
                    let part = if initials {
                        reading.get(..1).unwrap_or(reading)
                    } else {
                        reading
                    };
                    text.push_str(part);
                    if origins {
                        // Readings are ASCII: a char per byte.
                        from.extend(std::iter::repeat_n(at, part.len()));
                    }
                } else {
                    text.push(c);
                    if origins {
                        from.push(at);
                    }
                }
            }
            if text.len() <= MAX_LEN && !out.iter().any(|s| s.text == text) {
                out.push(Spelling { text, from });
                if out.len() == MAX_SPELLINGS {
                    return out;
                }
            }
        }
    }
    out
}

/// Which reading each char takes in each spelling (0: the most likely), at most
/// [`MAX_CHOICES`]: the most likely reading of every char first. With one char read more than
/// one way, each of its readings; with two, every pair of their first two; with more, each of
/// the first few read its second way alone.
fn choices(readings: &[&[&str]]) -> Vec<Vec<u8>> {
    let several: Vec<usize> = readings
        .iter()
        .enumerate()
        .filter(|(_, r)| r.len() > 1)
        .map(|(i, _)| i)
        .collect();
    let likely = vec![0u8; readings.len()];
    let with = |picks: &[(usize, usize)]| {
        let mut choice = likely.clone();
        for &(at, k) in picks {
            if let (Some(slot), Ok(k)) = (choice.get_mut(at), u8::try_from(k)) {
                *slot = k;
            }
        }
        choice
    };
    let mut out = vec![likely.clone()];
    match *several.as_slice() {
        [] => {}
        [one] => {
            for k in 1..readings[one].len() {
                out.push(with(&[(one, k)]));
            }
        }
        [a, b] => {
            for (ka, kb) in [(1, 0), (0, 1), (1, 1)] {
                out.push(with(&[(a, ka), (b, kb)]));
            }
        }
        _ => {
            for &at in several.iter().take(MAX_CHOICES - 1) {
                out.push(with(&[(at, 1)]));
            }
        }
    }
    out.truncate(MAX_CHOICES);
    out
}

/// What a match of a spelling scores: a quarter below the same match of a name, so names that
/// match as typed come first.
pub(crate) const fn spelled_score(score: u32) -> u32 {
    score - score / 4
}

/// `pattern`'s best score over `spellings` ([`spelled_score`]), if it matches one.
pub(crate) fn best_spelled<'a>(
    pattern: &Pattern,
    spellings: impl IntoIterator<Item = &'a str>,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
) -> Option<u32> {
    spellings
        .into_iter()
        .filter_map(|text| pattern.score(Utf32Str::new(text, buf), matcher))
        .max()
        .map(spelled_score)
}

/// `pattern`'s score on `name`, or failing that on its pinyin spellings (lower,
/// [`spelled_score`]). For names spelled on the fly (a folder's listing, a search's walk); the
/// index keeps each name's spellings instead.
pub(crate) fn name_score(
    pattern: &Pattern,
    name: &str,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
) -> Option<u32> {
    pattern
        .score(Utf32Str::new(name, buf), matcher)
        .or_else(|| {
            best_spelled(
                pattern,
                spellings(name).iter().map(String::as_str),
                matcher,
                buf,
            )
        })
}

/// [`name_score`] with the matched chars of `name` appended to `indices` (char positions, for
/// highlighting): a spelling's matched letters mark the characters they spell.
pub(crate) fn name_indices(
    pattern: &Pattern,
    name: &str,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
    indices: &mut Vec<u32>,
) -> Option<u32> {
    let before = indices.len();
    if let Some(score) = pattern.indices(Utf32Str::new(name, buf), matcher, indices) {
        return Some(score);
    }
    indices.truncate(before);
    let mut best: Option<(u32, Vec<u32>)> = None;
    let mut found = Vec::new();
    for spelling in spellings_with_origins(name) {
        found.clear();
        let Some(score) = pattern.indices(Utf32Str::new(&spelling.text, buf), matcher, &mut found)
        else {
            continue;
        };
        if best.as_ref().is_none_or(|(top, _)| score > *top) {
            let chars = found
                .iter()
                .filter_map(|&k| spelling.from.get(k as usize).copied())
                .collect();
            best = Some((score, chars));
        }
    }
    let (score, chars) = best?;
    indices.extend(chars);
    Some(spelled_score(score))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucleo::pattern::{CaseMatching, Normalization};

    fn pattern(text: &str) -> Pattern {
        Pattern::parse(text, CaseMatching::Smart, Normalization::Smart)
    }

    fn matches(query: &str, name: &str) -> bool {
        let mut matcher = Matcher::default();
        name_score(&pattern(query), name, &mut matcher, &mut Vec::new()).is_some()
    }

    #[test]
    fn the_table_reads_every_character_once() {
        let table = &*TABLE;
        let covered = table.first.iter().filter(|&&n| n & !IN_MORE != 0).count();
        assert!(covered > 20_000, "{covered}");
        assert!(table.syllables.len() > 400, "{}", table.syllables.len());
        assert!(
            table
                .syllables
                .iter()
                .all(|s| { !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase()) })
        );
        // Every character with more readings is one the table covers, with ASCII readings.
        assert!(table.more.len() > 100);
        assert!(table.more.iter().all(|(c, r)| slot(*c).is_some()
            && r.iter().all(|s| s.bytes().all(|b| b.is_ascii_lowercase()))));
        assert_eq!(table.readings('报'), ["bao"]);
        assert_eq!(table.readings('報'), ["bao"]);
        assert_eq!(table.readings('女'), ["nv"], "ü typed as v");
        assert_eq!(table.readings('长'), ["chang", "zhang"]);
        assert!(table.readings('a').is_empty());
        assert!(table.readings('あ').is_empty());
    }

    #[test]
    fn names_spell_in_full_pinyin_and_initials() {
        assert_eq!(spellings("报告.docx"), ["baogao.docx", "bg.docx"]);
        assert_eq!(spellings("報告.docx"), ["baogao.docx", "bg.docx"]);
        assert_eq!(
            spellings("2026季度報告 v2.xlsx"),
            ["2026jidubaogao v2.xlsx", "2026jdbg v2.xlsx"]
        );
        assert!(spellings("report.docx").is_empty());
        assert!(spellings("café.txt").is_empty(), "no Han character");
        assert!(spellings("").is_empty());
    }

    /// A character read more than one way gives a spelling for each reading, the likely first;
    /// a name full of them stays at a few spellings.
    #[test]
    fn polyphonic_characters_are_spelled_each_way() {
        let bank = spellings("银行流水.pdf");
        assert_eq!(bank[0], "yinxingliushui.pdf");
        assert!(bank.contains(&"yinhangliushui.pdf".to_string()), "{bank:?}");
        assert!(bank.contains(&"yxls.pdf".to_string()), "{bank:?}");
        assert!(bank.contains(&"yhls.pdf".to_string()), "{bank:?}");
        // Two of them: every pair of readings.
        let city = spellings("重庆银行");
        for want in ["zhongqingyinxing", "chongqingyinhang", "cqyh", "zqyx"] {
            assert!(city.contains(&want.to_string()), "{want}: {city:?}");
        }
        let many = spellings("长行重乐都还和大调传单参会");
        assert!(many.len() <= MAX_SPELLINGS, "{many:?}");
        assert_eq!(many[0], "changxingzhongledouhaihedadiaochuandancanhui");
    }

    #[test]
    fn full_pinyin_initials_and_mixed_queries_match() {
        for query in [
            "baogao",
            "bg",
            "bao",
            "baog",
            "bgao",
            "report bg",
            "docx bg",
        ] {
            let name = if query.starts_with("report") {
                "report 报告.docx"
            } else {
                "报告.docx"
            };
            assert!(matches(query, name), "{query} {name}");
        }
        assert!(matches("bg", "報告.docx"), "Traditional");
        assert!(matches("yinhang", "银行流水.pdf"), "the other reading");
        assert!(
            matches("yhls", "銀行流水.pdf"),
            "Traditional, the other reading"
        );
        assert!(
            matches("cqyh", "重庆银行.pdf"),
            "two characters read the other way"
        );
        assert!(matches("^bg", "报告.docx"));
        assert!(matches("bg.docx$", "报告.docx"));
        assert!(matches("'jidu", "2026季度报告.xlsx"));
        assert!(
            !matches("'jdbao", "2026季度报告.xlsx"),
            "initials and full pinyin mixed"
        );
        assert!(!matches("bg !docx", "报告.docx"));
        assert!(!matches("xyz", "报告.docx"));
        assert!(
            matches("报告", "报告.docx"),
            "the name itself still matches"
        );
    }

    #[test]
    fn a_spelled_match_scores_below_the_same_match_of_a_name() {
        let mut matcher = Matcher::default();
        let p = pattern("bg");
        let named = name_score(&p, "bg.docx", &mut matcher, &mut Vec::new()).unwrap();
        let spelled = name_score(&p, "报告.docx", &mut matcher, &mut Vec::new()).unwrap();
        assert!(spelled < named, "{spelled} {named}");
        assert_eq!(spelled, spelled_score(named));
    }

    /// The letters that matched mark the characters they spell.
    #[test]
    fn highlights_mark_the_spelled_characters() {
        let mut matcher = Matcher::default();
        let mut indices = Vec::new();
        let name = "2026季度报告.docx";
        name_indices(
            &pattern("bg"),
            name,
            &mut matcher,
            &mut Vec::new(),
            &mut indices,
        )
        .unwrap();
        indices.sort_unstable();
        indices.dedup();
        let marked: String = indices
            .iter()
            .filter_map(|&i| name.chars().nth(i as usize))
            .collect();
        assert_eq!(marked, "报告");
        indices.clear();
        name_indices(
            &pattern("baogao"),
            name,
            &mut matcher,
            &mut Vec::new(),
            &mut indices,
        )
        .unwrap();
        indices.sort_unstable();
        indices.dedup();
        assert_eq!(indices, [6, 7]);
        indices.clear();
        name_indices(
            &pattern("docx"),
            name,
            &mut matcher,
            &mut Vec::new(),
            &mut indices,
        )
        .unwrap();
        indices.sort_unstable();
        assert_eq!(indices, [9, 10, 11, 12], "a match of the name itself");
    }
}
