// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drives that come or go without the system saying so (#1782).
//!
//! Windows sends a notice for most drives (`platform/src/windows/devnotify.rs`), but not for all:
//! a file system a program mounts as a local disk can come and go without one, and an image
//! ejected by another program may only say that it is being dismounted. So the drives there are
//! get compared with those there were when the user comes back to Arke, opens Home or fails to open
//! a drive, and a moment after a dismount. Only which letters there are and what kind each is gets
//! read ([`Shell::drives_now`]), on a background thread and at most once every [`MIN_GAP`]; while
//! nothing changed nothing else happens. A drive that is slow or whose server is away keeps its
//! letter, so it stays.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, Global};

use crate::shell::Shell;

/// The drives are read at most this often; asked sooner, they are read once this has passed.
const MIN_GAP: Duration = Duration::from_secs(1);
/// A dismounted drive loses its letter a little after the notice: how long after it, and again
/// after that, the drives are read.
const AFTER_DISMOUNT: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

/// The drives read last, and when.
#[derive(Default)]
struct State {
    /// `None` until read once: the lists shown were made about then too.
    known: Option<Vec<(PathBuf, u32)>>,
    running: bool,
    finished: Option<Instant>,
    /// Asked for while one ran or too soon after it: read once more when the time comes. Holds
    /// whether the lists of drives were told already by whoever asked (all of them, if several).
    wanted: Option<bool>,
}

impl Global for State {}

/// Looks whether a drive came or went without a notice; if so the lists of drives are read again
/// and the tabs on a drive that is gone leave it. Cheap to call often.
pub(crate) fn check(shell: &Arc<dyn Shell>, cx: &mut App) {
    look(shell, false, cx);
}

/// A notice said that the drives changed, and the lists of drives read them again: only the tabs
/// on a drive that is gone are left to see to.
pub(crate) fn noticed(shell: &Arc<dyn Shell>, cx: &mut App) {
    look(shell, true, cx);
}

/// A drive is being dismounted: [`check`] once its letter had time to go.
pub(crate) fn dismounted(shell: &Arc<dyn Shell>, cx: &mut App) {
    let shell = Arc::clone(shell);
    cx.spawn(async move |cx| {
        for wait in AFTER_DISMOUNT {
            cx.background_executor().timer(wait).await;
            cx.update(|cx| check(&shell, cx));
        }
    })
    .detach();
}

/// Arke ejected a drive, or tried to: its letter may go without the system saying so (a drive a
/// program provides, such as a virtual disc drive, sends no removal notice that Arke is told of),
/// so the drives are read at once and once more after the letter had time to go. Done for a failed
/// eject too: the program that holds the drive may let go of it a moment later.
pub(crate) fn ejected(shell: &Arc<dyn Shell>, cx: &mut App) {
    check(shell, cx);
    dismounted(shell, cx);
}

/// Reads the drives and follows what changed, or notes that it is wanted when one runs or ended
/// less than [`MIN_GAP`] ago. `told`: the lists of drives read them again already.
fn look(shell: &Arc<dyn Shell>, told: bool, cx: &mut App) {
    let now = cx.background_executor().now();
    let state = cx.default_global::<State>();
    let wait = state.finished.map_or(Duration::ZERO, |finished| {
        MIN_GAP.saturating_sub(now.saturating_duration_since(finished))
    });
    if state.running || !wait.is_zero() {
        let waiting = state.wanted.is_some();
        state.wanted = Some(state.wanted.unwrap_or(true) && told);
        // The one that runs sees to it as it ends.
        if !waiting && !state.running {
            look_later(shell, wait, cx);
        }
        return;
    }
    state.running = true;
    let (tx, rx) = flume::bounded(1);
    let reader = Arc::clone(shell);
    crate::explorer::spawn_thread("drive-check", move || {
        let _ = tx.send(reader.drives_now());
    });
    let shell = Arc::clone(shell);
    cx.spawn(async move |cx| {
        // An empty list is one Windows couldn't give: no drive is gone for it, and the list
        // read before stays the one to compare with.
        let drives = rx
            .recv_async()
            .await
            .ok()
            .flatten()
            .filter(|drives| !drives.is_empty());
        cx.update(|cx| {
            let ended = cx.background_executor().now();
            let state = cx.default_global::<State>();
            state.running = false;
            state.finished = Some(ended);
            let again = state.wanted.is_some();
            let before = drives
                .as_ref()
                .and_then(|drives| state.known.replace(drives.clone()));
            if again {
                look_later(&shell, MIN_GAP, cx);
            }
            if let (Some(before), Some(drives)) = (before, drives) {
                follow(&before, &drives, told, cx);
            }
        });
    })
    .detach();
}

/// The look that is wanted ([`State::wanted`]), after `wait`.
fn look_later(shell: &Arc<dyn Shell>, wait: Duration, cx: &mut App) {
    let shell = Arc::clone(shell);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            let wanted = cx.default_global::<State>().wanted.take();
            if let Some(told) = wanted {
                look(&shell, told, cx);
            }
        });
    })
    .detach();
}

/// Whether a drive of this kind ([`Shell::drives_now`]) can be read: a mapped drive Windows
/// remembers but hasn't connected is listed, and has no root yet (#1972).
const fn has_root(kind: u32) -> bool {
    kind > 1
}

/// The drives were `before` and are `now`.
fn follow(before: &[(PathBuf, u32)], now: &[(PathBuf, u32)], told: bool, cx: &mut App) {
    if before == now {
        return;
    }
    // One that is still listed but no longer connected is gone for the tabs on it. One that wasn't
    // connected had none but those that say so, and they stay.
    let gone: Vec<&PathBuf> = before
        .iter()
        .filter(|(root, kind)| {
            let there = now.iter().find(|(there, _)| there == root);
            has_root(*kind) && !there.is_some_and(|(_, kind)| has_root(*kind))
        })
        .map(|(root, _)| root)
        .collect();
    log::info!(
        "the drives changed (notice: {told}): {} now, gone: {gone:?}",
        now.len()
    );
    for root in gone {
        // A drive that gets this letter later is watched as any other.
        arke_core::watches::forget_volume(root);
        crate::workspace::leave_drive_everywhere(root, cx);
    }
    if !told {
        crate::follow_settings::drives_changed(cx);
    }
}
