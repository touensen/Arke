// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Network drives' free space, for their usage bar in the sidebar and on Home like a local
//! drive's (#939, #863).
//!
//! A server that doesn't answer can keep a free-space query waiting for as long as Windows gives
//! it (half a minute or more), so the drive list never asks a network drive itself. Each drive is
//! asked here on a thread of its own, after the list is in: one that takes longer than [`WAIT`] is
//! left without a bar this time, its read finishes by itself, and the drive isn't asked again until
//! it has.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long a network drive may take to say how full it is.
pub(crate) const WAIT: Duration = Duration::from_secs(3);

/// Drives whose last read took longer than [`WAIT`] and is still running: not asked again until
/// it ends, so a server that is down never has more than one thread waiting on it.
static SLOW: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

/// What reads one drive's free and total bytes (`Shell::disk_spaces` for one root).
pub(crate) type ReadSpace = Arc<dyn Fn(&Path) -> Option<(u64, u64)> + Send + Sync>;

/// Free and total bytes of each of `roots` that answers within `wait`, read by `read` on a
/// thread per drive. Runs on a background thread: it waits up to `wait`.
pub(crate) fn read_all(
    roots: &[PathBuf],
    read: &ReadSpace,
    wait: Duration,
) -> Vec<(PathBuf, (u64, u64))> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    let (tx, rx) = flume::unbounded::<(PathBuf, Option<(u64, u64)>)>();
    let mut pending: Vec<(PathBuf, Arc<AtomicBool>)> = Vec::new();
    for root in roots {
        if SLOW.lock().contains(root) || pending.iter().any(|(r, _)| r == root) {
            continue;
        }
        let done = Arc::new(AtomicBool::new(false));
        pending.push((root.clone(), Arc::clone(&done)));
        let (tx, read, root) = (tx.clone(), Arc::clone(read), root.clone());
        crate::explorer::spawn_thread("net-space", move || {
            let space = read(&root);
            {
                // Under the lock that marks it slow, so a read ending just as the wait runs out
                // doesn't stay marked.
                let mut slow = SLOW.lock();
                done.store(true, Ordering::Relaxed);
                slow.retain(|r| *r != root);
            }
            let _ = tx.send((root, space));
        });
    }
    drop(tx);
    let deadline = Instant::now() + wait;
    let mut out = Vec::new();
    while !pending.is_empty() {
        let Ok((root, space)) = rx.recv_deadline(deadline) else {
            break;
        };
        pending.retain(|(r, _)| *r != root);
        if let Some(space) = space {
            out.push((root, space));
        }
    }
    let mut slow = SLOW.lock();
    for (root, done) in pending {
        if !done.load(Ordering::Relaxed) && !slow.contains(&root) {
            log::info!(
                "{} didn't say its free space within {} s; not asked again until it does",
                root.display(),
                wait.as_secs()
            );
            slow.push(root);
        }
    }
    out
}

/// The network drives among `places`, whose free space [`read_all`] reads.
pub(crate) fn network_drives(places: &[crate::shell::Place]) -> Vec<PathBuf> {
    places
        .iter()
        .filter(|p| matches!(p.kind, crate::shell::PlaceKind::Drive { remote: true, .. }))
        .map(|p| p.path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drive that answers comes back; one that takes too long is left out, and isn't asked
    /// again while its read still runs; once it has ended, it is asked again.
    #[test]
    fn a_slow_drive_is_left_out_and_not_asked_twice() {
        let (release_tx, release_rx) = flume::bounded::<()>(1);
        let asked = Arc::new(parking_lot::Mutex::new(Vec::<PathBuf>::new()));
        let seen = Arc::clone(&asked);
        let read: ReadSpace = Arc::new(move |root: &Path| {
            let times = {
                let mut seen = seen.lock();
                seen.push(root.to_path_buf());
                seen.iter().filter(|r| r.as_path() == root).count()
            };
            if root == Path::new(r"Y:\") && times == 1 {
                // The server that doesn't answer the first time, until the test lets it.
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            }
            Some((1, 2))
        });
        let roots = [PathBuf::from(r"X:\"), PathBuf::from(r"Y:\")];
        let first = read_all(&roots, &read, Duration::from_millis(200));
        assert_eq!(first, [(PathBuf::from(r"X:\"), (1, 2))]);
        let again = read_all(&roots, &read, Duration::from_millis(200));
        assert_eq!(again, [(PathBuf::from(r"X:\"), (1, 2))]);
        assert_eq!(
            asked
                .lock()
                .iter()
                .filter(|r| r.as_path() == Path::new(r"Y:\"))
                .count(),
            1,
            "the slow drive is asked once while its read runs"
        );
        let _ = release_tx.send(());
        // Its read ends; then it is asked again.
        let deadline = Instant::now() + Duration::from_secs(10);
        while SLOW.lock().iter().any(|r| r.as_path() == Path::new(r"Y:\")) {
            assert!(Instant::now() < deadline, "the slow read never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        let later = read_all(&roots, &read, Duration::from_secs(5));
        assert_eq!(later.len(), 2, "{later:?}");
    }
}
