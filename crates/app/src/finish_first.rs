// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Quitting never cuts off a file operation (#1078): Arke goes on without a window until they are
//! done, then quits, as File Explorer does.
//!
//! What an operation still has to say once the tab that started it is gone (names taken in the
//! destination, items that failed) goes to the window used last, or to one opened for it.

use std::sync::OnceLock;
use std::time::Duration;

use gpui::{App, Global};

use crate::app_windows::{bring_to_front, last_window, open_explorer};
use crate::explorer::{AppEvent, Explorer, Services};
use crate::update_quiet::{QuitReason, ops_running, quit_now};

/// How often a waiting quit looks whether the operations are done.
pub(crate) const POLL: Duration = Duration::from_millis(500);

/// Takes what an operation reports after its tab closed ([`deliver`]).
static TABLESS: OnceLock<flume::Sender<AppEvent>> = OnceLock::new();

/// A quit waiting for the file operations that run.
#[derive(Default)]
struct Waiting {
    reason: Option<QuitReason>,
    /// The other end of [`TABLESS`]: what is still in it needs a window, not a quit.
    reports: Option<flume::Receiver<AppEvent>>,
}

impl Global for Waiting {}

/// Starts taking what operations report after their tab closed.
pub(crate) fn init(services: Services, cx: &mut App) {
    let (tx, rx) = flume::unbounded();
    if TABLESS.set(tx).is_err() {
        return;
    }
    cx.default_global::<Waiting>().reports = Some(rx.clone());
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv_async().await {
            cx.update(|cx| show(event, &services, cx));
        }
    })
    .detach();
}

/// Sends what an operation reports to its tab, or past it when the tab is gone. `false` when
/// nobody is left to see it. Any thread.
pub(crate) fn deliver(tab: &flume::Sender<AppEvent>, event: AppEvent) -> bool {
    match tab.send(event) {
        Ok(()) => true,
        Err(flume::SendError(event)) => TABLESS.get().is_some_and(|tx| tx.send(event).is_ok()),
    }
}

/// Shows what an operation whose tab is gone needs the user for. One that simply ended needs
/// nothing: the operation center notices by itself.
fn show(event: AppEvent, services: &Services, cx: &mut App) {
    if !Explorer::needs_user(&event) {
        return;
    }
    let open = last_window(cx);
    if open.is_none() && waiting_for(cx).is_some_and(|reason| reason != QuitReason::User) {
        log::warn!("an operation failed while Arke was asked to quit");
        return;
    }
    let window = open.or_else(|| {
        log::info!("an operation without a window needs the user: opening one");
        open_explorer(cx, services, None, None, std::time::Instant::now())
            .then(|| last_window(cx))
            .flatten()
    });
    let Some(window) = window else {
        return;
    };
    let opened = open.is_none();
    let _ = window.update(cx, |workspace, window, cx| {
        workspace
            .active_view()
            .clone()
            .update(cx, |view, cx| view.adopt(event, opened, cx));
        if opened {
            bring_to_front(window, None);
        }
    });
}

/// Why Arke quits once the operations are done; `None` when no quit waits.
fn waiting_for(cx: &App) -> Option<QuitReason> {
    cx.try_global::<Waiting>().and_then(|w| w.reason)
}

/// Whether a quit waits for file operations.
pub(crate) fn waiting(cx: &App) -> bool {
    waiting_for(cx).is_some()
}

/// Whether something must end before Arke may quit.
pub(crate) fn busy(cx: &App) -> bool {
    ops_running(cx)
        || cx
            .try_global::<Waiting>()
            .and_then(|w| w.reports.as_ref())
            .is_some_and(|reports| !reports.is_empty())
}

/// Quits once the file operations are done. The user's own quit closes the windows now, and is
/// off when one opens again meanwhile. Any other (the installer, an update) leaves them open, so
/// the operation stays in sight, and goes ahead with them open.
pub(crate) fn quit_after(reason: QuitReason, cx: &mut App) {
    let waiting = cx.default_global::<Waiting>();
    let started = waiting.reason.is_some();
    if !started || waiting.reason == Some(QuitReason::User) {
        waiting.reason = Some(reason);
    }
    if reason == QuitReason::User && !cx.windows().is_empty() {
        // Like quitting at once, which closes no window one by one: all of them come back.
        crate::session::keep_all(cx);
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    }
    if started {
        return;
    }
    log::info!("file operations are running: quitting once they are done ({reason:?})");
    cx.spawn(async |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            if cx.update(step) {
                break;
            }
        }
    })
    .detach();
}

/// One look of a waiting quit; `true` once it is over.
fn step(cx: &mut App) -> bool {
    let Some(reason) = waiting_for(cx) else {
        return true;
    };
    let windows = !cx.windows().is_empty();
    if windows && reason == QuitReason::User {
        log::info!("a window opened again: not quitting");
        cx.default_global::<Waiting>().reason = None;
        return true;
    }
    if busy(cx) {
        // With no window, nobody could let a paused queue, or a paused job, go on.
        if !windows {
            if crate::op_queue::paused() {
                crate::op_queue::set_paused(false);
            }
            crate::op_center::OpCenter::resume_all(cx);
        }
        return false;
    }
    cx.default_global::<Waiting>().reason = None;
    quit_now(reason, cx);
    true
}
