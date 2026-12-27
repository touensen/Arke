// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Virtual files of archives that can't be read one by one in little time (see
//! [`super::RemoteItems`]): a solid 7z would be decoded from its start for each of them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_core::archive::ExtractProgress;
use arke_core::archive_path::ArchivePath;
use arke_core::archive_service::{Archives, Job, TakeError};
use arke_remote::{RemoteError, Remotes, TransferSink};
use parking_lot::{Condvar, Mutex};

use super::unpack::as_remote;
use super::{StageGuard, stage_dir};

/// How long an unpacking goes on when no program reads any of it: between two files it isn't long.
const UNREAD: Duration = Duration::from_secs(10);

/// One pass over the archives the files are in. Each is ready as it comes out, so a program gets
/// the first ones while the others are still being decoded. Stopped, and its files deleted, when
/// this is dropped.
pub(super) struct Unpacking {
    shared: Arc<Shared>,
    folder: PathBuf,
    /// The folder goes once this and the thread that fills it are done.
    _guard: Arc<StageGuard>,
}

struct Shared {
    now: Mutex<Now>,
    news: Condvar,
    cancel: AtomicBool,
}

struct Now {
    /// The numbers of the files that are there.
    ready: HashSet<usize>,
    end: Option<Result<(), TakeError>>,
    /// How many are being read by a program, or waited for.
    readers: usize,
    /// When the last one was done.
    left: Instant,
}

/// A file being read by a program.
struct Reader<'a>(&'a Shared);

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        let mut now = self.0.now.lock();
        now.readers -= 1;
        now.left = Instant::now();
    }
}

impl Drop for Unpacking {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
}

impl Unpacking {
    /// Starts taking out `files`, each with its number, into a new staging folder.
    pub(super) fn start(
        archives: &Arc<Archives>,
        remotes: &Remotes,
        files: &[(usize, ArchivePath)],
    ) -> std::io::Result<Self> {
        let folder = stage_dir(remotes)?;
        let guard = Arc::new(StageGuard(Some(folder.clone())));
        let shared = Arc::new(Shared {
            now: Mutex::new(Now {
                ready: HashSet::new(),
                end: None,
                readers: 0,
                left: Instant::now(),
            }),
            news: Condvar::new(),
            cancel: AtomicBool::new(false),
        });
        let items: Vec<(ArchivePath, PathBuf)> = files
            .iter()
            .map(|(n, place)| (place.clone(), folder.join(n.to_string())))
            .collect();
        let (archives, told) = (Arc::clone(archives), Arc::clone(&shared));
        let filling = Arc::clone(&guard);
        crate::platform::spawn_thread("archive-unpack", move || {
            let placed = |path: &Path| {
                let name = path.file_name().and_then(|name| name.to_str());
                let n: Option<usize> = name.and_then(|name| name.parse().ok());
                told.now.lock().ready.extend(n);
                told.news.notify_all();
            };
            let progress = |_: ExtractProgress| told.stop_if_unread();
            let job = Job {
                cancel: &told.cancel,
                progress: &progress,
                ask: false,
                workers: 1,
            };
            let end = archives.take_out(&items, &placed, &job).map(drop);
            told.now.lock().end = Some(end);
            told.news.notify_all();
            drop(filling);
        });
        Ok(Self {
            shared,
            folder,
            _guard: guard,
        })
    }

    /// Whether it stopped because nobody read: what is asked for now takes another one.
    pub(super) fn given_up(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    /// Hands file `n` to `out` once it is there.
    pub(super) fn read(
        &self,
        n: usize,
        out: &mut (dyn std::io::Write + Send),
        sink: &dyn TransferSink,
    ) -> Result<(), RemoteError> {
        use std::io::Read as _;
        self.shared.now.lock().readers += 1;
        let _reader = Reader(&self.shared);
        self.shared.wait(n, sink)?;
        let mut file = std::fs::File::open(self.folder.join(n.to_string()))?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let read = file.read(&mut buf)?;
            if read == 0 {
                return Ok(());
            }
            out.write_all(&buf[..read])?;
            sink.add_bytes(read as u64);
        }
    }
}

impl Shared {
    fn stop_if_unread(&self) {
        let now = self.now.lock();
        if now.readers == 0 && now.left.elapsed() > UNREAD {
            self.cancel.store(true, Ordering::Relaxed);
        }
        drop(now);
    }

    /// Waits until file `n` is there.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the wait gives the lock back, and nothing here takes long"
    )]
    fn wait(&self, n: usize, sink: &dyn TransferSink) -> Result<(), RemoteError> {
        /// How often a reader looks whether its program still wants the file.
        const LOOK: Duration = Duration::from_millis(50);
        let mut now = self.now.lock();
        loop {
            if now.ready.contains(&n) {
                return Ok(());
            }
            match &now.end {
                Some(Ok(())) => return Err(RemoteError::NotFound),
                Some(Err(error)) => return Err(as_remote(error.clone())),
                None => {}
            }
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            self.news.wait_for(&mut now, LOOK);
        }
    }
}
