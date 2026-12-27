// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Cancelling the I/O a cancelled operation is stuck in. A cancel is only looked at between two
//! reads or writes, so one that never returns (a network drive gone quiet, a cloud drive's driver
//! waiting on its server) kept the operation, and the queue behind it, "stopping" for as long as
//! it took: a minute, or for good. Once an operation is cancelled, each thread doing its I/O has
//! the synchronous I/O it waits on cancelled (`CancelSynchronousIo`), at once and again every
//! [`AGAIN`] until the operation returns. A driver that takes cancels then lets go; one that
//! doesn't keeps the thread, and the app lets go of the job instead (`op_center.rs`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};

/// How often the cancel is looked at while an operation runs.
const LOOK: Duration = Duration::from_millis(100);
/// How often stuck I/O is cancelled again once cancelled: a thread may start another read.
const AGAIN: Duration = Duration::from_millis(500);

/// The threads doing an operation's I/O, each by a handle of its own.
#[derive(Default)]
pub(crate) struct IoThreads(Mutex<Vec<isize>>);

/// The calling thread's place in [`IoThreads`], until dropped.
pub(crate) struct Entered<'a> {
    threads: &'a IoThreads,
    handle: isize,
}

impl IoThreads {
    /// Counts the calling thread among them until the guard drops. `None` when its handle can't
    /// be had (then its I/O isn't cancelled).
    pub(crate) fn enter(&self) -> Option<Entered<'_>> {
        let mut handle = HANDLE::default();
        // SAFETY: plain call; a pseudo handle, valid in this process.
        let process = unsafe { GetCurrentProcess() };
        // SAFETY: plain call; a pseudo handle, valid on this thread.
        let thread = unsafe { GetCurrentThread() };
        // SAFETY: the pseudo handles are this process's and this thread's; the new handle is
        // closed when the guard drops.
        let duplicated = unsafe {
            DuplicateHandle(
                process,
                thread,
                process,
                &raw mut handle,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if let Err(err) = duplicated {
            log::debug!("stuck I/O: no handle of this thread: {err}");
            return None;
        }
        self.0.lock().push(handle.0 as isize);
        Some(Entered {
            threads: self,
            handle: handle.0 as isize,
        })
    }

    /// Cancels the synchronous I/O each thread waits on; how many had some.
    fn cancel(&self) -> usize {
        self.0
            .lock()
            .iter()
            // SAFETY: each handle is a thread's, open while it is listed (closed only after it
            // is taken off, under the same lock).
            .filter(|&&handle| unsafe { CancelSynchronousIo(HANDLE(handle as *mut _)) }.is_ok())
            .count()
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.threads.0.lock().retain(|&h| h != self.handle);
        // SAFETY: duplicated in `enter`, closed once, here, after it is off the list.
        let _ = unsafe { CloseHandle(HANDLE(self.handle as *mut _)) };
    }
}

/// Runs `work` while watching `cancel`: once it is set, the I/O `threads` wait on is cancelled,
/// at once and every [`AGAIN`] until `work` returns.
pub(crate) fn watch<R>(cancel: &AtomicBool, threads: &IoThreads, work: impl FnOnce() -> R) -> R {
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watcher = std::thread::Builder::new()
            .name("stuck io".into())
            .spawn_scoped(scope, || look_out(cancel, threads, &done));
        let result = work();
        done.store(true, Ordering::Relaxed);
        if let Ok(watcher) = watcher {
            watcher.thread().unpark();
        }
        result
    })
}

/// [`watch`]'s watcher: until `done`.
fn look_out(cancel: &AtomicBool, threads: &IoThreads, done: &AtomicBool) {
    let mut cutter = Cutter::default();
    while !done.load(Ordering::Relaxed) {
        std::thread::park_timeout(LOOK);
        cutter.look(cancel, threads);
    }
}

/// One watcher's cancelling of stuck I/O, looked at every [`LOOK`] or so (`watch`, and the copy
/// engine's watch in `fileops/engine.rs`).
#[derive(Default)]
pub(crate) struct Cutter {
    last: Option<Instant>,
    told: bool,
}

impl Cutter {
    /// How often [`Self::look`] wants to be called.
    pub(crate) const EVERY: Duration = LOOK;

    /// Once `cancel` is set, cancels the I/O `threads` wait on, at most every [`AGAIN`].
    pub(crate) fn look(&mut self, cancel: &AtomicBool, threads: &IoThreads) {
        if !cancel.load(Ordering::Relaxed) || self.last.is_some_and(|at| at.elapsed() < AGAIN) {
            return;
        }
        self.last = Some(Instant::now());
        let stuck = threads.cancel();
        if stuck > 0 && !std::mem::replace(&mut self.told, true) {
            log::info!(
                "stuck I/O: cancelled what {stuck} thread(s) of a cancelled operation wait on"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    /// A thread stuck in a read that never returns (a pipe nobody writes to) is let go once the
    /// operation is cancelled, and the operation returns.
    #[test]
    fn a_read_that_never_returns_is_cancelled_once_the_operation_is() {
        let (mut reader, writer) = std::io::pipe().unwrap();
        let cancel = AtomicBool::new(false);
        let threads = IoThreads::default();
        let started = Instant::now();
        let read = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::Relaxed);
            });
            watch(&cancel, &threads, || {
                let _entered = threads.enter();
                reader.read(&mut [0u8; 8])
            })
        });
        drop(writer);
        assert!(read.is_err(), "the read was cut short: {read:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(threads.0.lock().is_empty(), "the thread is off the list");
    }

    /// Without a cancel nothing is cut short.
    #[test]
    fn nothing_is_cancelled_without_a_cancel() {
        let cancel = AtomicBool::new(false);
        let threads = IoThreads::default();
        let value = watch(&cancel, &threads, || {
            let _entered = threads.enter();
            std::thread::sleep(Duration::from_millis(250));
            7
        });
        assert_eq!(value, 7);
    }
}
