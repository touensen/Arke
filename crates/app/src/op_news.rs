// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a screen reader is told of long file operations.
//!
//! The progress toast changes several times a second, too often to be read out, and a copy that is
//! done says so nowhere but in the list of operations. So a job that takes a while is read out once
//! under way, then at every tenth of its work (short ones not at each), and when it is done. The
//! end of a copy or move from the shelf is read out however short it was (#2203): its items come
//! from several folders, so the count is how one knows that all of them arrived. The line is
//! drawn, invisibly, beside the operation center's button (`explorer/op_view.rs`).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use rust_i18n::t;

use crate::op_center::{Job, JobState};

/// A job shorter than this isn't read out: its files show up in the list by then.
const LONG: Duration = Duration::from_secs(5);
/// Read out again after this much more of the work, in percent...
const STEP: u32 = 10;
/// ...and not sooner than this after the last time.
const GAP: Duration = Duration::from_secs(10);
/// A line older than this is no longer drawn: a pane shown later would have it read out late.
const FRESH: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct OpNews {
    /// The running jobs read out so far, with the step they were at and when.
    told: HashMap<u64, (u32, Instant)>,
    /// The running jobs whose end is read out in any case.
    expected: HashSet<u64>,
    /// How many lines there were; the same text again is a new line.
    turn: usize,
    last: Option<(Instant, String)>,
}

impl OpNews {
    /// From each poll of the jobs: reads out those that got further.
    pub(crate) fn progress(&mut self, jobs: &[Job], now: Instant) {
        self.told
            .retain(|id, _| jobs.iter().any(|job| job.id == *id && job.running()));
        for job in jobs.iter().filter(|job| job.moving()) {
            let step = job.fraction().map_or(0, Job::percent) / STEP;
            let due = match self.told.get(&job.id) {
                None => now.duration_since(job.started) >= LONG,
                Some((told, at)) => step > *told && now.duration_since(*at) >= GAP,
            };
            if due {
                self.told.insert(job.id, (step, now));
                self.say(job, &job.spoken_progress(), now);
            }
        }
    }

    /// The end of job `id` is read out in any case.
    pub(crate) fn expect(&mut self, id: u64) {
        self.expected.insert(id);
    }

    /// `job` ended. Reads out that a long one, or one that is waited for, is done; a failure and a
    /// delete have a toast that is read out, and whoever cancelled knows.
    pub(crate) fn finished(&mut self, job: &Job, now: Instant) {
        let told = self.told.remove(&job.id).is_some() | self.expected.remove(&job.id);
        let JobState::Done { took } = job.state else {
            return;
        };
        if (told || took >= LONG) && job.verb != "op.recycle" {
            self.say(job, &job.detail(), now);
        }
    }

    fn say(&mut self, job: &Job, what: &str, now: Instant) {
        let line = t!(
            "toast.op_detail",
            op = job.title_parts().text(),
            detail = what
        );
        self.turn += 1;
        self.last = Some((now, line.into_owned()));
    }

    /// The line to read out, with its number, while it is news.
    pub(crate) fn line(&self) -> Option<(usize, &str)> {
        self.last
            .as_ref()
            .filter(|(at, _)| at.elapsed() < FRESH)
            .map(|(_, line)| (self.turn, line.as_str()))
    }
}
