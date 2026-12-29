// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How tall each part of a long preview is, so that only the parts on screen are laid out: the
//! lines of a text file (`text.rs`) and the blocks of a Markdown file (`markdown.rs`).
//!
//! A part's height is estimated until it has been laid out, and then remembered. The first part on
//! screen and the scroll range follow from the heights. When a part above the first one on screen
//! turns out taller or shorter than estimated, the next frame scrolls by the difference, so what
//! is on screen stays put.
//!
//! Heights are whole numbers of a unit the caller picks (a text's rows, a fraction of a pixel).

use std::collections::HashMap;
use std::ops::Range;

use gpui::{AnyElement, Bounds, Pixels, ScrollHandle, canvas, div, point, prelude::*};

/// Parts per run whose heights are summed up.
const RUN: usize = 256;
/// Parts whose laid-out height is remembered; past that the ones far away are forgotten.
const MEASURED_MAX: usize = 1 << 16;
/// How far from the first part on screen remembered heights survive [`MEASURED_MAX`].
const MEASURED_KEEP: usize = 4096;

/// The estimated height of a part, which must stay the same until [`Heights::restart`].
pub(super) type Estimate<'a> = &'a dyn Fn(usize) -> u32;

/// The heights of a view's parts, in units.
#[derive(Default)]
pub(super) struct Heights {
    count: usize,
    /// Heights of the parts laid out so far, where they differ from the estimate
    measured: HashMap<usize, u32>,
    /// Heights of each run of [`RUN`] parts: estimates, corrected by `measured`
    runs: Vec<u64>,
    /// All of `runs` together
    total: u64,
    /// What `total` was for the last frame
    planned: u64,
    /// First part on screen at the last frame
    anchor: usize,
    /// Units to scroll by at the next frame, so the first part on screen stays where it is
    shift: i64,
}

/// The parts a frame lays out.
pub(super) struct Plan {
    /// First part laid out (above the screen)
    pub(super) start: usize,
    /// First part on screen and the unit it starts at
    pub(super) anchor: usize,
    pub(super) anchor_y: u64,
    /// After the last part laid out
    pub(super) end: usize,
    /// Units of all parts
    pub(super) total: u64,
}

impl Heights {
    /// The height the model has for part `ix`.
    pub(super) fn of(&self, ix: usize, est: Estimate) -> u32 {
        self.measured.get(&ix).copied().unwrap_or_else(|| est(ix))
    }

    /// The unit part `ix` starts at.
    fn top_of(&self, ix: usize, est: Estimate) -> u64 {
        let run = ix / RUN;
        let before: u64 = self.runs.iter().take(run).sum();
        before
            + (run * RUN..ix)
                .map(|j| u64::from(self.of(j, est)))
                .sum::<u64>()
    }

    /// The unit the first part on screen starts at.
    pub(super) fn anchor_top(&self, est: Estimate) -> u64 {
        self.top_of(self.anchor, est)
    }

    /// Starts over with `count` parts of new estimates, forgetting what was laid out. The first
    /// part on screen, which started at `was` ([`Self::anchor_top`]), stays where it is. `same` is
    /// the estimate when it is one for all parts, which then aren't gone through.
    pub(super) fn restart(
        &mut self,
        count: usize,
        was: Option<u64>,
        same: Option<u32>,
        est: Estimate,
    ) {
        self.count = count;
        self.measured.clear();
        self.runs = (0..count.div_ceil(RUN))
            .map(|run| {
                let parts = run * RUN..((run + 1) * RUN).min(count);
                match same {
                    Some(height) => parts.len() as u64 * u64::from(height),
                    None => parts.map(|ix| u64::from(est(ix))).sum(),
                }
            })
            .collect();
        self.total = self.runs.iter().sum();
        self.anchor = self.anchor.min(count.saturating_sub(1));
        if let Some(was) = was {
            self.shift += between(was, self.anchor_top(est));
        }
    }

    /// Forgets the heights of parts far from the screen once too many are remembered.
    pub(super) fn forget_far(&mut self, est: Estimate) {
        if self.measured.len() <= MEASURED_MAX {
            return;
        }
        let anchor = self.anchor;
        let far: Vec<(usize, u32)> = self
            .measured
            .iter()
            .filter(|&(&ix, _)| ix.abs_diff(anchor) > MEASURED_KEEP)
            .map(|(&ix, &height)| (ix, height))
            .collect();
        for (ix, height) in far {
            self.measured.remove(&ix);
            self.adjust(ix, i64::from(est(ix)) - i64::from(height));
        }
    }

