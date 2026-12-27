// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The system's word that memory is short, for the parts of Arke that can give some back.
//!
//! [`on_low_memory`] registers a listener. The first one starts a thread of its own that waits for
//! the system's low-memory signal (Windows: `CreateMemoryResourceNotification`); every listener
//! is called, on that thread, each time memory runs short, and once more only after memory was
//! plentiful again in between. Nothing is polled. A listener must be quick and must not block:
//! it hands the work to the thread that owns what is to be freed (the UI thread, usually; the
//! app's `low_memory` module does that for its callers). Where the system has no such signal
//! nothing is ever called.
//!
//! [`release_heap_pages`] is the other half: after caches were dropped, it returns the heap's
//! free pages to the system, so the drop shows in the process's private memory.

use parking_lot::Mutex;

type Listener = Box<dyn Fn() + Send + Sync>;

/// Everyone who asked to hear about low memory.
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// Calls `listener`, on a thread of the watcher's, each time the system is short of memory.
///
/// Listeners live as long as the process. The watcher starts with the first call.
pub fn on_low_memory(listener: impl Fn() + Send + Sync + 'static) {
    LISTENERS.lock().push(Box::new(listener));
    start_watch();
}

/// Tells every listener that memory is short. What the watcher thread calls; also how tests
/// stand in for the system.
pub fn signal_low_memory() {
    for listener in LISTENERS.lock().iter() {
        listener();
    }
}

/// Starts the watcher thread once.
#[cfg(windows)]
fn start_watch() {
    use std::sync::Once;
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        crate::spawn_thread("low-memory-watch", || {
            crate::windows::memory::run_low_memory_watch(signal_low_memory);
        });
    });
}

/// No signal to wait for on this system.
#[cfg(not(windows))]
const fn start_watch() {}

/// Returns the free pages of the process's heaps to the system (Windows:
/// `HeapSetInformation(HeapOptimizeResources)`). Memory in use is untouched, and later
/// allocations map pages again, so call it when something big was just freed and nothing
/// is about to ask for it back. Does nothing where the system has no such call.
pub fn release_heap_pages() {
    #[cfg(windows)]
    crate::windows::memory::release_heap_pages();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn a_low_memory_signal_reaches_every_listener() {
        let heard = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let heard = Arc::clone(&heard);
            on_low_memory(move || {
                heard.fetch_add(1, Ordering::SeqCst);
            });
        }
        // The system may have signalled too, so at least this one signal is counted by both.
        let before = heard.load(Ordering::SeqCst);
        signal_low_memory();
        assert!(heard.load(Ordering::SeqCst) >= before + 2);
    }

    #[test]
    fn giving_heap_pages_back_is_harmless() {
        let kept = vec![1u8; 1 << 16];
        release_heap_pages();
        assert_eq!(kept.len(), 1 << 16);
    }
}
