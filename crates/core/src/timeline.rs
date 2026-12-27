// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Back and forward across tabs, in the order things happened.
//!
//! Each pane keeps its own folder history (`history.rs`). The timeline records the order of the
//! steps over all of them: a navigation in a pane, or a switch from one pane (tab or split side)
//! to another. Back undoes the latest step: inside the current pane first; past its first folder,
//! the switch that brought you there, which returns to the pane you came from as you left it.
//!
//! `P` identifies a pane. Steps whose pane has since closed are for the caller to skip.

/// One step on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step<P> {
    /// A navigation in this pane that its history recorded.
    Nav(P),
    /// The active pane changed.
    Switch {
        /// Pane that was active.
        from: P,
        /// Pane that became active.
        to: P,
    },
}

/// Steps kept: older ones fall off, like the per-pane history.
const MAX_STEPS: usize = 512;

/// Steps in order, and how many of them are currently done (the rest can be redone with
/// forward).
#[derive(Debug)]
pub struct Timeline<P> {
    steps: Vec<Step<P>>,
    done: usize,
}

impl<P> Default for Timeline<P> {
    fn default() -> Self {
        Self {
            steps: Vec::new(),
            done: 0,
        }
    }
}

impl<P: Copy + Eq> Timeline<P> {
    /// A navigation the pane's history recorded. Drops the steps that could have been redone.
    pub fn record_nav(&mut self, pane: P) {
        self.push(Step::Nav(pane));
    }

    /// The active pane changed from `from` to `to`.
    pub fn record_switch(&mut self, from: P, to: P) {
        if from != to {
            self.push(Step::Switch { from, to });
        }
    }

    fn push(&mut self, step: Step<P>) {
        self.steps.truncate(self.done);
        self.steps.push(step);
        if self.steps.len() > MAX_STEPS {
            self.steps.remove(0);
        }
        self.done = self.steps.len();
    }

    /// Panes that arrive with a history of their own (a closed tab reopened, a tab from another
    /// window), each as (pane, navigations back, navigations forward): back undoes the last
    /// pane's first, forward redoes the last pane's first.
    pub fn restore(&mut self, panes: &[(P, usize, usize)]) {
        if panes.iter().all(|&(_, back, forward)| back + forward == 0) {
            return;
        }
        self.steps.truncate(self.done);
        for &(pane, back, _) in panes {
            self.steps
                .extend(std::iter::repeat_n(Step::Nav(pane), back));
        }
        self.done = self.steps.len();
        for &(pane, _, forward) in panes.iter().rev() {
            self.steps
                .extend(std::iter::repeat_n(Step::Nav(pane), forward));
        }
        let over = self.steps.len().saturating_sub(MAX_STEPS);
        self.steps.drain(..over);
        self.done = self.done.saturating_sub(over);
    }

    /// The step back undoes, which is then no longer done.
    pub fn back(&mut self) -> Option<Step<P>> {
        let ix = self.done.checked_sub(1)?;
        self.done = ix;
        self.steps.get(ix).copied()
    }

    /// The step forward redoes, which is then done again.
    pub fn forward(&mut self) -> Option<Step<P>> {
        let step = self.steps.get(self.done).copied()?;
        self.done += 1;
        Some(step)
    }

    /// Steps back would undo, latest first.
    pub fn behind(&self) -> impl Iterator<Item = &Step<P>> {
        self.steps[..self.done].iter().rev()
    }

    /// Steps forward would redo, next first.
    pub fn ahead(&self) -> impl Iterator<Item = &Step<P>> {
        self.steps[self.done..].iter()
    }

    /// `pane` went `count` folders back (or forward) in one jump instead of one at a time: its
    /// `count` nearest navigations are undone (or redone) in one go, wherever they sit among
    /// the other steps.
    pub fn shift(&mut self, pane: P, count: usize, back: bool) {
        if back {
            let ixs: Vec<usize> = (0..self.done)
                .rev()
                .filter(|&i| self.steps[i] == Step::Nav(pane))
                .take(count)
                .collect();
            // `ixs` runs from the latest down, so removing in that order keeps the rest valid.
            for &ix in &ixs {
                self.steps.remove(ix);
            }
            self.done -= ixs.len();
            // The undone steps wait right after the ones still done, for forward to redo.
            for _ in &ixs {
                self.steps.insert(self.done, Step::Nav(pane));
            }
        } else {
            let ixs: Vec<usize> = (self.done..self.steps.len())
                .filter(|&i| self.steps[i] == Step::Nav(pane))
                .take(count)
                .collect();
            for &ix in ixs.iter().rev() {
                self.steps.remove(ix);
            }
            for _ in &ixs {
                self.steps.insert(self.done, Step::Nav(pane));
            }
            self.done += ixs.len();
        }
    }