    /// Part `ix` is `delta` units taller than the model had.
    fn adjust(&mut self, ix: usize, delta: i64) {
        if let Some(run) = self.runs.get_mut(ix / RUN) {
            *run = run.saturating_add_signed(delta);
            self.total = self.total.saturating_add_signed(delta);
        }
        if ix < self.anchor {
            self.shift += delta;
        }
    }

    /// Part `ix` was laid out `height` units tall; `est` is its estimate. Returns whether all
    /// parts together are shorter by now than the last [`Self::plan`] had them.
    pub(super) fn record(&mut self, ix: usize, height: u32, est: u32) -> bool {
        let old = self.measured.get(&ix).copied().unwrap_or(est);
        if ix < self.count && old != height {
            if height == est {
                self.measured.remove(&ix);
            } else {
                self.measured.insert(ix, height);
            }
            self.adjust(ix, i64::from(height) - i64::from(old));
        }
        self.total < self.planned
    }

    /// How far `scroll` is scrolled down, moved first by what the parts above the screen turned
    /// out to differ. A unit is `unit` tall.
    pub(super) fn scrolled(&mut self, scroll: &ScrollHandle, unit: Pixels) -> Pixels {
        let top = -scroll.offset().y;
        let shift = std::mem::take(&mut self.shift);
        if shift == 0 {
            return top;
        }
        let top = (top + unit * shift as f32).max(Pixels::ZERO);
        scroll.set_offset(point(scroll.offset().x, -top));
        top
    }

    /// The parts to lay out for a view whose top is at unit `at`, `view` tall, and `over` more on
    /// both sides, so a part scrolled into view is laid out already.
    pub(super) fn plan(&mut self, at: u64, view: u64, over: u64, est: Estimate) -> Plan {
        let count = self.count;
        let total = self.total;
        self.planned = total;
        // The part holding unit `at`: whole runs first, then part by part.
        let mut y = 0;
        let mut anchor = 0;
        for (run, &height) in self.runs.iter().enumerate() {
            if y + height > at {
                anchor = run * RUN;
                break;
            }
            y += height;
            anchor = ((run + 1) * RUN).min(count);
        }
        while anchor + 1 < count {
            let height = u64::from(self.of(anchor, est));
            if y + height > at {
                break;
            }
            y += height;
            anchor += 1;
        }
        if anchor >= count {
            anchor = count.saturating_sub(1);
            y = self.top_of(anchor, est);
        }
        self.anchor = anchor;
        let need = at.saturating_sub(y) + view + over;
        let mut end = anchor;
        let mut below = 0;
        while end < count && below < need {
            below += u64::from(self.of(end, est));
            end += 1;
        }
        let mut start = anchor;
        let mut above = 0;
        while start > 0 && above < over {
            start -= 1;
            above += u64::from(self.of(start, est));
        }
        Plan {
            start,
            anchor,
            anchor_y: y,
            end,
            total,
        }
    }
}

/// From `from` to `to`, negative going up.
fn between(from: u64, to: u64) -> i64 {
    i64::try_from(i128::from(to) - i128::from(from)).unwrap_or(0)
}

/// The parts of `plan`, drawn by `parts`, in room as tall as all of them. Those from the first on
/// screen down are placed from where it starts, the ones above it stacked up from there, so
/// neither moves it when it turns out taller or shorter than estimated.
pub(super) fn placed(
    plan: &Plan,
    unit: Pixels,
    parts: impl Fn(Range<usize>) -> Vec<AnyElement>,
) -> gpui::Div {
    let total = unit * plan.total as f32;
    let top = unit * plan.anchor_y as f32;
    let stack = || div().absolute().left_0().right_0().flex().flex_col();
    div()
        .relative()
        .w_full()
        .h(total)
        .child(
            stack()
                .bottom(total - top)
                .children(parts(plan.start..plan.anchor)),
        )
        .child(stack().top(top).children(parts(plan.anchor..plan.end)))
}

/// The first or the last part a frame laid out, which tells whether the screen is full.
pub(super) struct Edge {
    scroll: ScrollHandle,
    /// It is the first, and there are parts above it.
    above: bool,
    /// It is the last, and there are parts below it.
    below: bool,
    /// It is the last of all.
    end: bool,
}

