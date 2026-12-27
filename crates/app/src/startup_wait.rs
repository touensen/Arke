// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How long startup waits for the files it reads in the background (settings, the folder views):
//! until the first window's graphics devices exist, which the window waits for anyway, and no
//! longer. A file that is there by then is applied before the first window opens (its saved size,
//! tabs and language); a slow one (`%APPDATA%` on a network) doesn't hold the window up past the
//! devices: it is applied when it arrives.
//!
//! The devices are made on a thread of their own from before the app starts
//! (`third_party/gpui-pre-windows/src/directx_devices.rs`), so the read overlaps them.

use std::sync::OnceLock;

/// A channel that closes when the devices made ahead are there; `None` when none are being made
/// (a test, a start without a desktop, another platform). Made on first use, which is after the
/// platform started making the devices.
fn devices_ready() -> Option<&'static flume::Receiver<()>> {
    static READY: OnceLock<Option<flume::Receiver<()>>> = OnceLock::new();
    READY
        .get_or_init(|| {
            let (closed_when_ready, ready) = flume::bounded::<()>(0);
            // The closure holds the sender; dropping it closes the channel for every waiter.
            crate::platform::sys::when_devices_ready(move || drop(closed_when_ready))
                .then_some(ready)
        })
        .as_ref()
}

/// Waits for `file`'s result until the first window's devices are ready; `None` if they were
/// first (or the read thread ended without a result).
pub(crate) fn for_read<T: 'static>(file: &flume::Receiver<T>) -> Option<T> {
    let Some(ready) = devices_ready() else {
        return without_devices(file);
    };
    let first = flume::Selector::new()
        .recv(file, Result::ok)
        .recv(ready, |_| None)
        .wait();
    // The devices may have come as the read finished: take a result that is there.
    first.or_else(|| file.try_recv().ok())
}

/// No devices are made ahead, so there is nothing to wait for but the read itself.
#[cfg(windows)]
fn without_devices<T: 'static>(file: &flume::Receiver<T>) -> Option<T> {
    // A test or a start without a desktop reads from a local folder.
    file.recv().ok()
}

/// Other platforms tell nothing of when their first window can open, so the wait has a limit
/// (the reads are done in 1-2 ms on a local disk; this only keeps a slow `$HOME` from holding up
/// the first window).
#[cfg(not(windows))]
fn without_devices<T: 'static>(file: &flume::Receiver<T>) -> Option<T> {
    const NO_DEVICE_EVENT: std::time::Duration = std::time::Duration::from_millis(60);
    file.recv_timeout(NO_DEVICE_EVENT).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_that_is_there_is_taken() {
        let (tx, rx) = flume::bounded(1);
        tx.send(7).unwrap();
        assert_eq!(for_read(&rx), Some(7));
    }

    #[test]
    fn a_result_that_comes_while_waiting_is_taken() {
        let (tx, rx) = flume::bounded(1);
        let sender = std::thread::spawn(move || tx.send("late").unwrap());
        assert_eq!(for_read(&rx), Some("late"));
        sender.join().unwrap();
    }

    #[test]
    fn a_read_thread_that_ended_without_a_result_is_no_result() {
        let (tx, rx) = flume::bounded::<u8>(1);
        drop(tx);
        assert_eq!(for_read(&rx), None);
    }
}
