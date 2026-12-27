// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a refresh shows (#612): without it, F5 or the refresh button looked like nothing
//! happened when the folder hadn't changed.
//!
//! File Explorer's list blanks for a moment and is drawn again. Here the list fades back in from
//! blank over `motion::BASE` once the listing the refresh asked for has landed, so it says "this
//! is the folder as it is now", not "a refresh was asked for" (a slow share shows nothing new
//! until it answers). The fade is styled on the list in place ([`crate::motion::Cue::slide`]):
//! nothing is wrapped or mounted anew, and when no refresh just landed it costs nothing.
//!
//! With animations off nothing moves: the refresh button's icon takes the accent color for
//! [`TINT`] instead. Only a refresh the user asked for shows; the folder's own changes, relists
//! after an operation and settings changes don't.

use std::time::Duration;

use arke_core::Gen;
use gpui::{Context, Styled, Task, Window};

use super::Explorer;

/// How long the refresh button's icon keeps the accent color with animations off.
pub(crate) const TINT: Duration = Duration::from_millis(400);

/// A refresh on its way, and what shows once it lands.
#[derive(Default)]
pub(crate) struct RefreshFlash {
    /// The listing a refresh asked for: it shows when this generation's listing completes.
    awaited: Option<Gen>,
    /// Animations on: the list fades in from blank.
    cue: crate::motion::Cue,
    /// Animations off: the refresh button's icon is tinted, until the timer clears it.
    tinted: bool,
    tint_timer: Option<Task<()>>,
    /// Tests: how many times a refresh was shown.
    #[cfg(test)]
    shown: usize,
}

impl RefreshFlash {
    /// The list's root at the refresh's fade: blank to drawn over `motion::BASE` once a refresh
    /// landed, as it is otherwise.
    pub(super) fn list<E: Styled>(&self, el: E, window: &Window) -> E {
        self.cue.slide(el, window, crate::motion::ease_out, 0., 0.)
    }
}

impl Explorer {
    /// A refresh the user asked for (F5, the button, the menu) was sent: its listing shows when it
    /// lands. Called after the listing was asked for, so the generation is the new one.
    pub(super) fn await_refresh_flash(&mut self) {
        self.refresh_flash.awaited = Some(self.dir_service.current_gen());
    }

    /// The listing for `generation` completed: the refresh waiting for it shows.
    pub(super) fn refresh_landed(&mut self, generation: Gen, cx: &mut Context<Self>) {
        if self.refresh_flash.awaited != Some(generation) {
            return;
        }
        self.refresh_flash.awaited = None;
        #[cfg(test)]
        {
            self.refresh_flash.shown += 1;
        }
        if crate::motion::enabled() {
            self.refresh_flash.cue.fire();
            cx.notify();
            return;
        }
        self.refresh_flash.tinted = true;
        self.refresh_flash.tint_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TINT).await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_flash.tinted = false;
                this.refresh_flash.tint_timer = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The refresh didn't land (the folder couldn't be listed): nothing shows for it.
    pub(super) fn refresh_failed(&mut self) {
        self.refresh_flash.awaited = None;
    }

    /// Whether the refresh button's icon is tinted now (animations off, a refresh just landed).
    pub(crate) const fn refresh_tinted(&self) -> bool {
        self.refresh_flash.tinted
    }

    /// Tests: how many refreshes were shown, and whether the list's fade is playing.
    #[cfg(test)]
    pub(crate) fn refresh_flash_for_test(&self) -> (usize, bool) {
        (
            self.refresh_flash.shown,
            self.refresh_flash.cue.progress().is_some(),
        )
    }
}