impl Edge {
    /// Part `ix` of the `count` there are, laid out by `plan`; `None` for one in the middle.
    pub(super) fn of(ix: usize, plan: &Plan, count: usize, scroll: &ScrollHandle) -> Option<Self> {
        let above = ix == plan.start && ix > 0;
        let last = ix + 1 == plan.end;
        (above || last).then(|| Self {
            scroll: scroll.clone(),
            above,
            below: last && ix + 1 < count,
            end: last && ix + 1 == count,
        })
    }

    /// Whether the screen has room left that another frame fills: the part is at `at`, and all
    /// parts together are `shorter` than its frame took them for.
    fn leaves_room(&self, at: Bounds<Pixels>, shorter: bool) -> bool {
        let screen = self.scroll.bounds();
        (self.above && at.top() > screen.top())
            || ((self.below || self.end && shorter) && at.bottom() < screen.bottom())
    }
}

/// An empty box over the part it is in (which must be `relative`) that tells `record` how tall
/// the part was laid out ([`Heights::record`]). When parts turn out so much shorter than estimated
/// that the screen isn't full, another frame follows, which knows better.
pub(super) fn height_probe(
    edge: Option<Edge>,
    record: impl FnOnce(Pixels) -> bool + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let shorter = record(bounds.size.height);
            if edge.is_some_and(|edge| edge.leaves_room(bounds, shorter)) {
                window.request_animation_frame();
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A part above the screen laid out taller than estimated scrolls the next frame by the
    /// difference, so the screen doesn't move; one below changes nothing above it.
    #[test]
    fn heights_learned_above_the_screen_keep_it_still() {
        let est = |_: usize| 1;
        let mut heights = Heights::default();
        heights.restart(1000, None, None, &est);
        let plan = heights.plan(500, 30, 4, &est);
        assert_eq!((plan.anchor, plan.anchor_y, plan.total), (500, 500, 1000));
        assert_eq!((plan.start, plan.end), (496, 534));
        heights.record(498, 3, 1);
        assert_eq!(heights.shift, 2);
        assert_eq!(heights.top_of(500, &est), 502);
        heights.record(510, 2, 1);
        assert_eq!(heights.shift, 2);
        // Back to its estimate.
        heights.record(498, 1, 1);
        assert_eq!(heights.shift, 0);
        assert_eq!(heights.top_of(500, &est), 500);
    }

    /// Recording says when the parts are shorter than the frame took them for, until the next
    /// frame, which has it right.
    #[test]
    fn heights_shorter_than_the_frame_had_are_told() {
        let est = |_: usize| 3;
        let mut heights = Heights::default();
        heights.restart(1000, None, Some(3), &est);
        assert_eq!(heights.plan(0, 30, 4, &est).total, 3000);
        assert!(!heights.record(0, 3, 3));
        assert!(!heights.record(1, 5, 3), "taller");
        assert!(!heights.record(2, 1, 3), "as tall as before again");
        assert!(heights.record(3, 1, 3));
        assert!(heights.record(4, 3, 3), "still");
        assert_eq!(heights.plan(0, 30, 4, &est).total, 2998);
        assert!(!heights.record(3, 1, 3));
    }

    /// New estimates keep the first part on screen first. Scrolled past the end, the last part is
    /// the one shown.
    #[test]
    fn starting_over_keeps_the_first_part_on_screen() {
        let mut heights = Heights::default();
        heights.restart(100, None, Some(1), &|_| 1);
        assert_eq!(heights.plan(40, 10, 4, &|_| 1).anchor, 40);
        let was = heights.anchor_top(&|_| 1);
        heights.restart(100, Some(was), None, &|_| 2);
        assert_eq!(heights.shift, 40, "part 40 now starts at unit 80");
        let plan = heights.plan(10_000, 10, 4, &|_| 2);
        assert_eq!((plan.anchor, plan.end, plan.total), (99, 100, 200));
    }

    /// No parts at all: nothing to lay out, and nothing to record.
    #[test]
    fn an_empty_view_has_nothing_to_lay_out() {
        let mut heights = Heights::default();
        heights.restart(0, None, None, &|_| 1);
        heights.record(0, 5, 1);
        let plan = heights.plan(0, 10, 4, &|_| 1);
        assert_eq!((plan.start, plan.end, plan.total), (0, 0, 0));
    }
}
