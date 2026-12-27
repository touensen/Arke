// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A walk's pace (#1992): each listing thread times its listings, and once the disk answers more
//! than twice as slowly as it did at its quickest (something else is using it), it waits as long
//! as the listing took before the next one, so the walk takes at most half of what the disk can
//! give while it is busy, and all of it while it is not. Measured against the disk's own times,
//! no fixed thresholds, nothing to set; the walk's threads also run at background I/O priority
//! (`thread_init`).

use std::time::Duration;

/// Times a listing takes are averaged over about this many of the last ones.
const SMOOTHING: u32 = 8;
/// The quickest average moves toward the current one by this part of the difference per
/// listing, so a disk that is slower for good (another kind of folder further down) isn't held
/// back forever.
const DRIFT: u32 = 1024;
/// A disk answering this many times slower than at its quickest is busy.
const BUSY_FACTOR: u32 = 2;

/// One listing thread's pace.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Pace {
    /// The recent average time a listing takes.
    average: Option<Duration>,
    /// The quickest that average was.
    quickest: Option<Duration>,
}

impl Pace {
    /// After a listing that took `took`: how long to wait before the next one.
    pub(super) fn after(&mut self, took: Duration) -> Duration {
        let average = self.average.map_or(took, |avg| {
            avg.saturating_sub(avg / SMOOTHING) + took / SMOOTHING
        });
        self.average = Some(average);
        let quickest = match self.quickest {
            None => average,
            Some(q) if average < q => average,
            Some(q) => q + average.saturating_sub(q) / DRIFT,
        };
        self.quickest = Some(quickest);
        if average > quickest.saturating_mul(BUSY_FACTOR) {
            took
        } else {
            Duration::ZERO
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_disk_at_its_usual_pace_is_not_held_back() {
        let mut pace = Pace::default();
        for _ in 0..1000 {
            assert_eq!(pace.after(2 * MS), Duration::ZERO);
        }
    }

    /// Once listings take far longer than they did, each waits as long as it took; when the disk
    /// is quick again, they don't.
    #[test]
    fn a_busy_disk_gets_half_of_the_walk() {
        let mut pace = Pace::default();
        for _ in 0..100 {
            pace.after(MS);
        }
        let waits: Vec<Duration> = (0..50).map(|_| pace.after(5 * MS)).collect();
        assert_eq!(waits[0], Duration::ZERO, "one slow listing isn't busy");
        assert_eq!(*waits.last().unwrap(), 5 * MS);
        for _ in 0..100 {
            pace.after(MS);
        }
        assert_eq!(pace.after(MS), Duration::ZERO);
    }
}
