//! The stall log: a line in Arke's log whenever the UI thread is busy for more than half a second
//! at once, saying with what (a window message, a key press, a foreground task by where it was
//! spawned) and for how long. Arke promises a UI that never freezes; a report's log then shows
//! where it did.
//!
//! The UI thread marks what it is doing as it goes, in GPUI's message loop (on Windows,
//! `third_party/gpui-pre-windows/src/ui_activity.rs`): a few atomic stores and a read of the
//! tick count per message, nothing more. A background thread reads the mark ([`crate::platform::sys::ui_activity`]) four times a
//! second, and forty times a second once one piece of work has gone on for a quarter of a
//! second, so the end of a long one is timed to within [`FAST_POLL`]. [`StallWatch`] turns what
//! it reads into lines:
//!
//! - Work that kept the thread more than [`STALL_MS`] is logged as it ends, with its length.
//! - Work still going after [`STILL_BUSY_MS`] is logged then too, once, in case it never ends.
//! - The same work stalling again within [`REPEAT_WINDOW_MS`] of a logged stall isn't logged
//!   again: the repeats are counted, and one line gives their number and the longest as the
//!   window ends.
//!
//! Only the name of the work is logged, no stack. A stretch the watcher may have slept through
//! (the system was suspended, or the watcher itself starved) is left out: its length can't be
//! told from a sleep.

use std::fmt;
use std::panic::Location;
use std::time::Duration;

/// Work that keeps the UI thread longer than this (ms) is logged.
const STALL_MS: u64 = 500;
/// Work still going this long (ms) is logged before it ends.
const STILL_BUSY_MS: u64 = 3_000;
/// After a logged stall, the same work stalling again within this long (ms) is only counted.
const REPEAT_WINDOW_MS: u64 = 10_000;
/// How often the mark is read while nothing has gone on for long.
const SLOW_POLL: Duration = Duration::from_millis(250);
/// How often the mark is read while one piece of work has gone on for [`FAST_AFTER_MS`].
const FAST_POLL: Duration = Duration::from_millis(25);
/// From this age (ms) a piece of work could still pass [`STALL_MS`] before the next slow read,
/// so its end is watched closely. Younger work seen ending at the next slow read was shorter
/// than [`STALL_MS`] whatever else ran meanwhile.
const FAST_AFTER_MS: u64 = STALL_MS - SLOW_POLL.as_millis() as u64;
/// Two reads further apart than this (ms) mean the watcher slept (system suspend, starved).
const MAX_GAP_MS: u64 = 2_000;

/// What the UI thread is busy with, in the platform's terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(
    all(not(windows), not(test)),
    expect(
        dead_code,
        reason = "only Windows' GPUI says what the UI thread is busy with"
    )
)]
pub(crate) enum UiWork {
    /// A system event, by name (on Windows a window message such as `WM_LBUTTONUP`, or OLE
    /// calling a drop target).
    Event(&'static str),
    /// A system event without a name here, by number.
    EventNumber(u32),
    /// A foreground task, by where it was spawned.
    Task(&'static Location<'static>),
}

impl fmt::Display for UiWork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Event(name) => f.write_str(name),
            Self::EventNumber(number) => write!(f, "event 0x{number:04X}"),
            Self::Task(at) => write!(f, "task spawned at {}:{}", at.file(), at.line()),
        }
    }
}

/// The UI thread's mark as read at one moment, in milliseconds of one clock (on Windows the
/// system's tick count).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UiSample {
    /// When this was read.
    pub(crate) now_ms: u64,
    /// When the UI thread became busy with `busy`, or idle.
    pub(crate) since_ms: u64,
    /// What the UI thread is busy with; `None` while it waits for messages.
    pub(crate) busy: Option<UiWork>,
}

/// One piece of work seen busy.
#[derive(Debug)]
struct Stretch {
    since: u64,
    work: UiWork,
    /// "Still busy" was logged for it.
    still_logged: bool,
    /// The watcher may have slept through part of it: never logged.
    doubtful: bool,
}

