// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The menu host processes while Arke waits in the background and the user is away (#2157).
//!
//! Each host keeps the shell extensions it loaded, with their threads and handles, for a first
//! right-click that may not come for days. It follows the rule the GPU devices follow
//! (`resident.rs`, `third_party/gpui-pre-windows`, `Presence`), told by the same detector: they are
//! ended while no window is open and none is needed (no file operation runs) and the user is away
//! (the session locked, the display off, the computer going to sleep), and made again ahead of a
//! window as the user comes back, or as a window is asked for while they are still away, so the
//! first right-click doesn't wait for a host to start.
//!
//! A resident Arke with the user present keeps them: a window opened from the tray then is as
//! quick as before, and a host started only then costs about a second (#278) that the user would
//! wait for. Away is the one case where nobody is there to wait.
//!
//! The events come from different threads (the platform's, the UI's, a request's), so what each
//! decides is queued in the order it was decided and carried out by one thread at a time.

use std::collections::VecDeque;
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// What the events so far say the hosts are to be.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Follow {
    /// Arke needs no window until one is asked for (`resident.rs`): the last window closed and the
    /// file operations that could need one are done.
    idle: bool,
    /// Why the user is away, or `None` while they are present.
    away: Option<&'static str>,
    /// The hosts are ended, or are being: set as that is decided.
    closed: bool,
}

/// What an event makes of the hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// End them: the user is away for this reason.
    Close(&'static str),
    /// Start them again ahead of a window: this is what asked.
    Rebuild(&'static str),
}

impl Follow {
    /// The step the state now calls for, if it differs from what was done. `cause` is what changed,
    /// for the log of a rebuild.
    fn settle(&mut self, cause: &'static str) -> Option<Step> {
        match (self.idle.then_some(self.away).flatten(), self.closed) {
            (Some(why), false) => {
                self.closed = true;
                Some(Step::Close(why))
            }
            (None, true) => {
                self.closed = false;
                Some(Step::Rebuild(cause))
            }
            _ => None,
        }
    }
}

static FOLLOW: Mutex<Follow> = Mutex::new(Follow {
    idle: false,
    away: None,
    closed: false,
});
/// Steps decided and not carried out yet, oldest first.
static QUEUE: Mutex<VecDeque<Step>> = Mutex::new(VecDeque::new());
/// Held while steps are carried out, so one thread does it at a time, in order.
static RUNNING: Mutex<()> = Mutex::new(());

/// Making the hosts again ahead, for the log of the first menu after.
struct Rebuilt {
    began: Instant,
    cause: &'static str,
    /// How long the host process took to start; `None` until it has.
    started_in: Option<Duration>,
}

static REBUILT: Mutex<Option<Rebuilt>> = Mutex::new(None);
/// A spare was there when the hosts were ended: one is made again after the host.
#[cfg(not(test))]
static SPARE_WAS: AtomicBool = AtomicBool::new(false);

/// Whether the hosts are ended (or being) for a user who is away: nothing starts one meanwhile.
pub(super) fn closed() -> bool {
    FOLLOW.lock().closed
}

/// Arke needs no window until one is asked for, and no file operation runs: `resident.rs`, with the
/// GPU's own request.
pub(crate) fn no_window_needed() {
    event("no window is needed", |f| f.idle = true);
}

/// A window is asked for or opens (`resident::leave`): the hosts are needed, from now on.
pub(crate) fn window_wanted() {
    event("a window is wanted", |f| f.idle = false);
}

/// The user went away (`Some`, why) or came back (`None`), as the platform's detector says.
pub(crate) fn user_presence(away: Option<&'static str>) {
    event("the user is back", |f| f.away = away);
}

fn event(cause: &'static str, change: impl FnOnce(&mut Follow)) {
    let mut follow = FOLLOW.lock();
    change(&mut follow);
    let Some(step) = follow.settle(cause) else {
        return;
    };
    if matches!(step, Step::Rebuild(_)) {
        *REBUILT.lock() = Some(Rebuilt {
            began: Instant::now(),
            cause,
            started_in: None,
        });
    } else {
        *REBUILT.lock() = None;
    }
    // Queued under the lock that decided it, so the order is the order of the decisions.
    QUEUE.lock().push_back(step);
    drop(follow);
    #[cfg(test)]
    drain();
    #[cfg(not(test))]
    let _ = std::thread::Builder::new()
        .name("shell-host-away".into())
        .spawn(drain);
}

fn drain() {
    let _running = RUNNING.lock();
    loop {
        let Some(step) = QUEUE.lock().pop_front() else {
            break;
        };
        carry_out(step);
    }
}

#[cfg(test)]
static CARRIED_OUT: Mutex<Vec<Step>> = Mutex::new(Vec::new());

/// Tests: the steps carried out so far, as `"close"` and `"rebuild"`. Hosts are not started or
/// ended in tests (a started one would be the test program).
#[cfg(test)]
pub(crate) fn steps_for_test() -> Vec<&'static str> {
    CARRIED_OUT
        .lock()
        .iter()
        .map(|step| match step {
            Step::Close(_) => "close",
            Step::Rebuild(_) => "rebuild",
        })
        .collect()
}

