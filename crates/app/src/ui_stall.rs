// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The stall log: a line in Arke's log whenever the UI thread is busy for more than half a second
//! at once, saying with what (a window message, a key press, a foreground task by where it was
//! spawned) and for how long. Arke promises a UI that never freezes; a report's log then shows
//! where it did.
//!
//! The UI thread marks what it is doing as it goes, in GPUI's message loop (on Windows,
//! `third_party/gpui-pre-windows/src/ui_activity.rs`): a few atomic stores and a read of the
//! tick count per message, nothing more. A background thread reads the mark
//! ([`crate::platform::sys::ui_activity`]) while the UI thread is active: four times a second,
//! and forty times a second once one piece of work has gone on for a quarter of a second, so the
//! end of a long one is timed to within [`FAST_POLL`]. Once the UI thread has been idle for a
//! whole slow read, the watcher stops reading and sleeps until the UI thread becomes busy again
//! (a window with nothing happening, or no window at all, wakes it never). [`StallWatch`] turns
//! what it reads into lines:
//!
//! - Work that kept the thread more than [`STALL_MS`] is logged as it ends, with its length and
//!   how much of that the thread was on a CPU for, so a stall of the thread computing can be told
//!   from one of it waiting (for a lock, the disk, another process).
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
    /// The CPU time the UI thread has used in all (ms), when the platform says.
    pub(crate) cpu_ms: Option<u64>,
}

/// When the watcher reads the mark next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// After this long.
    Poll(Duration),
    /// When the UI thread becomes busy, or after the timeout (a line is due then); no reading
    /// until then.
    Park(Option<Duration>),
}

/// One piece of work seen busy.
#[derive(Debug)]
struct Stretch {
    since: u64,
    work: UiWork,
    /// When the watcher first read it, and the UI thread's CPU time then (the watcher can only
    /// tell the CPU time from there on).
    first_seen: u64,
    cpu_first: Option<u64>,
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
    /// When the UI thread became idle, as of the last read; `None` while it was busy.
    idle_since: Option<u64>,
}

/// What a stall line says of the CPU: `; on CPU for 40 ms of its last 940 ms`, empty when the
/// platform doesn't say or nothing was watched yet.
fn cpu_note(stretch: &Stretch, now: u64, cpu_now: Option<u64>) -> String {
    let span = now.saturating_sub(stretch.first_seen);
    match (stretch.cpu_first, cpu_now) {
        (Some(first), Some(now_cpu)) if span > 0 => format!(
            "; on CPU for {} ms of its last {span} ms",
            now_cpu.saturating_sub(first)
        ),
        _ => String::new(),
    }
}