/// The window after a logged stall in which the same work is only counted.
#[derive(Debug)]
struct Repeats {
    work: UiWork,
    /// When the window ends.
    until: u64,
    /// Stalls of the same work in the window, after the logged one.
    count: u32,
    /// The longest of them (ms).
    longest: u64,
}

/// Turns reads of the UI thread's mark into log lines (see the module's description). Pure: the
/// times come in with the samples.
#[derive(Debug, Default)]
pub(crate) struct StallWatch {
    current: Option<Stretch>,
    recent: Vec<Repeats>,
    last_read: Option<u64>,
}

impl StallWatch {
    /// Takes in a read of the mark; returns the lines to log, oldest first.
    pub(crate) fn observe(&mut self, sample: UiSample) -> Vec<String> {
        let mut lines = Vec::new();
        let now = sample.now_ms;
        let gap = self
            .last_read
            .replace(now)
            .is_some_and(|last| now.saturating_sub(last) > MAX_GAP_MS);
        if gap && let Some(current) = &mut self.current {
            current.doubtful = true;
        }
        let same = self
            .current
            .as_ref()
            .zip(sample.busy)
            .is_some_and(|(current, work)| {
                current.since == sample.since_ms && current.work == work
            });
        if !same {
            if let Some(ended) = self.current.take() {
                // It ended when the mark changed: the next work, or the idle mark, began then.
                let end = sample.since_ms.clamp(ended.since, now.max(ended.since));
                self.finish(ended, end, &mut lines);
            }
            self.current = sample.busy.map(|work| Stretch {
                since: sample.since_ms,
                work,
                still_logged: false,
                // It may have begun before the watcher slept.
                doubtful: gap,
            });
        }
        self.end_windows(now, &mut lines);
        if let Some(current) = &mut self.current {
            let age = now.saturating_sub(current.since);
            if !current.doubtful && !current.still_logged && age >= STILL_BUSY_MS {
                lines.push(format!(
                    "UI thread still busy after {age} ms: {}",
                    current.work
                ));
                current.still_logged = true;
            }
        }
        lines
    }

    /// How long to wait before the next read, after the one at `now_ms`.
    pub(crate) fn next_read(&self, now_ms: u64) -> Duration {
        let could_stall = self.current.as_ref().is_some_and(|current| {
            !current.doubtful && now_ms.saturating_sub(current.since) >= FAST_AFTER_MS
        });
        if could_stall { FAST_POLL } else { SLOW_POLL }
    }

    /// A piece of work ended at `end`: logged if it was a stall, or counted if the same work
    /// stalled less than [`REPEAT_WINDOW_MS`] before.
    fn finish(&mut self, ended: Stretch, end: u64, lines: &mut Vec<String>) {
        let length = end - ended.since;
        if ended.doubtful || (length <= STALL_MS && !ended.still_logged) {
            return;
        }
        self.end_windows(end, lines);
        if let Some(repeats) = self.recent.iter_mut().find(|r| r.work == ended.work) {
            repeats.count += 1;
            repeats.longest = repeats.longest.max(length);
        } else {
            lines.push(format!("UI thread busy for {length} ms: {}", ended.work));
            self.recent.push(Repeats {
                work: ended.work,
                until: end + REPEAT_WINDOW_MS,
                count: 0,
                longest: 0,
            });
        }
    }

    /// Closes the repeat windows that ended by `at`, with a line for those that counted any.
    fn end_windows(&mut self, at: u64, lines: &mut Vec<String>) {
        self.recent.retain(|repeats| {
            if repeats.until > at {
                return true;
            }
            if repeats.count > 0 {
                let times = if repeats.count == 1 {
                    "once".to_owned()
                } else {
                    format!("{} times", repeats.count)
                };
                lines.push(format!(
                    "UI thread busy again {times} within {} s, longest {} ms: {}",
                    REPEAT_WINDOW_MS / 1_000,
                    repeats.longest,
                    repeats.work
                ));
            }
            false
        });
    }
}

