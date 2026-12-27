// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The system clipboard on Linux, through GPUI's (X11 or Wayland), in the formats of
//! `arke_platform::linux::clipboard`.
//!
//! GPUI's clipboard belongs to the UI thread: it is reached through `App`, and on Wayland only a
//! program with the focus may take it, with the serial of an input event only the UI thread
//! knows. The [`Shell`](crate::shell::Shell) asks from background threads, with no `App`. So
//! [`serve`] starts a task on the UI thread that runs the jobs other threads send it over a
//! channel ([`on_ui`]); the asking thread waits for the answer. Reading another program's data
//! waits on that program (GPUI's text paste does the same, up to 4 s when it doesn't answer).
//!
//! What the UI thread itself asks (the sequence number, whether files can be pasted) must not
//! wait: it is answered from a [`Snapshot`] of the change count and the offered types, which
//! every job brings up to date. GPUI tells no one when another program copies, so each such
//! question also asks the task to look again (one request at a time), and the windows are
//! redrawn when the clipboard had changed: a Paste row is right from the frame after.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

use arke_platform::linux::clipboard as formats;
use gpui::App;
use parking_lot::Mutex;

use crate::shell::{ClipboardData, ClipboardFiles, ShellError};

/// Work for the UI thread, with the app.
type Job = Box<dyn FnOnce(&mut App) + Send>;

/// The clipboard's change count and the MIME types it is offered in, as last seen on the UI
/// thread.
struct Snapshot {
    seq: u32,
    types: Vec<String>,
}

/// Where jobs go, once [`serve`] has started the task.
static JOBS: OnceLock<flume::Sender<Job>> = OnceLock::new();
/// The UI thread, which can't wait for its own jobs.
static UI_THREAD: OnceLock<ThreadId> = OnceLock::new();
static SNAPSHOT: Mutex<Snapshot> = parking_lot::const_mutex(Snapshot {
    seq: 0,
    types: Vec::new(),
});
/// A look at the clipboard is queued and not run yet.
static LOOK_ASKED: AtomicBool = AtomicBool::new(false);

/// How long a background thread waits for the UI thread to run its job: past it, the UI thread
/// is taken as stuck and the clipboard as busy.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// Starts running the clipboard's jobs on the UI thread. Called there; only the first call does
/// anything.
pub(crate) fn serve(cx: &mut App) {
    let (tx, rx) = flume::unbounded::<Job>();
    if JOBS.set(tx).is_err() {
        return;
    }
    let _ = UI_THREAD.set(std::thread::current().id());
    look(cx, true);
    cx.spawn(async move |cx| {
        while let Ok(job) = rx.recv_async().await {
            cx.update(|cx| {
                job(cx);
                look(cx, false);
            });
        }
    })
    .detach();
}

/// Brings the snapshot up to date (the types only when the change count moved, unless `always`);
/// redraws the windows when the clipboard changed. UI thread.
fn look(cx: &mut App, always: bool) {
    LOOK_ASKED.store(false, Ordering::Release);
    let seq = cx.clipboard_change_count();
    if !always && SNAPSHOT.lock().seq == seq {
        return;
    }
    // Asked outside the lock: on X11 it asks the X server.
    let types = cx.clipboard_mime_types();
    let changed = {
        let mut snapshot = SNAPSHOT.lock();
        let changed = snapshot.seq != seq || snapshot.types != types;
        *snapshot = Snapshot { seq, types };
        changed
    };
    if changed {
        cx.refresh_windows();
    }
}

/// Asks the UI thread to look at the clipboard again, unless that is asked already.
fn ask_to_look() {
    let Some(jobs) = JOBS.get() else {
        return;
    };
    if !LOOK_ASKED.swap(true, Ordering::AcqRel) {
        // The job itself does nothing: every job ends with a look.
        let _ = jobs.send(Box::new(|_: &mut App| {}));
    }
}

