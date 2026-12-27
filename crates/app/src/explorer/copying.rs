// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Files on their way to the clipboard.
//!
//! A copy is put on the clipboard off the UI thread, and that can take a while (another program
//! holds the clipboard, a server's items). Until it is there the clipboard still has what was
//! copied before it, so a paste in Arke meanwhile waits for the copy instead of taking that. Of
//! two copies the later one always ends up on the clipboard.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gpui::{App, Context, Global, WeakEntity};
use parking_lot::Mutex;

use super::{AppEvent, Explorer, spawn_thread};
use crate::shell::ClipboardFiles;

/// The copies not on the clipboard yet, in every window, and the pastes waiting for them.
#[derive(Default)]
struct Copying {
    running: usize,
    /// The view each paste was asked in, and the folder it goes to.
    pastes: Vec<(WeakEntity<Explorer>, PathBuf)>,
}

impl Global for Copying {}

/// The number of the newest copy put on the clipboard; held while one is, so they go one by one.
static NEWEST: Mutex<u64> = Mutex::new(0);

impl Explorer {
    /// Puts `files`, `names` of which are in the folder `parent`, on the clipboard.
    pub(super) fn set_clipboard(
        &self,
        files: ClipboardFiles,
        parent: PathBuf,
        names: HashSet<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let copy = NEXT.fetch_add(1, Ordering::Relaxed);
        cx.default_global::<Copying>().running += 1;
        let (done, finished) = flume::bounded(1);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("clipboard", move || {
            let mut newest = NEWEST.lock();
            if *newest > copy {
                // Copied again since, and that is on the clipboard already.
                let _ = done.send(true);
                return;
            }
            *newest = copy;
            let started = Instant::now();
            let result = shell.set_clipboard_files(&files);
            drop(newest);
            let (cut, count) = (files.cut, files.paths.len());
            log::info!(
                "clipboard: {count} items {}, {:.1} ms",
                if cut { "cut" } else { "copied" },
                started.elapsed().as_secs_f64() * 1000.
            );
            let set = result.is_ok();
            let _ = tx.send(AppEvent::ClipboardSet {
                result,
                cut,
                count,
                parent,
                names,
            });
            let _ = done.send(set);
        });
        // Not through the view's events: it may be closed before the copy is done.
        cx.spawn(async move |_, cx| {
            let set = finished.recv_async().await.unwrap_or(false);
            cx.update(|cx| copy_finished(set, cx));
        })
        .detach();
        cx.notify();
    }

    /// Leaves a paste into `dest` for when the copies under way are on the clipboard. `false`
    /// when there are none: paste now.
    pub(super) fn paste_after_copying(dest: &std::path::Path, cx: &mut Context<Self>) -> bool {
        if cx.try_global::<Copying>().is_none_or(|c| c.running == 0) {
            return false;
        }
        log::info!("clipboard: the paste waits for the copy before it");
        let view = cx.weak_entity();
        cx.global_mut::<Copying>()
            .pastes
            .push((view, dest.to_path_buf()));
        true
    }
}

/// A copy is on the clipboard, or could not be put there (`set` is false). After the last one
/// the pastes that waited go on, unless it failed: the clipboard has something else then.
fn copy_finished(set: bool, cx: &mut App) {
    let copying = cx.default_global::<Copying>();
    copying.running = copying.running.saturating_sub(1);
    if copying.running > 0 {
        return;
    }
    let pastes = std::mem::take(&mut copying.pastes);
    if !set {
        return;
    }
    for (view, dest) in pastes {
        // A view closed meanwhile pastes nothing.
        let _ = view.update(cx, |view, cx| view.paste_into(dest, cx));
    }
}
