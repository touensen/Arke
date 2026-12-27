// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Items of a delete that don't fit the Recycle Bin (#1132): the user is asked about them before
//! anything of the delete moves, so a no leaves all of it.
//!
//! The platform layer weighs the items and asks through the job's progress
//! ([`OpProgress::ask_bin`]), on the job's own thread. [`listen`] answers it: the question goes to
//! the tab (`AppEvent::BinAsk`, drawn by `confirm.rs`) while the job waits. What fits is then
//! recycled by that job, and what the user agreed to delete permanently by a job of its own, once
//! the first is done (`ops.rs`), as for items on a drive without a Recycle Bin.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::AppEvent;
use super::conflicts::ask_user;
use crate::shell::{BinAnswer, BinQuestion, FileOp, OpProgress};

/// Items that don't fit which the question names, at most.
const NAMED: usize = 3;

/// The question of a delete, and where its answer goes.
pub(crate) struct Ask {
    pub(super) question: BinQuestion,
    /// The first few items that don't fit, with what they are, for their icons (`None`: gone or
    /// unreadable). Empty for a delete of one item, which the question names itself.
    pub(super) named: Vec<(PathBuf, Option<arke_core::Entry>)>,
    /// The job's progress: its Cancel in the operation center closes the dialog too.
    progress: Arc<OpProgress>,
    reply: flume::Sender<BinAnswer>,
}

impl Ask {
    /// The delete was cancelled meanwhile.
    pub(super) fn cancelled(&self) -> bool {
        self.progress.cancel.load(Ordering::Relaxed)
    }

    /// Answers the job, which may have stopped waiting.
    pub(super) fn answer(&self, answer: BinAnswer) {
        let _ = self.reply.send(answer);
    }
}

/// The answer a delete got, and the items it was about: those that don't fit.
pub(super) type Answered = (BinAnswer, Vec<PathBuf>);

/// Answers a running delete's question, until [`Self::answered`].
pub(super) struct Listening {
    progress: Arc<OpProgress>,
    got: Arc<parking_lot::Mutex<Option<Answered>>>,
}

/// Has the job of `op` with `progress` ask the user, through `asks`, about items that don't fit the
/// Recycle Bin, the first few by name (looked up with `fs`). Only a delete that goes there asks.
/// Background thread.
pub(super) fn listen(
    op: &FileOp,
    progress: &Arc<OpProgress>,
    asks: &flume::Sender<AppEvent>,
    fs: &Arc<dyn arke_core::Fs>,
) -> Listening {
    let listening = Listening {
        progress: Arc::clone(progress),
        got: Arc::default(),
    };
    if matches!(op, FileOp::Delete { recycle: true, .. }) {
        let (got, asks, fs) = (Arc::clone(&listening.got), asks.clone(), Arc::clone(fs));
        // Weak: the progress holds this.
        let job = Arc::downgrade(progress);
        *progress.ask_bin.lock() = Some(Arc::new(move |question: BinQuestion| {
            let Some(progress) = job.upgrade() else {
                return BinAnswer::Cancel;
            };
            let over = question.over.clone();
            let named = if question.total > 1 { NAMED } else { 0 };
            let named = over
                .iter()
                .take(named)
                .map(|path| (path.clone(), fs.stat(path).ok()))
                .collect();
            let (reply, answer) = flume::bounded(1);
            let ask = AppEvent::BinAsk(Box::new(Ask {
                question,
                named,
                progress: Arc::clone(&progress),
                reply,
            }));
            let answer = ask_user(&asks, ask, &answer, &progress).unwrap_or(BinAnswer::Cancel);
            log::info!("recycle: {} don't fit the bin: {answer:?}", over.len());
            *got.lock() = Some((answer, over));
            answer
        }));
    }
    listening
}

impl Listening {
    /// Once the job is over: the answer it got, if it asked.
    pub(super) fn answered(self) -> Option<Answered> {
        // A finished job stays listed, with its progress.
        *self.progress.ask_bin.lock() = None;
        self.got.lock().take()
    }
}
