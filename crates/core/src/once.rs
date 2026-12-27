// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Things the log says once per run: the first time of each case, so a line that could repeat
//! doesn't push older history out of the capped `arke.log`.

use parking_lot::Mutex;

/// The most cases one [`Seen`] remembers. Past it every new case counts as seen, so a source of
/// ever-new keys can't grow the set or fill the log.
const MAX_CASES: usize = 64;

/// The cases already logged in this run. Keep one in a `static` per kind of line.
pub struct Seen(Mutex<Vec<String>>);

impl Seen {
    /// No case seen yet.
    pub const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// Whether `case` comes up for the first time: true once per case, false after that (and for
    /// every new case once [`MAX_CASES`] are known).
    pub fn first(&self, case: &str) -> bool {
        let mut seen = self.0.lock();
        if seen.len() >= MAX_CASES || seen.iter().any(|known| known == case) {
            return false;
        }
        seen.push(case.to_owned());
        true
    }
}

impl Seen {
    /// Whether `case` was marked by [`Self::first`] before (without marking it).
    pub fn has(&self, case: &str) -> bool {
        self.0.lock().iter().any(|known| known == case)
    }
}

impl Default for Seen {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_case_is_first_once() {
        let seen = Seen::new();
        assert!(seen.first("UTF-16 LE"));
        assert!(!seen.first("UTF-16 LE"));
        assert!(seen.first("ANSI"));
        assert!(!seen.first("ANSI"));
        assert!(!seen.first("UTF-16 LE"));
    }

    #[test]
    fn a_flood_of_new_cases_stops_at_the_limit() {
        let seen = Seen::new();
        let firsts = (0..MAX_CASES * 2)
            .filter(|n| seen.first(&n.to_string()))
            .count();
        assert_eq!(firsts, MAX_CASES);
        assert!(!seen.first("another"));
    }
}