impl StallWatch {
    /// Takes in a read of the mark; returns the lines to log, oldest first.
    pub(crate) fn observe(&mut self, sample: UiSample) -> Vec<String> {
        let mut lines = Vec::new();
        let now = sample.now_ms;
        self.idle_since = sample.busy.is_none().then_some(sample.since_ms);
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
                self.finish(ended, end, sample, &mut lines);
            }
            self.current = sample.busy.map(|work| Stretch {
                since: sample.since_ms,
                work,
                first_seen: now,
                cpu_first: sample.cpu_ms,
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
                    "UI thread still busy after {age} ms: {}{}",
                    current.work,
                    cpu_note(current, now, sample.cpu_ms)
                ));
                current.still_logged = true;
            }
        }
        lines
    }

    /// When to read next, after the read at `now_ms`.
    pub(crate) fn next_read(&self, now_ms: u64) -> Next {
        if let Some(current) = &self.current {
            let could_stall =
                !current.doubtful && now_ms.saturating_sub(current.since) >= FAST_AFTER_MS;
            return Next::Poll(if could_stall { FAST_POLL } else { SLOW_POLL });
        }
        // Idle for a whole slow read: nothing that began since could have run past `STALL_MS`
        // unseen, and a piece of work that begins now wakes the watcher. Idle for less, the thread
        // is in the middle of a burst of small work: reading goes on, so each message of the burst
        // doesn't wake the watcher.
        let idle_a_while = self
            .idle_since
            .is_some_and(|since| now_ms.saturating_sub(since) >= SLOW_POLL.as_millis() as u64);
        if !idle_a_while {
            return Next::Poll(SLOW_POLL);
        }
        // A window that counted repeats ends with a line, at its time.
        let line_due = self
            .recent
            .iter()
            .filter(|repeats| repeats.count > 0)
            .map(|repeats| repeats.until.saturating_sub(now_ms))
            .min();
        Next::Park(line_due.map(Duration::from_millis))
    }

    /// The watcher was parked and woke: a gap since the last read says nothing about whether it
    /// slept through work, since the UI thread was idle when it parked.
    pub(crate) fn resume(&mut self) {
        self.last_read = None;
    }

    /// A piece of work ended at `end`, as the read `seen` shows: logged if it was a stall, or
    /// counted if the same work stalled less than [`REPEAT_WINDOW_MS`] before.
    fn finish(&mut self, ended: Stretch, end: u64, seen: UiSample, lines: &mut Vec<String>) {
        let length = end - ended.since;
        if ended.doubtful || (length <= STALL_MS && !ended.still_logged) {
            return;
        }
        self.end_windows(end, lines);
        if let Some(repeats) = self.recent.iter_mut().find(|r| r.work == ended.work) {
            repeats.count += 1;
            repeats.longest = repeats.longest.max(length);
        } else {
            lines.push(format!(
                "UI thread busy for {length} ms: {}{}",
                ended.work,
                cpu_note(&ended, seen.now_ms, seen.cpu_ms)
            ));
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
    crate::platform::sys::note_ui_thread();
    if crate::platform::sys::ui_activity().is_none() {
        return;
    }
    crate::platform::spawn_thread("ui-stall-log", || {
        // The counts the first doubling is measured from, read off the UI thread.
        let _ = crate::resource_growth::check();
        let mut watch = StallWatch::default();
        // Nothing to read while the UI thread idles: this returns at once if it is busy already.
        let mut next = Next::Park(None);
        loop {
            match next {
                Next::Poll(wait) => std::thread::sleep(wait),
                Next::Park(timeout) => {
                    crate::platform::sys::wait_ui_busy(timeout);
                    watch.resume();
                }
            }
            if let Some(sample) = crate::platform::sys::ui_activity() {
                let lines = watch.observe(sample);
                for line in &lines {
                    log::warn!("{line}");
                }
                if !lines.is_empty() {
                    // A stall is when a handle or thread count that kept growing is likely to show.
                    let _ = crate::resource_growth::check();
                }
                next = watch.next_read(sample.now_ms);
            } else if matches!(next, Next::Park(_)) {
                // The UI thread was changing the mark right then; read again soon.
                next = Next::Poll(FAST_POLL);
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
            cpu_ms: None,
        }
    }

    /// [`busy`], the UI thread having used `cpu_ms` of CPU time in all.
    fn busy_cpu(now_ms: u64, since_ms: u64, work: UiWork, cpu_ms: u64) -> UiSample {
        UiSample {
            cpu_ms: Some(cpu_ms),
            ..busy(now_ms, since_ms, work)
        }
    }

    fn idle(now_ms: u64, since_ms: u64) -> UiSample {
        UiSample {
            now_ms,
            since_ms,
            busy: None,
            cpu_ms: None,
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
    /// `watch` asks for the next read (a parked watcher wakes as the next work begins, or at its
    /// timeout); returns the lines logged, with when.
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
            t += match watch.next_read(t) {
                Next::Poll(wait) => wait.as_millis() as u64,
                Next::Park(timeout) => {
                    let begins = timeline
                        .iter()
                        .map(|&(start, _, _)| start)
                        .find(|&start| start > t);
                    let due = timeout.map(|timeout| t + timeout.as_millis() as u64);
                    let Some(wake) = begins.into_iter().chain(due).min() else {
                        break;
                    };
                    watch.resume();
                    wake - t
                }
            };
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
        assert_eq!(watch.next_read(1_000), Next::Poll(SLOW_POLL));
        let _ = watch.observe(busy(1_100, 1_050, CLICK));
        assert_eq!(watch.next_read(1_100), Next::Poll(SLOW_POLL), "50 ms in");
        let _ = watch.observe(busy(1_350, 1_050, CLICK));
        assert_eq!(watch.next_read(1_350), Next::Poll(FAST_POLL), "300 ms in");
        let _ = watch.observe(idle(1_375, 1_360));
        assert_eq!(watch.next_read(1_375), Next::Poll(SLOW_POLL), "idle 15 ms");
    }

    #[test]
    fn the_watcher_parks_once_the_thread_has_idled_for_a_whole_slow_read() {
        let mut watch = StallWatch::default();
        let _ = watch.observe(idle(2_000, 1_900));
        assert_eq!(
            watch.next_read(2_000),
            Next::Poll(SLOW_POLL),
            "idle 100 ms: a burst"
        );
        let _ = watch.observe(idle(2_250, 1_900));
        assert_eq!(watch.next_read(2_250), Next::Park(None), "idle 350 ms");
        // Work ends the parking; a later burst keeps the reads going again.
        let _ = watch.observe(busy(2_300, 2_290, CLICK));
        assert_eq!(watch.next_read(2_300), Next::Poll(SLOW_POLL));
    }

    #[test]
    fn a_parked_watcher_still_wakes_for_a_line_that_is_due() {
        let mut watch = StallWatch::default();
        // A stall at 1,000..1,700 ms, then again at 3,000..3,900 ms (counted, not logged).
        let timeline = [(1_000, 700, PAINT), (3_000, 900, PAINT)];
        let _ = run(&mut watch, &timeline, 0, 4_500);
        let _ = watch.observe(idle(4_500, 3_900));
        // The window closes 10 s after the first stall ended: the repeat's line is due then.
        assert_eq!(
            watch.next_read(4_500),
            Next::Park(Some(Duration::from_millis(
                1_700 + REPEAT_WINDOW_MS - 4_500
            )))
        );
    }

    #[test]
    fn work_after_a_long_park_is_not_taken_for_a_sleep() {
        let mut watch = StallWatch::default();
        // Parked for an hour, then a stall: without `resume` the gap would make it doubtful.
        let _ = watch.observe(idle(1_000, 0));
        watch.resume();
        let logged: Vec<String> = [
            busy(3_601_000, 3_601_000, CLICK),
            busy(3_601_300, 3_601_000, CLICK),
            idle(3_601_800, 3_601_700),
        ]
        .iter()
        .flat_map(|s| watch.observe(*s))
        .collect();
        assert_eq!(logged, ["UI thread busy for 700 ms: WM_LBUTTONUP"]);
    }

    #[test]
    fn a_stall_says_how_much_of_it_the_thread_was_on_a_cpu() {
        let mut watch = StallWatch::default();
        let samples = [
            // First read 250 ms in; the thread had used 5,000 ms of CPU by then.
            busy_cpu(1_250, 1_000, CLICK, 5_000),
            busy_cpu(1_500, 1_000, CLICK, 5_010),
            busy_cpu(1_925, 1_000, CLICK, 5_040),
            UiSample {
                cpu_ms: Some(5_040),
                ..idle(1_950, 1_940)
            },
        ];
        let logged: Vec<String> = samples.iter().flat_map(|s| watch.observe(*s)).collect();
        // Seen from 1,250 ms to the read that found it over, 1,950 ms: 700 ms, 40 of them on CPU.
        assert_eq!(
            logged,
            ["UI thread busy for 940 ms: WM_LBUTTONUP; on CPU for 40 ms of its last 700 ms"]
        );
    }

    #[test]
    fn a_stall_still_going_says_it_too_and_no_cpu_figure_without_one() {
        let mut watch = StallWatch::default();
        let _ = watch.observe(busy_cpu(1_250, 1_000, PAINT, 100));
        let _ = watch.observe(busy_cpu(2_500, 1_000, PAINT, 110));
        let lines = watch.observe(busy_cpu(4_000, 1_000, PAINT, 130));
        assert_eq!(
            lines,
            [
                "UI thread still busy after 3000 ms: WM_PAINT (frame); on CPU for 30 ms of its last 2750 ms"
            ]
        );
        // A platform that doesn't say adds nothing.
        let mut watch = StallWatch::default();
        let _ = watch.observe(busy(1_250, 1_000, PAINT));
        let _ = watch.observe(busy(2_500, 1_000, PAINT));
        let lines = watch.observe(busy(4_000, 1_000, PAINT));
        assert_eq!(
            lines,
            ["UI thread still busy after 3000 ms: WM_PAINT (frame)"]
        );
    }
}
