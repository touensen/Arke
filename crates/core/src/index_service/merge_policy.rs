// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! When to fold the recorded changes into a new saved index: three conditions, none a fixed
//! number of records (#2009).
//!
//! 1. **Amount**: the changes take 1/16 of what the saved index takes. A larger index takes
//!    more changes between merges, and searching the changes beside the index costs at most
//!    about that much more.
//! 2. **Share of time**: the time since the last merge is at least [`WORK_RATIO`] times what that
//!    merge took, so merging takes at most 1% of the time whatever goes wrong (a merge that can't
//!    place what it is given is tried again later, not in a loop), and a large index, which takes
//!    longer to merge, merges less often.
//! 3. **Idle**: only when nothing else wants the machine (no search lately, resources not
//!    tight), unless the changes reach twice the amount: then it doesn't wait for that.
//!
//! Pure functions, so the rules are tested without a service.

use std::time::Duration;

/// Merging takes at most one part in this many of the time.
pub(super) const WORK_RATIO: u32 = 100;

/// The changes are due for a merge once they take this part of the saved index.
pub(super) const AMOUNT_PART: usize = crate::index::CHANGE_PART;

/// The bytes of the saved index a recorded change is measured against: the amount is the saved
/// index's size over this, 1/16 of it. A change in the delta holds far less (about 50 bytes: an
/// item as the saved index keeps one, and its lookup entries), so the delta stays well below
/// 1/16 of the index in memory, and reading its log back at a start stays as quick as the path
/// records' of 0.14 at the same amount.
pub(super) const RECORD_BYTES: usize = 256;

/// Changes never due below this many records, so a small index (a share of a few hundred files)
/// isn't written again for every few changes.
#[cfg(not(test))]
pub(super) const MERGE_FLOOR: usize = 1024;
#[cfg(test)]
pub(super) const MERGE_FLOOR: usize = 20;

/// What the merge decision looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MergeInput {
    /// Bytes of the saved index (its file, mapped).
    pub index_bytes: usize,
    /// Changes a merge would fold in: the delta's items there and the saved index's items taken
    /// out since it was built.
    pub records: usize,
    /// Time since the last merge ended; `None` if none ran yet.
    pub since_last: Option<Duration>,
    /// What the last merge took.
    pub last_took: Duration,
    /// Nothing else wants the machine now.
    pub idle: bool,
}

/// What to do about the changes recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MergeCall {
    /// Not enough of them.
    Not,
    /// Enough, but waiting: for its share of time to come, or for the machine to be idle.
    Wait,
    /// Merge now.
    Now,
}

/// Records past which the changes are due for a merge, for a saved index of `index_bytes`.
pub(super) const fn records_due(index_bytes: usize) -> usize {
    let part = index_bytes / AMOUNT_PART / RECORD_BYTES;
    if part > MERGE_FLOOR {
        part
    } else {
        MERGE_FLOOR
    }
}

/// Records at once past which a rebuild is cheaper than recording them one by one (a long
/// absence replayed, a huge folder moved in): twice what makes a merge due.
pub(super) const fn burst_limit(index_bytes: usize) -> usize {
    records_due(index_bytes).saturating_mul(2)
}

/// Whether work that took `took` and ended `since` ago may run again without taking more than its
/// share of the time ([`WORK_RATIO`]). Merges go by it, and so do rebuilds for many changes at
/// once ([`super::Shared::burst_limit`]): the changes made during a rebuild arrive at once when it
/// ends, and on a slow disk that alone would start the next one, over and over.
pub(super) fn share_ok(since: Duration, took: Duration) -> bool {
    since >= took.saturating_mul(WORK_RATIO)
}

/// Whether to merge now, wait, or not at all (see the module docs).
pub(super) fn merge_call(input: &MergeInput) -> MergeCall {
    let due = records_due(input.index_bytes);
    if input.records <= due {
        return MergeCall::Not;
    }
    let share_ok = input
        .since_last
        .is_none_or(|since| share_ok(since, input.last_took));
    if !share_ok {
        return MergeCall::Wait;
    }
    if input.idle || input.records > due.saturating_mul(2) {
        MergeCall::Now
    } else {
        MergeCall::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(records: usize) -> MergeInput {
        MergeInput {
            index_bytes: 0,
            records,
            since_last: None,
            last_took: Duration::ZERO,
            idle: true,
        }
    }

    #[test]
    fn the_amount_grows_with_the_index() {
        assert_eq!(records_due(0), MERGE_FLOOR);
        // 350 MB (about 10 million items): 1/16 of it in records.
        let big = 350 << 20;
        assert_eq!(records_due(big), big / AMOUNT_PART / RECORD_BYTES);
        assert!(records_due(big) > records_due(big / 4));
        assert_eq!(burst_limit(big), 2 * records_due(big));
    }

    #[test]
    fn nothing_happens_below_the_amount() {
        assert_eq!(merge_call(&input(MERGE_FLOOR)), MergeCall::Not);
        assert_eq!(merge_call(&input(MERGE_FLOOR + 1)), MergeCall::Now);
    }

    /// Merging takes at most 1% of the time, whatever else holds: #2009's loop of a merge every
    /// few seconds can't happen.
    #[test]
    fn a_merge_waits_for_its_share_of_time() {
        let last_took = Duration::from_secs(5);
        let soon = MergeInput {
            since_last: Some(Duration::from_secs(499)),
            last_took,
            ..input(10 * MERGE_FLOOR)
        };
        assert_eq!(
            merge_call(&soon),
            MergeCall::Wait,
            "even at twice the amount"
        );
        let later = MergeInput {
            since_last: Some(Duration::from_secs(500)),
            ..soon
        };
        assert_eq!(merge_call(&later), MergeCall::Now);
    }

    /// Normally a merge waits for the machine to be idle; at twice the amount it doesn't.
    #[test]
    fn a_merge_waits_for_idle_until_twice_the_amount() {
        let busy = MergeInput {
            idle: false,
            ..input(MERGE_FLOOR + 1)
        };
        assert_eq!(merge_call(&busy), MergeCall::Wait);
        let twice = MergeInput {
            records: 2 * MERGE_FLOOR + 1,
            ..busy
        };
        assert_eq!(merge_call(&twice), MergeCall::Now);
    }
}
