// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The log's view of the system resources Arke holds (handles, GDI and USER objects, threads): a
//! line whenever one of them has doubled since the last line, so a leak shows in an ordinary
//! user's log as a few lines a long way apart, however slowly it grows.
//!
//! No timer: [`check`] is called where Arke already looks at its own state (when a stall of the UI
//! thread is logged, when a problem report is prepared, when an index merge reports its memory).
//! "Twice" is a ratio, not a number of handles: a process that has 80 handles at start is held to
//! the same rule as one that has 8,000.

use crate::platform::types::ResourceCounts;
use parking_lot::Mutex;

/// Whether `new` is at least twice `old`; a count that is unknown or was zero never is.
fn doubled(old: Option<u32>, new: Option<u32>) -> bool {
    matches!((old, new), (Some(old), Some(new)) if old > 0 && new >= old.saturating_mul(2))
}

/// The resource counts as one line of text: `412 handles, 95 GDI objects, 40 USER objects, 55
/// threads`, leaving out what isn't known.
pub(crate) fn describe(counts: &ResourceCounts) -> String {
    let parts = [
        (counts.handles, "handles"),
        (counts.gdi, "GDI objects"),
        (counts.user, "USER objects"),
        (counts.threads, "threads"),
    ];
    parts
        .iter()
        .filter_map(|&(count, name)| count.map(|count| format!("{count} {name}")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Remembers the counts a line was last logged at and says when the next one is due.
#[derive(Debug, Default)]
pub(crate) struct Growth {
    logged: Option<ResourceCounts>,
}

impl Growth {
    /// Takes in a reading. The first one is only remembered. After that, the line to log when
    /// any count is twice what it was at the last line (the reading then becomes the new
    /// reference for all of them), else `None`.
    pub(crate) fn observe(&mut self, now: ResourceCounts) -> Option<String> {
        let Some(then) = self.logged else {
            self.logged = Some(now);
            return None;
        };
        let grew: Vec<&str> = [
            (then.handles, now.handles, "handles"),
            (then.gdi, now.gdi, "GDI objects"),
            (then.user, now.user, "USER objects"),
            (then.threads, now.threads, "threads"),
        ]
        .into_iter()
        .filter(|&(old, new, _)| doubled(old, new))
        .map(|(_, _, name)| name)
        .collect();
        if grew.is_empty() {
            return None;
        }
        self.logged = Some(now);
        Some(format!(
            "Process resources doubled ({}): {} (at the last line: {})",
            grew.join(", "),
            describe(&now),
            describe(&then)
        ))
    }
}

/// Reads the counts now, logs a line when one has doubled since the last line, and returns them.
/// Any thread; the thread count lists the system's threads, so a few milliseconds: not for a path
/// the user waits on.
pub(crate) fn check() -> ResourceCounts {
    let counts = crate::platform::sys::resource_counts();
    let line = LOGGED_GROWTH.lock().observe(counts);
    if let Some(line) = line {
        log::warn!("{line}");
    }
    counts
}

/// The one [`Growth`] every call of [`check`] shares, so two callers don't log the same growth
/// twice.
static LOGGED_GROWTH: Mutex<Growth> = Mutex::new(Growth { logged: None });

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(handles: u32, gdi: u32, user: u32, threads: u32) -> ResourceCounts {
        ResourceCounts {
            handles: Some(handles),
            gdi: Some(gdi),
            user: Some(user),
            threads: Some(threads),
        }
    }

    #[test]
    fn the_first_reading_is_only_remembered() {
        let mut growth = Growth::default();
        assert_eq!(growth.observe(counts(400, 90, 40, 50)), None);
    }

    #[test]
    fn a_line_comes_when_a_count_is_twice_the_last_logged() {
        let mut growth = Growth::default();
        let _ = growth.observe(counts(400, 90, 40, 50));
        assert_eq!(
            growth.observe(counts(799, 150, 79, 99)),
            None,
            "all under twice"
        );
        let line = growth.observe(counts(800, 150, 79, 99)).unwrap();
        assert_eq!(
            line,
            "Process resources doubled (handles): 800 handles, 150 GDI objects, 79 USER objects, \
             99 threads (at the last line: 400 handles, 90 GDI objects, 40 USER objects, \
             50 threads)"
        );
    }

    #[test]
    fn each_line_is_the_new_reference_and_creeping_growth_is_caught_by_ratio() {
        let mut growth = Growth::default();
        let _ = growth.observe(counts(100, 10, 10, 10));
        // Slow growth never logs while it stays under twice the reference...
        for handles in [120, 150, 199] {
            assert_eq!(growth.observe(counts(handles, 10, 10, 10)), None);
        }
        // ...and the next line needs twice the count of the line before it, not of the start.
        assert!(growth.observe(counts(200, 10, 10, 10)).is_some());
        assert_eq!(growth.observe(counts(399, 10, 10, 10)), None);
        assert!(growth.observe(counts(400, 10, 10, 10)).is_some());
    }

    #[test]
    fn several_counts_doubling_are_all_named() {
        let mut growth = Growth::default();
        let _ = growth.observe(counts(100, 100, 100, 100));
        let line = growth.observe(counts(250, 100, 300, 100)).unwrap();
        assert!(line.starts_with("Process resources doubled (handles, USER objects):"));
    }

    #[test]
    fn counts_the_system_does_not_give_never_double() {
        let mut growth = Growth::default();
        let linux = |handles, threads| ResourceCounts {
            handles: Some(handles),
            gdi: None,
            user: None,
            threads: Some(threads),
        };
        let _ = growth.observe(linux(20, 5));
        assert_eq!(growth.observe(linux(30, 9)), None);
        let line = growth.observe(linux(40, 9)).unwrap();
        assert_eq!(
            line,
            "Process resources doubled (handles): 40 handles, 9 threads (at the last line: 20 \
             handles, 5 threads)"
        );
        // A count that was zero is no reference.
        let mut growth = Growth::default();
        let _ = growth.observe(counts(10, 0, 10, 10));
        assert_eq!(growth.observe(counts(10, 500, 10, 10)), None);
    }
}
