// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folder watches in a browser. The files of a page change only by what Arke does with them, so
//! that is what the watches hear ([`changed`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::fs::{WatchCallback, WatchEvent};
use crate::watches::Armed;

/// With more changes than this a folder is listed again instead.
const MANY: usize = 200;

struct Watch {
    id: u64,
    folder: PathBuf,
    tree: bool,
    on_event: Arc<WatchCallback>,
}

static WATCHES: Mutex<Vec<Watch>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

/// A watch, until it is dropped.
struct Told(u64);

impl Drop for Told {
    fn drop(&mut self) {
        WATCHES.lock().retain(|watch| watch.id != self.0);
    }
}

impl Armed for Told {
    fn close(self: Box<Self>) {}
}

/// Watches `folder`; never fails, unlike the other systems' watchers.
pub(crate) fn arm_watcher(
    folder: &Path,
    mode: notify::RecursiveMode,
    on_event: Arc<WatchCallback>,
) -> io::Result<Box<dyn Armed>> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    WATCHES.lock().push(Watch {
        id,
        folder: folder.to_path_buf(),
        tree: mode == notify::RecursiveMode::Recursive,
        on_event,
    });
    Ok(Box::new(Told(id)))
}

/// Something was made, changed or taken away at `paths`.
pub fn changed(paths: &[PathBuf]) {
    let mut heard = Vec::new();
    for watch in &*WATCHES.lock() {
        let inside: Vec<PathBuf> = (paths.iter())
            .filter(|path| {
                path.parent() == Some(&*watch.folder)
                    || (watch.tree && path.starts_with(&watch.folder))
            })
            .cloned()
            .collect();
        if !inside.is_empty() {
            heard.push((Arc::clone(&watch.on_event), inside));
        }
    }
    // Told without the lock: whoever hears of it may start or stop a watch.
    for (on_event, inside) in heard {
        on_event(if inside.len() > MANY {
            WatchEvent::Rescan
        } else {
            WatchEvent::Changed(inside)
        });
    }
}
