// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Whether work over a list is small enough to do at once on the UI thread.
//!
//! Doing it at once saves a frame in which the list is still the old one; doing too much of it
//! holds the frame up. Where the line is depends on the PC, so it isn't a count: each kind of
//! work remembers how long it takes per item here, and is done at once while the whole list fits
//! in [`SHARE`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// What one piece of work may take of a frame. A 144 Hz frame is 7 ms, and drawing needs most
/// of it.
const SHARE: Duration = Duration::from_millis(1);

/// Shorter runs than this say more about the clock and the caches than about the work.
const TELLING: Duration = Duration::from_micros(50);

/// How long one kind of work takes per item on this PC.
pub struct Pace {
    /// Picoseconds, so that work of a few nanoseconds an item is told apart.
    per_item: AtomicU64,
}

impl Pace {
    /// `first_guess` is how many items are taken to fit until the work has run.
    pub const fn new(first_guess: u64) -> Self {
        Self {
            per_item: AtomicU64::new(SHARE.as_nanos() as u64 * 1000 / first_guess),
        }
    }

    /// Whether `items` of them can be done now, on the UI thread.
    pub fn fits(&self, items: usize) -> bool {
        let per_item = self.per_item.load(Ordering::Relaxed);
        (items as u64).saturating_mul(per_item) <= SHARE.as_nanos() as u64 * 1000
    }

    /// Does the work over `items`, on any thread, and learns from how long it took.
    pub fn time<R>(&self, items: usize, work: impl FnOnce() -> R) -> R {
        let start = Instant::now();
        let done = work();
        // A build without optimizations is many times slower: it keeps the first guess, so that
        // tests and development do at once what a release does.
        if !cfg!(debug_assertions) {
            self.learn(items, start.elapsed());
        }
        done
    }

    /// Moves a quarter of the way to what this run took per item: one held up by something else
    /// doesn't send every later one to the background.
    fn learn(&self, items: usize, took: Duration) {
        if items == 0 || took < TELLING {
            return;
        }
        let now = (took.as_nanos() as u64).saturating_mul(1000) / items as u64;
        let known = self.per_item.load(Ordering::Relaxed);
        let next = known - known / 4 + now / 4;
        self.per_item.store(next.max(1), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUESS: u64 = 5_000;

    #[test]
    fn a_list_fits_while_its_items_take_a_share_of_a_frame() {
        let pace = Pace::new(GUESS);
        assert!(pace.fits(0));
        assert!(pace.fits(5_000));
        assert!(!pace.fits(5_001));
        assert!(!pace.fits(usize::MAX));
    }

    #[test]
    fn a_slow_pc_does_less_at_once_and_a_fast_one_more() {
        let slow = Pace::new(GUESS);
        for _ in 0..20 {
            slow.learn(1_000, Duration::from_millis(1));
        }
        assert!(!slow.fits(2_000));
        let fast = Pace::new(GUESS);
        for _ in 0..20 {
            fast.learn(10_000, Duration::from_micros(200));
        }
        assert!(fast.fits(20_000));
    }

    #[test]
    fn one_run_that_was_held_up_changes_little_and_a_short_one_nothing() {
        let pace = Pace::new(GUESS);
        pace.learn(1_000, Duration::from_micros(400));
        assert!(pace.fits(3_900));
        let pace = Pace::new(GUESS);
        pace.learn(1, Duration::from_micros(40));
        assert!(pace.fits(5_000));
    }
}
