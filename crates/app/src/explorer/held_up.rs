// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A folder that is slow to open says why, when its place knows ([`arke_core::fs::Fs::held_up`]):
//! a phone whose driver is reading everything on it again says so in the status row, instead of
//! only "Loading" for minutes and then an error. The tab can be left meanwhile, and leaving it
//! gives up on the folder ([`arke_core::fs::Fs::give_up`]), so what only looked at it can be
//! withdrawn; nothing else in Arke waits for it.
//!
//! Every place goes through here: one that learns to tell why it waits (a network share, say)
//! only answers `held_up`. Nothing is asked until a listing has had no answer for [`ASK_AFTER`],
//! then every [`ASK_EVERY`] while it waits; the question is memory only, so a folder that opens
//! at once costs a timer and nothing else.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use arke_core::Gen;
use arke_core::fs::HeldUp;
use gpui::{Context, Task};
use rust_i18n::t;

use super::{Explorer, spawn_thread};

/// How long a listing goes without an answer before its place is asked why.
const ASK_AFTER: Duration = Duration::from_secs(1);
/// How often it is asked again while the listing waits.
const ASK_EVERY: Duration = Duration::from_millis(500);

/// What holds up the folder being opened.
#[derive(Default)]
pub(crate) struct HeldUpWatch {
    /// As its place said last; `None` when nothing is known to hold it up.
    why: Option<HeldUp>,
    /// The folder, while it is held up: given up on when the tab leaves it.
    path: Option<PathBuf>,
    /// Asks while the listing waits.
    task: Option<Task<()>>,
}

impl Explorer {
    /// Watches the listing of `generation` at `path`, just asked for: says what holds it up once
    /// its place knows. A folder left while it was held up is given up on first.
    pub(super) fn watch_held_up(&mut self, generation: Gen, path: PathBuf, cx: &mut Context<Self>) {
        if self.held_up.path.as_ref() != Some(&path) {
            self.give_up_if_held_up();
        }
        let fs = Arc::clone(&self.services.fs);
        self.held_up.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ASK_AFTER).await;
            loop {
                let waiting = this
                    .update(cx, |this, cx| {
                        let waiting = this
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.generation == generation);
                        let why = if waiting { fs.held_up(&path) } else { None };
                        if this.held_up.why != why {
                            this.held_up.why = why;
                            this.held_up.path = why.map(|_| path.clone());
                            cx.notify();
                        }
                        waiting
                    })
                    .unwrap_or(false);
                if !waiting {
                    break;
                }
                cx.background_executor().timer(ASK_EVERY).await;
            }
        }));
    }

    /// The tab leaves (or closes on) a folder that is held up: its place is told nobody waits for
    /// it any more, on a thread of its own as it may take a moment.
    pub(super) fn give_up_if_held_up(&mut self) {
        self.held_up.why = None;
        if let Some(path) = self.held_up.path.take() {
            let fs = Arc::clone(&self.services.fs);
            spawn_thread("give-up", move || fs.give_up(&path));
        }
    }

    /// What the status row says of what holds up the folder being opened.
    pub(crate) fn held_up_text(&self) -> Option<String> {
        self.pending.as_ref()?;
        self.held_up.why.map(|why| match why {
            HeldUp::DeviceRereading => t!("info.device_rereading").into_owned(),
        })
    }
}
