// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Asking something that may block (a disk, a server, the shell) from the UI thread.

use std::future::Future;

use crate::platform::spawn_thread;

/// Does `work` on a thread of its own, named `name`, and gives its answer: `None` when the thread
/// couldn't be started or failed. The work begins at once and goes on when the answer is no longer
/// waited for.
///
/// For what may wait on something outside of Arke; work that only computes goes to the background
/// executor, whose few threads must not be held up.
pub(crate) fn on_thread<R: Send + 'static, W: FnOnce() -> R + Send + 'static>(
    name: &str,
    work: W,
) -> impl Future<Output = Option<R>> + use<R, W> {
    let (tx, rx) = flume::bounded(1);
    spawn_thread(name, move || {
        let _ = tx.send(work());
    });
    async move { rx.recv_async().await.ok() }
}
