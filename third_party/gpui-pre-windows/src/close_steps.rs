//! Arke: closing a window as named steps (#1409).
//!
//! A window's `WM_DESTROY` lets go of what ties it to the rest of the system (its drop target, the
//! app's close handlers, accessibility, Direct Manipulation, the renderer's composition and swap
//! chains), and the task that destroys it lets go of the rest. Each step is marked on the UI
//! thread as its own work (`ui_activity.rs`), so when one never returns the stall log says which
//! ("UI thread still busy after 3000 ms: window close: renderer"). Before, the whole of it was one
//! task, or a part of `WM_DESTROY` that a nested message had marked idle, and the log couldn't
//! tell where a close that froze Arke had stopped. The steps are timed too, for one line in the
//! log as a window's own steps end.
//!
//! Marks don't nest: a step that dispatches messages (the app's close handlers can) is idle from
//! the first one on, like any other work.

use std::time::{Duration, Instant};

/// What every step's name starts with, left out of [`CloseSteps::summary`].
const PREFIX: &str = "window close: ";

/// The steps of one window's close run so far, with how long each took.
#[derive(Default)]
pub(crate) struct CloseSteps {
    steps: Vec<(&'static str, Duration)>,
}

impl CloseSteps {
    /// Runs `step`, marked on the UI thread as `name` (one of the `CLOSE_` names in
    /// `ui_activity.rs`) until it returns, and notes how long it took.
    pub(crate) fn run<T>(&mut self, name: &'static &'static str, step: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let result = {
            let _busy = crate::ui_activity::event(name);
            step()
        };
        self.steps.push((*name, started.elapsed()));
        result
    }

    /// The steps for the log, in the order they ran: "1.2 ms: drop target 0.1 ms, renderer
    /// 1.1 ms".
    pub(crate) fn summary(&self) -> String {
        let total: Duration = self.steps.iter().map(|&(_, took)| took).sum();
        let steps = self
            .steps
            .iter()
            .map(|&(name, took)| {
                format!(
                    "{} {}",
                    name.strip_prefix(PREFIX).unwrap_or(name),
                    millis(took)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{}: {steps}", millis(total))
    }
}

fn millis(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_activity::{CLOSE_DIRECT_MANIPULATION, CLOSE_RENDERER, UiWork, ui_activity};

    /// The UI thread's mark, read again while it is being changed.
    fn current_work() -> Option<UiWork> {
        loop {
            if let Some(activity) = ui_activity() {
                return activity.work;
            }
        }
    }

    #[test]
    fn each_step_is_the_ui_threads_work_while_it_runs() {
        let mut steps = CloseSteps::default();
        let during = steps.run(&CLOSE_DIRECT_MANIPULATION, current_work);
        assert_eq!(during, Some(UiWork::Event(CLOSE_DIRECT_MANIPULATION)));
        let answer = steps.run(&CLOSE_RENDERER, || {
            assert_eq!(current_work(), Some(UiWork::Event(CLOSE_RENDERER)));
            42
        });
        assert_eq!(answer, 42, "a step's result comes back");
        assert_eq!(current_work(), None, "idle once the step returned");
        let names: Vec<&str> = steps.steps.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, [CLOSE_DIRECT_MANIPULATION, CLOSE_RENDERER]);
    }

    #[test]
    fn the_summary_lists_the_steps_in_order_with_the_total() {
        let steps = CloseSteps {
            steps: vec![
                ("window close: drop target", Duration::from_micros(100)),
                ("window close: renderer", Duration::from_micros(1_230)),
            ],
        };
        assert_eq!(
            steps.summary(),
            "1.3 ms: drop target 0.1 ms, renderer 1.2 ms"
        );
    }
}
