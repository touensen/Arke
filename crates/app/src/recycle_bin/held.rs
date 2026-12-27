// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Whether the Recycle Bin holds anything, which its icon in the sidebar shows (#2213).
//!
//! Followed for as long as Arke runs, through the watches the page uses ([`Outside`]): nothing is
//! read until one of the bins changes, and then only up to the first item.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use arke_core::fs::Fs;
use gpui::App;

use super::{BATCH_EVERY, Outside, follow_bins};
use crate::assets::Icon;
use crate::explorer::spawn_thread;
use crate::shell::Shell;

/// Whether any of the bins has an item.
#[derive(PartialEq, Eq)]
pub(crate) struct BinHeld(bool);

impl gpui::Global for BinHeld {}

/// The Recycle Bin's icon as it is now: with something in it, or empty (also until that is known).
pub(crate) fn bin_icon(cx: &App) -> Icon {
    if cx.try_global::<BinHeld>().is_some_and(|held| held.0) {
        Icon::TrashFull
    } else {
        Icon::Trash
    }
}

/// Keeps [`BinHeld`] up to date from now on.
pub(crate) fn follow_bin_held(shell: Arc<dyn Shell>, fs: Arc<dyn Fs>, cx: &App) {
    let (wake, changes) = flume::unbounded();
    let outside = Outside::new(fs, wake);
    cx.spawn(async move |cx| {
        loop {
            let (tell, told) = flume::bounded(1);
            let (shell, outside) = (Arc::clone(&shell), outside.clone());
            spawn_thread("bin-held", move || {
                // Watching first, so nothing that changes during the look is missed.
                follow_bins(&*shell, &outside, &AtomicBool::new(false));
                let _ = tell.send(shell.recycle_bin_holds_any());
            });
            // A look that failed leaves the icon as it was, until the next change.
            if let Ok(held) = told.recv_async().await {
                cx.update(|cx| {
                    if cx.try_global::<BinHeld>() != Some(&BinHeld(held)) {
                        cx.set_global(BinHeld(held));
                    }
                });
            }
            if changes.recv_async().await.is_err() {
                return;
            }
            // Many changes together (a big delete, emptying the bin) are looked at a few times a
            // second, not one by one.
            cx.background_executor().timer(BATCH_EVERY).await;
            while changes.try_recv().is_ok() {}
        }
    })
    .detach();
}