/// Runs `job` on the UI thread and waits for its answer. Fails as busy when the task isn't
/// running (headless, or the app is shutting down), when called on the UI thread itself (it
/// would wait for itself), or when no answer comes in time.
fn on_ui<R: Send + 'static>(
    job: impl FnOnce(&mut App) -> R + Send + 'static,
) -> Result<R, ShellError> {
    let jobs = JOBS.get().ok_or(ShellError::ClipboardBusy)?;
    if UI_THREAD.get() == Some(&std::thread::current().id()) {
        log::warn!("clipboard: asked on the UI thread, which can't wait for itself");
        return Err(ShellError::ClipboardBusy);
    }
    let (tx, rx) = flume::bounded(1);
    jobs.send(Box::new(move |cx: &mut App| {
        let _ = tx.send(job(cx));
    }))
    .map_err(|err| {
        log::warn!("clipboard: the UI thread takes no jobs: {err}");
        ShellError::ClipboardBusy
    })?;
    rx.recv_timeout(ANSWER_TIMEOUT).map_err(|err| {
        log::warn!("clipboard: no answer from the UI thread: {err}");
        ShellError::ClipboardBusy
    })
}

/// Takes the clipboard with `data` (MIME types and their bytes); returns the change count after.
fn write(data: Vec<(String, Vec<u8>)>) -> Result<u32, ShellError> {
    on_ui(move |cx| {
        cx.write_mime_types_to_clipboard(data)
            .map(|()| cx.clipboard_change_count())
    })?
    .map_err(|err| {
        log::info!("clipboard: not taken: {err}");
        ShellError::ClipboardBusy
    })
}

/// Puts `files` on the clipboard, cut or copied, in the formats of the file managers; returns
/// the sequence number after it.
pub(crate) fn set_files(files: &ClipboardFiles) -> Result<u32, ShellError> {
    if files.paths.is_empty() {
        return Err(ShellError::ClipboardEmpty);
    }
    write(formats::encode_files(files))
}

/// Puts `text` on the clipboard.
pub(crate) fn set_text(text: &str) -> Result<(), ShellError> {
    write(formats::encode_text(text)).map(|_| ())
}

/// The files on the clipboard and its sequence number when read; `None` when it holds none.
pub(crate) fn files() -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
    on_ui(|cx| {
        let seq = cx.clipboard_change_count();
        let types = cx.clipboard_mime_types();
        formats::read_files(&types, |t| cx.read_mime_type_from_clipboard(t)).map(|f| (f, seq))
    })
}

/// The picture or text on the clipboard; `None` when it holds neither.
pub(crate) fn data() -> Result<Option<ClipboardData>, ShellError> {
    on_ui(|cx| {
        let types = cx.clipboard_mime_types();
        formats::read_data(&types, |t| cx.read_mime_type_from_clipboard(t))
    })
}

/// Empties the clipboard if it still holds what it held at sequence number `seq` (cut files that
/// were moved): takes it with nothing on it, as a program can't take another's data away.
pub(crate) fn clear_if(seq: u32) {
    let cleared = on_ui(move |cx| {
        if cx.clipboard_change_count() != seq {
            return Ok(());
        }
        cx.write_mime_types_to_clipboard(Vec::new())
    });
    if let Ok(Err(err)) = cleared {
        // The moved files stay on the clipboard; a paste of them finds nothing to move.
        log::debug!("clipboard: clearing it failed: {err}");
    }
}

/// The clipboard's sequence number, which changes with its content. Doesn't wait: any thread.
pub(crate) fn seq() -> u32 {
    ask_to_look();
    SNAPSHOT.lock().seq
}

/// Whether the clipboard offers files. The types only, without waiting: any thread.
pub(crate) fn has_files() -> bool {
    ask_to_look();
    formats::offers_files(&SNAPSHOT.lock().types)
}

/// Whether the clipboard offers a picture or text. The types only, without waiting: any thread.
pub(crate) fn has_data() -> bool {
    ask_to_look();
    formats::offers_data(&SNAPSHOT.lock().types)
}
