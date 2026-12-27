// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Running in the background with no window (tray only, or autostart at sign-in): Arke gives back
//! what it doesn't need until a window opens again.
//!
//! - Frees its own caches (`droppable.rs` lists them: decoded and compressed thumbnails and
//!   previews, rendered PDF pages, the background image, network folder listings) and gives the
//!   heap's free pages back. The thumbnail disk cache stays, so the next window gets its
//!   thumbnails back without decoding again.
//! - Lowers the process's memory priority, so Windows trims its pages first under pressure, and
//!   turns on EcoQoS (power throttling), so what still runs (index updates) uses efficiency
//!   cores at low clocks. The threads other programs wait on (the clipboard's owner, the Win+E
//!   hook) opt out.
//! - Makes the clipboard formats it promised and no program asked for yet, so the clipboard no
//!   longer depends on it (#1888).
//! - Tells the renderer it needs no GPU once the background work that could need a window is done
//!   (no file operation runs). While the user is away (the session locked, the display off, the
//!   computer asleep), the renderer then drops its Direct3D device, and with it the graphics
//!   driver's threads, timers and memory pools (#966); while they are present it keeps the device,
//!   so a window opened from the background is as quick as before. When the user comes back the
//!   device is made again at once, ahead of the next window; a window asked for while they are
//!   still away starts it then ([`leave`]).
//! - Ends the menu processes (`shell_host/away.rs`) on the same rule as the GPU: only while the
//!   user is away, not merely with no window open, since a window opened with the user present would
//!   wait about a second for a host to start (#278). They start again ahead as the user comes back
//!   or a window is asked for (#2157).
//! - Writes what changed of the last session (`session_state.rs`).
//!
//! It doesn't force the working set out (`EmptyWorkingSet`): that only pages it out, and the next
//! window would page it back in.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, Global, Subscription};

use crate::op_center::OpCenter;
use crate::workspace::Workspace;

static RESIDENT: AtomicBool = AtomicBool::new(false);

/// Enters background mode when the last window closes, and leaves it when one opens.
pub(crate) fn watch(cx: &mut App) {
    // The platform's one detector of the user being away (the GPU's) also tells the menu processes.
    crate::platform::sys::on_user_presence(crate::child_hosts::menu_host_user_presence);
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            enter(cx);
            // An update downloaded in the background goes in a minute later unless a window
            // opens again: the next window is the new version (never while a file operation runs).
            crate::update_quiet::last_window_closed(cx);
        }
    })
    .detach();
    cx.observe_new(|_: &mut Workspace, _, _| leave()).detach();
}

/// No window is open: free caches and lower the process's priority.
pub(crate) fn enter(cx: &mut App) {
    if RESIDENT.swap(true, Ordering::AcqRel) {
        return;
    }
    // What changed of the session goes into its file (`session_state.rs`): Arke may stay in the
    // background for days.
    crate::session_state::save_soon(cx);
    crate::droppable::drop_all(cx, crate::droppable::Reason::NoWindow);
    crate::platform::sys::set_background_priority(true);
    // What Arke put on the clipboard stops depending on it (#1888).
    crate::platform::sys::before_background();
    log::info!("no window open: freed caches, lowered memory priority, EcoQoS on");
    release_gpu_when_idle(cx);
}

/// [`enter`], if no window is open: a request that left background mode opened none.
pub(crate) fn enter_without_window(cx: &mut App) {
    if cx.windows().is_empty() {
        enter(cx);
    }
}

/// A window is asked for or opens: back to normal priority, and the GPU device starts again if it
/// was let go, so it is ready or nearly so by the time the window is made. Caches refill as the
/// window asks for them. Any thread, as early as the request is known.
pub(crate) fn leave() {
    crate::update_quiet::window_wanted();
    crate::platform::sys::prepare_gpu();
    crate::child_hosts::menu_host_window_wanted();
    if RESIDENT.swap(false, Ordering::AcqRel) {
        crate::platform::sys::set_background_priority(false);
        log::info!("window wanted: normal priority");
    }
}

/// Whether Arke is in background mode (tests).
#[cfg(test)]
pub(crate) fn is_resident() -> bool {
    RESIDENT.load(Ordering::Acquire)
}

/// Telling the renderer the GPU isn't needed while no window is open ([`release_gpu_when_idle`]).
#[derive(Default)]
struct GpuRelease {
    /// Follows the file operations that still run with no window, to tell it once they are done.
    waiting: Option<Subscription>,
    /// Tests: how many times the renderer was told.
    #[cfg(test)]
    released: usize,
}

impl Global for GpuRelease {}

/// No window is open: once no file operation runs either, the renderer is told the GPU isn't
/// needed. One that needs the user (a conflict, a failure) opens a window, which finds the device
/// as before while they run. Waits on the operations' own changes (each one ending updates the
/// operation center), not on a clock. The renderer lets the device go once the last window is torn
/// down and the user is away (`gpui_windows::release_gpu_when_idle`), and makes it again when the
/// user comes back or a window is asked for.
fn release_gpu_when_idle(cx: &mut App) {
    if !RESIDENT.load(Ordering::Acquire) || !cx.windows().is_empty() {
        // A window was asked for or opened meanwhile.
        stop_waiting(cx);
        return;
    }
    if crate::update_quiet::ops_running(cx) {
        let waiting = cx
            .try_global::<GpuRelease>()
            .is_some_and(|state| state.waiting.is_some());
        if !waiting {
            log::info!("no window open: the GPU goes once the file operations are done");
            let watch = cx.observe_global::<OpCenter>(release_gpu_when_idle);
            cx.default_global::<GpuRelease>().waiting = Some(watch);
        }
        return;
    }
    stop_waiting(cx);
    #[cfg(test)]
    {
        cx.default_global::<GpuRelease>().released += 1;
    }
    crate::platform::sys::release_gpu();
    // The menu processes follow the same rule: ended while the user is away, not merely while no
    // window is open (a window opened from the tray with the user there would wait for a host).
    crate::child_hosts::menu_host_no_window_needed();
}

fn stop_waiting(cx: &mut App) {
    let waiting = cx
        .try_global::<GpuRelease>()
        .is_some_and(|state| state.waiting.is_some());
    if waiting {
        cx.default_global::<GpuRelease>().waiting = None;
    }
}

/// Tests: how many times the renderer was told the GPU isn't needed, and whether that waits for
/// file operations to end.
#[cfg(test)]
pub(crate) fn gpu_release_for_test(cx: &App) -> (usize, bool) {
    cx.try_global::<GpuRelease>().map_or((0, false), |state| {
        (state.released, state.waiting.is_some())
    })
}
