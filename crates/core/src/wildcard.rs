// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Explorer-style name wildcards: `*` matches any run of characters (including none), `?`
//! matches exactly one character. Matching is case-insensitive and covers the whole name.
//!
//! A pattern is compiled once per query into a token list, so matching a name allocates
//! nothing. `*.*` matches every name (as in File Explorer, even names without a dot).

/// Whether the text has a wildcard character.
pub fn has_wildcard(text: &str) -> bool {
    text.contains(['*', '?'])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tok {
    /// A literal character, lowercased.
    Lit(char),
    /// `?`.
    One,
    /// `*`.
    Star,
}

/// A compiled name pattern.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wildcard {
    toks: Vec<Tok>,
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Wildcard {
    /// Compiles `pattern`.
    pub fn new(pattern: &str) -> Self {
        let pattern = if pattern == "*.*" { "*" } else { pattern };
        let mut toks: Vec<Tok> = Vec::with_capacity(pattern.len());
        for c in pattern.chars() {
            match c {
                // `**` is the same as `*`.
                '*' if toks.last() == Some(&Tok::Star) => {}
                '*' => toks.push(Tok::Star),
                '?' => toks.push(Tok::One),
                c => toks.push(Tok::Lit(fold(c))),
            }
        }
        Self { toks }
    }

    /// Whether the whole of `name` matches.
    pub fn is_match(&self, name: &str) -> bool {
        let toks = &self.toks;
        let (mut t, mut n) = (0, 0);
        // Last `*` seen: the token after it, and how far into `name` it has swallowed.
        let mut star: Option<(usize, usize)> = None;
        while let Some(c) = name.get(n..).and_then(|rest| rest.chars().next()) {
            let width = match toks.get(t) {
                Some(Tok::Star) => {
                    star = Some((t + 1, n));
                    t += 1;
                    continue;
                }
                Some(Tok::One) => Some(c.len_utf8()),
                Some(Tok::Lit(l)) if *l == fold(c) => Some(c.len_utf8()),
                _ => None,
            };
            if let Some(width) = width {
                t += 1;
                n += width;
            } else if let Some((after, from)) = star {
                // Let the last `*` swallow one more character and try again.
                let skip = name
                    .get(from..)
                    .and_then(|rest| rest.chars().next())
                    .map_or(1, char::len_utf8);
                star = Some((after, from + skip));
                t = after;
                n = from + skip;
            } else {
                return false;
            }
        }
        toks.get(t..)
            .is_some_and(|rest| rest.iter().all(|k| *k == Tok::Star))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, name: &str) -> bool {
        Wildcard::new(pattern).is_match(name)
    }

    #[test]
    fn star_dot_star_matches_everything() {
        assert!(m("*.*", "a.txt"));
        assert!(m("*.*", "README"));
        assert!(m("*.*", ".gitignore"));
        assert!(m("*", ""));
    }

    #[test]
    fn extension_and_prefix_patterns() {
        assert!(m("*.png", "Photo.PNG"));
        assert!(!m("*.png", "photo.png.bak"));
        assert!(!m("*.png", "png"));
        assert!(m("report*", "Report_2026.docx"));
        assert!(!m("report*", "my report"));
    }

    #[test]
    fn middle_star_and_question_mark() {
        assert!(m("a*b", "ab"));
        assert!(m("a*b", "axxbxb"));
        assert!(!m("a*b", "axxbx"));
        assert!(m("a?c", "abc"));
        assert!(!m("a?c", "ac"));
        assert!(!m("a?c", "abbc"));
        assert!(m("??.txt", "報告.txt"));
        assert!(m("*報告*", "2026報告.docx"));
        assert!(m("a**b", "a-b"));
        assert!(m("*a*a*", "banana"));
        assert!(!m("*a*a*c", "banana"));
    }

    #[test]
    fn detects_wildcards() {
        assert!(has_wildcard("a?") && has_wildcard("*") && !has_wildcard("abc"));
    }
}