/// Starts the thread that logs stalls of the UI thread. Call on the UI thread before the app
/// runs: the mark can't be changing then, so no read means a platform that keeps no mark, and no
/// thread is started.
pub(crate) fn start() {
    if crate::platform::sys::ui_activity().is_none() {
        return;
    }
    crate::platform::spawn_thread("ui-stall-log", || {
        let mut watch = StallWatch::default();
        let mut wait = SLOW_POLL;
        loop {
            std::thread::sleep(wait);
            // `None`: the UI thread was changing the mark right then; read again as planned.
            if let Some(sample) = crate::platform::sys::ui_activity() {
                for line in watch.observe(sample) {
                    log::warn!("{line}");
                }
                wait = watch.next_read(sample.now_ms);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAINT: UiWork = UiWork::Event("WM_PAINT (frame)");
    const CLICK: UiWork = UiWork::Event("WM_LBUTTONUP");

    fn busy(now_ms: u64, since_ms: u64, work: UiWork) -> UiSample {
        UiSample {
            now_ms,
            since_ms,
            busy: Some(work),
        }
    }

    fn idle(now_ms: u64, since_ms: u64) -> UiSample {
        UiSample {
            now_ms,
            since_ms,
            busy: None,
        }
    }

    /// The UI thread's mark at `t` for a timeline of pieces of work `(start, length, work)`, in
    /// order and apart, the thread idle in between.
    fn mark_at(timeline: &[(u64, u64, UiWork)], t: u64) -> UiSample {
        let mut idle_since = 0;
        for &(start, length, work) in timeline {
            if t < start {
                break;
            }
            if t < start + length {
                return busy(t, start, work);
            }
            idle_since = start + length;
        }
        idle(t, idle_since)
    }

    /// Reads the mark of `timeline` from `from` until `until` as the watcher thread does, when
    /// `watch` asks for the next read; returns the lines logged, with when.
    fn run(
        watch: &mut StallWatch,
        timeline: &[(u64, u64, UiWork)],
        from: u64,
        until: u64,
    ) -> Vec<(u64, String)> {
        let mut logged = Vec::new();
        let mut t = from;
        while t < until {
            logged.extend(
                watch
                    .observe(mark_at(timeline, t))
                    .into_iter()
                    .map(|l| (t, l)),
            );
            t += watch.next_read(t).as_millis() as u64;
        }
        logged
    }

    fn texts(logged: &[(u64, String)]) -> Vec<&str> {
        logged.iter().map(|(_, line)| line.as_str()).collect()
    }

    #[test]
    fn a_stall_is_logged_once_as_it_ends_with_its_length() {
        let mut watch = StallWatch::default();
        let logged = run(&mut watch, &[(1_000, 640, CLICK)], 0, 5_000);
        // Read every 25 ms from 250 ms in, so the end is seen within 25 ms.
        assert_eq!(
            logged,
            [(1_650, "UI thread busy for 640 ms: WM_LBUTTONUP".to_owned())]
        );
    }

    #[test]
    fn work_up_to_half_a_second_is_not_logged() {
        let mut watch = StallWatch::default();
        let timeline = [
            (1_000, 500, CLICK),
            (3_000, 120, PAINT),
            (3_500, 499, PAINT),
        ];
        assert!(run(&mut watch, &timeline, 0, 6_000).is_empty());
    }

    #[test]
    fn work_ends_where_the_next_work_begins() {
        let mut watch = StallWatch::default();
        let samples = [
            busy(1_010, 1_000, PAINT),
            busy(1_300, 1_000, PAINT),
            busy(1_600, 1_000, PAINT),
            // A message dispatched inside the frame, or right after it: the frame is over for
            // the stall log from then on.
            busy(1_625, 1_620, CLICK),
            idle(1_650, 1_640),
        ];
        let logged: Vec<String> = samples.iter().flat_map(|s| watch.observe(*s)).collect();
        assert_eq!(logged, ["UI thread busy for 620 ms: WM_PAINT (frame)"]);
    }

    #[test]
    fn the_same_work_again_within_ten_seconds_is_folded_into_one_line() {
        let mut watch = StallWatch::default();
        let timeline = [
            (1_000, 700, PAINT),
            (3_000, 900, PAINT),
            (6_000, 600, PAINT),
            // Other work has a window of its own.
            (8_000, 800, CLICK),
        ];
        let logged = run(&mut watch, &timeline, 0, 30_000);
        assert_eq!(
            texts(&logged),
            [
                "UI thread busy for 700 ms: WM_PAINT (frame)",
                "UI thread busy for 800 ms: WM_LBUTTONUP",
                "UI thread busy again 2 times within 10 s, longest 900 ms: WM_PAINT (frame)",
            ]
        );
        // The paint window ends 10 s after the first stall ended, at 1,700 ms; the click's,
        // with no repeat, ends without a line.
        assert!((11_700..11_950).contains(&logged[2].0), "{logged:?}");
    }

    #[test]
    fn a_stall_after_the_window_is_logged_again() {
        let mut watch = StallWatch::default();
        let timeline = [
            (1_000, 700, PAINT),
            (5_000, 650, PAINT),
            (11_200, 800, PAINT),
        ];
        let logged = run(&mut watch, &timeline, 0, 15_000);
        // The window (until 11,700 ms) closes while the third stall goes on, which then ends
        // after it.
        assert_eq!(
            texts(&logged),
            [
                "UI thread busy for 700 ms: WM_PAINT (frame)",
                "UI thread busy again once within 10 s, longest 650 ms: WM_PAINT (frame)",
                "UI thread busy for 800 ms: WM_PAINT (frame)",
            ]
        );
    }

    #[test]
    fn long_work_says_still_busy_once_then_its_length() {
        let mut watch = StallWatch::default();
        let logged = run(&mut watch, &[(1_000, 7_400, CLICK)], 0, 10_000);
        assert_eq!(
            logged,
            [
                (
                    4_000,
                    "UI thread still busy after 3000 ms: WM_LBUTTONUP".to_owned()
                ),
                (8_400, "UI thread busy for 7400 ms: WM_LBUTTONUP".to_owned()),
            ]
        );
    }

    #[test]
    fn tasks_are_named_by_where_they_were_spawned() {
        let at = Location::caller();
        let mut watch = StallWatch::default();
        let logged = run(&mut watch, &[(1_000, 900, UiWork::Task(at))], 0, 3_000);
        let expected = format!(
            "UI thread busy for 900 ms: task spawned at {}:{}",
            at.file(),
            at.line()
        );
        assert_eq!(texts(&logged), [expected.as_str()]);
        assert_eq!(UiWork::EventNumber(0x118).to_string(), "event 0x0118");
    }

    #[test]
    fn work_the_watcher_slept_through_is_not_logged() {
        let mut watch = StallWatch::default();
        // Busy as the system went to sleep, read again an hour later and from then on.
        let samples = [
            busy(1_010, 1_000, CLICK),
            busy(3_601_000, 1_000, CLICK),
            busy(3_601_025, 1_000, CLICK),
            busy(3_605_000, 1_000, CLICK),
            idle(3_605_025, 3_605_010),
        ];
        let logged: Vec<String> = samples.iter().flat_map(|s| watch.observe(*s)).collect();
        assert!(logged.is_empty(), "{logged:?}");
        // Work that begins after the gap is watched as usual.
        let after = run(&mut watch, &[(3_700_000, 800, CLICK)], 3_605_050, 3_702_000);
        assert_eq!(texts(&after), ["UI thread busy for 800 ms: WM_LBUTTONUP"]);
    }

    #[test]
    fn reads_speed_up_only_for_work_that_could_become_a_stall() {
        let mut watch = StallWatch::default();
        let _ = watch.observe(idle(1_000, 900));
        assert_eq!(watch.next_read(1_000), SLOW_POLL);
        let _ = watch.observe(busy(1_100, 1_050, CLICK));
        assert_eq!(watch.next_read(1_100), SLOW_POLL, "50 ms in");
        let _ = watch.observe(busy(1_350, 1_050, CLICK));
        assert_eq!(watch.next_read(1_350), FAST_POLL, "300 ms in");
        let _ = watch.observe(idle(1_375, 1_360));
        assert_eq!(watch.next_read(1_375), SLOW_POLL);
    }
}