    /// Forgets every step that involves `pane` (closed). A switch to or from it can't be undone
    /// anymore.
    pub fn forget(&mut self, pane: P) {
        let involves = |s: &Step<P>| match *s {
            Step::Nav(p) => p == pane,
            Step::Switch { from, to } => from == pane || to == pane,
        };
        let removed_done = self.steps[..self.done]
            .iter()
            .filter(|s| involves(s))
            .count();
        self.steps.retain(|s| !involves(s));
        self.done -= removed_done;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_undoes_the_latest_step_and_forward_redoes_it() {
        let mut t = Timeline::default();
        t.record_nav('a');
        t.record_switch('a', 'b');
        t.record_nav('b');
        assert_eq!(t.back(), Some(Step::Nav('b')));
        assert_eq!(t.back(), Some(Step::Switch { from: 'a', to: 'b' }));
        assert_eq!(t.back(), Some(Step::Nav('a')));
        assert_eq!(t.back(), None);
        assert_eq!(t.forward(), Some(Step::Nav('a')));
        assert_eq!(t.forward(), Some(Step::Switch { from: 'a', to: 'b' }));
        assert_eq!(t.forward(), Some(Step::Nav('b')));
        assert_eq!(t.forward(), None);
    }

    #[test]
    fn a_new_step_after_going_back_drops_what_could_be_redone() {
        let mut t = Timeline::default();
        t.record_nav('a');
        t.record_switch('a', 'b');
        t.back();
        t.record_nav('a');
        assert_eq!(t.ahead().count(), 0);
        assert_eq!(
            t.behind().copied().collect::<Vec<_>>(),
            [Step::Nav('a'), Step::Nav('a')]
        );
    }

    #[test]
    fn switching_to_the_same_pane_is_no_step() {
        let mut t = Timeline::default();
        t.record_switch('a', 'a');
        assert_eq!(t.back(), None);
    }

    #[test]
    fn a_closed_pane_is_forgotten_with_its_switches() {
        let mut t = Timeline::default();
        t.record_nav('a');
        t.record_switch('a', 'b');
        t.record_nav('b');
        t.record_switch('b', 'a');
        t.record_nav('a');
        t.back();
        t.forget('b');
        assert_eq!(t.behind().copied().collect::<Vec<_>>(), [Step::Nav('a')]);
        assert_eq!(t.ahead().copied().collect::<Vec<_>>(), [Step::Nav('a')]);
    }

    #[test]
    fn shift_moves_a_panes_steps_over_the_others() {
        let mut t = Timeline::default();
        t.record_nav('a');
        t.record_nav('b');
        t.record_nav('a');
        t.record_nav('a');
        // 'a' jumps back two folders: its two latest steps are undone, b's stays done.
        t.shift('a', 2, true);
        assert_eq!(
            t.behind().copied().collect::<Vec<_>>(),
            [Step::Nav('b'), Step::Nav('a')]
        );
        assert_eq!(t.ahead().count(), 2);
        // And forward over both again.
        t.shift('a', 2, false);
        assert_eq!(t.ahead().count(), 0);
        assert_eq!(t.behind().count(), 4);
    }

    #[test]
    fn restored_histories_step_back_and_forward() {
        let mut t = Timeline::default();
        t.record_switch('a', 'b');
        t.restore(&[('c', 1, 1), ('b', 2, 1)]);
        assert_eq!(
            t.behind().copied().collect::<Vec<_>>(),
            [
                Step::Nav('b'),
                Step::Nav('b'),
                Step::Nav('c'),
                Step::Switch { from: 'a', to: 'b' }
            ]
        );
        assert_eq!(
            t.ahead().copied().collect::<Vec<_>>(),
            [Step::Nav('b'), Step::Nav('c')]
        );
        // Nothing to add leaves what forward could redo.
        t.restore(&[('d', 0, 0)]);
        assert_eq!(t.ahead().count(), 2);
    }

    #[test]
    fn old_steps_fall_off() {
        let mut t = Timeline::default();
        for _ in 0..MAX_STEPS + 10 {
            t.record_nav(1);
        }
        assert_eq!(t.behind().count(), MAX_STEPS);
    }
}