#[cfg(test)]
fn carry_out(step: Step) {
    CARRIED_OUT.lock().push(step);
}

#[cfg(not(test))]
fn carry_out(step: Step) {
    match step {
        Step::Close(why) => close_all(why),
        Step::Rebuild(cause) => rebuild(cause),
    }
}

/// Ends the standby host, the spare and the one that retired, whatever they hold: no window is
/// open, so no menu is.
#[cfg(not(test))]
fn close_all(why: &str) {
    let started = Instant::now();
    let hosts = [
        super::HOST.lock().take(),
        super::NEXT.lock().take(),
        super::RETIRED.lock().take(),
    ];
    SPARE_WAS.store(hosts[1].is_some(), Ordering::Release);
    let mut ended = 0;
    for mut host in hosts.into_iter().flatten() {
        host.kill();
        ended += 1;
    }
    log::info!(
        "user away ({why}), no window open and none needed: {ended} menu host processes ended in \
         {:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
}

/// Starts the standby host again (and a spare, if there was one), the way it starts with Arke.
#[cfg(not(test))]
fn rebuild(cause: &str) {
    let began = Instant::now();
    super::prewarm();
    if SPARE_WAS.swap(false, Ordering::AcqRel) {
        super::ensure_spare();
    }
    let took = began.elapsed();
    if let Some(rebuilt) = REBUILT.lock().as_mut() {
        rebuilt.started_in = Some(took);
    }
    log::info!(
        "menu hosts made again ahead ({cause}): the host process started in {:.1} ms",
        took.as_secs_f64() * 1000.0
    );
}

/// A menu is asked for. The first one after the hosts were made again says in the log whether it
/// came before they had started (and so waited for the host), or after.
pub(super) fn asked() {
    let Some(rebuilt) = REBUILT.lock().take() else {
        return;
    };
    let since = rebuilt.began.elapsed().as_secs_f64() * 1000.0;
    match rebuilt.started_in {
        Some(took) => log::info!(
            "first menu after the menu hosts were made again ({}): asked {since:.1} ms after, the \
             host had started in {:.1} ms; it didn't wait for the start",
            rebuilt.cause,
            took.as_secs_f64() * 1000.0
        ),
        None => log::info!(
            "first menu after the menu hosts were made again ({}): asked {since:.1} ms after, \
             before the host had started; it waits for the start",
            rebuilt.cause
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKED: &str = "the session is locked";

    fn follow(idle: bool, away: Option<&'static str>, closed: bool) -> Follow {
        Follow { idle, away, closed }
    }

    /// Away with no window needed closes the hosts, once; being back, or a window asked for while
    /// away, makes them again, once.
    #[test]
    fn away_closes_and_back_or_a_window_rebuilds() {
        let mut f = Follow::default();
        assert_eq!(f.settle("x"), None);

        // Resident with the user present: kept, so a window from the tray finds them started.
        f.idle = true;
        assert_eq!(f.settle("x"), None);

        f.away = Some(LOCKED);
        assert_eq!(f.settle("x"), Some(Step::Close(LOCKED)));
        assert_eq!(f.settle("x"), None, "closed once");
        f.away = Some("the display is off");
        assert_eq!(f.settle("x"), None, "another reason for being away");

        f.away = None;
        assert_eq!(
            f.settle("the user is back"),
            Some(Step::Rebuild("the user is back"))
        );
        assert_eq!(f.settle("x"), None, "rebuilt once");

        // Away again before a window: the ones made ahead go too.
        f.away = Some(LOCKED);
        assert_eq!(f.settle("x"), Some(Step::Close(LOCKED)));
        // A window is asked for while still away.
        f.idle = false;
        assert_eq!(
            f.settle("a window is wanted"),
            Some(Step::Rebuild("a window is wanted"))
        );
        assert_eq!(f, follow(false, Some(LOCKED), false));
    }

    /// A window open (not idle) never has them closed, away or not; away alone with no window
    /// open but something still needing one doesn't either.
    #[test]
    fn hosts_stay_while_a_window_is_or_may_be_needed() {
        let mut f = follow(false, Some(LOCKED), false);
        assert_eq!(f.settle("x"), None);
        f.idle = true;
        assert_eq!(f.settle("x"), Some(Step::Close(LOCKED)));
    }

    /// The events go through the shared state in the order they came, and what is carried out
    /// follows them.
    #[test]
    fn events_are_carried_out_in_order() {
        user_presence(Some(LOCKED));
        assert!(
            steps_for_test().is_empty(),
            "a window may be open: nothing to close"
        );
        no_window_needed();
        assert_eq!(steps_for_test(), ["close"]);
        assert!(closed());
        no_window_needed();
        assert_eq!(steps_for_test(), ["close"], "told twice: closed once");

        user_presence(None);
        assert_eq!(steps_for_test(), ["close", "rebuild"]);
        assert!(!closed());

        user_presence(Some(LOCKED));
        assert_eq!(steps_for_test(), ["close", "rebuild", "close"]);
        window_wanted();
        assert_eq!(steps_for_test(), ["close", "rebuild", "close", "rebuild"]);
        // A window open while away keeps them.
        user_presence(None);
        user_presence(Some(LOCKED));
        assert_eq!(steps_for_test().len(), 4);
    }
}
