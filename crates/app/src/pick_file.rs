// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Windows "Open" dialog for one file, shared by everything that lets the user choose one (the
//! settings' Browse buttons, a key file, a favorite's icon).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, Window};

use crate::shell::{PickRequest, Shell, window_ref};

/// Shows it for `request`, owned by `window`, on a background thread (in its own process), and
/// calls `picked` with the file when it closes with one.
pub(crate) fn pick_file<T: 'static>(
    shell: &Arc<dyn Shell>,
    request: PickRequest,
    window: &Window,
    cx: &Context<T>,
    picked: impl FnOnce(&mut T, PathBuf, &mut Context<T>) + 'static,
) {
    let shell = Arc::clone(shell);
    let owner = window_ref(window);
    let (tx, rx) = flume::bounded(1);
    crate::platform::spawn_thread("pick-file", move || {
        let _ = tx.send(shell.pick_file(&request, owner));
    });
    cx.spawn(async move |this, cx| match rx.recv_async().await {
        Ok(Ok(Some(path))) => {
            let _ = this.update(cx, |this, cx| picked(this, path, cx));
        }
        Ok(Err(err)) => log::warn!("file dialog failed: {err}"),
        _ => {}
    })
    .detach();
}
