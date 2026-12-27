// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drops of a program's placeholder folders (#699, #1373, #1615).
//!
//! A program that transfers files from a server can't hand them over as the drag starts, nor know
//! where they are let go. Some drag an empty folder of their own instead. A copy hook of theirs (a
//! shell extension the copy engine asks before it copies, moves or renames a folder) hears where
//! the shell copies that folder to, turns the copy down, and the program downloads there once the
//! drag is over: some read the hook's answer as soon as the drop returns, others wait a second for
//! it. Others watch the drives for a folder of that name to turn up. Either way the folder has to
//! go through the shell's copy engine, from where the program put it (the hook knows it by that
//! path), into the folder it was let go on, before the drop returns. Arke's own transfer, run after
//! the drop, told them nothing: they said they couldn't tell where it was dropped, and an empty
//! folder was left there.
//!
//! A drop is taken for one by what it carries, whatever program it comes from: nothing but empty
//! folders, at most [`MOST`], from a program that doesn't let shortcuts be made to them (File
//! Explorer and the desktop always do, so their drops never come here; `explorer/dnd.rs` asks).
//! They are copied, never moved whatever the keys, and a name taken in the folder gets a new one
//! rather than replacing anything. A folder no hook takes lands there empty, as in File Explorer.

#[cfg(test)]
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use arke_core::wide;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FO_COPY, FOF_NO_UI, FOF_RENAMEONCOLLISION, SHFILEOPSTRUCTW, SHFileOperationW,
};
use windows::core::PCWSTR;

use crate::shell::ShellError;

/// The most items a drop of placeholders holds (a program drags one).
const MOST: usize = 16;

/// How long the drop waits for the shell's copy. A copy hook only notes where the folder goes, so
/// it takes milliseconds; one that hangs mustn't hold Arke's window longer than this.
const PATIENCE: Duration = Duration::from_secs(10);

/// What `SHFileOperationW` answers when a copy hook cancelled the copy: `ERROR_CANCELLED`, and
/// the older `DE_OPCANCELLED`.
const CANCELLED: [i32; 2] = [1223, 0x75];

/// Copies of placeholders: what was copied, and into which folder.
#[cfg(test)]
type Copies = Vec<(Vec<PathBuf>, PathBuf)>;

#[cfg(test)]
thread_local! {
    /// Tests: the copies of placeholders asked for on this thread, while they are recorded instead
    /// of made.
    static RECORDED: RefCell<Option<Copies>> = const { RefCell::new(None) };
}

/// Tests: the copies of placeholders asked for on this thread are recorded instead of made, from
/// now on.
#[cfg(test)]
pub(crate) fn record_placeholder_copies() {
    RECORDED.with(|recorded| *recorded.borrow_mut() = Some(Vec::new()));
}

/// Tests: the copies of placeholders recorded on this thread since the last call.
#[cfg(test)]
pub(crate) fn take_placeholder_copies() -> Copies {
    RECORDED.with(|recorded| {
        recorded
            .borrow_mut()
            .as_mut()
            .map_or_default(std::mem::take)
    })
}

/// What the shell's copy of placeholders came to.
struct Copied {
    /// `SHFileOperationW`'s answer.
    code: i32,
    /// The engine says it skipped or cancelled something: a copy hook turned a folder down.
    aborted: bool,
    /// How many of the folders are in the folder they were let go on afterwards; a copy hook took
    /// the others.
    landed: usize,
}

/// What the thread that looks at a drop found, and did.
enum Looked {
    /// Not only empty folders: no placeholders.
    Other,
    /// Placeholders, whose copy a test records instead.
    Recorded,
    /// Placeholders, copied through the shell.
    Copied(Copied),
}

/// When the dropped `paths` are a program's placeholders (see the module docs), copies them into
/// `dest` through the shell's copy engine, and returns once that is done, at most [`PATIENCE`]
/// later. `None` when they aren't: the drop goes on as any other. UI thread, while the drop is
/// handled, since the program looks for the answer as soon as the drop returns; the disk is only
/// looked at on a thread of its own.
pub(crate) fn copy_placeholders(paths: &[PathBuf], dest: &Path) -> Option<Result<(), ShellError>> {
    if paths.is_empty() || paths.len() > MOST {
        return None;
    }
    #[cfg(test)]
    let record = RECORDED.with(|recorded| recorded.borrow().is_some());
    #[cfg(not(test))]
    let record = false;
    let started = Instant::now();
    let (sources, into) = (paths.to_vec(), dest.to_path_buf());
    let (tx, rx) = flume::bounded(1);
    crate::platform::spawn_thread("placeholder-drop", move || {
        let looked = match (all_empty_folders(&sources), record) {
            (false, _) => Looked::Other,
            (true, true) => Looked::Recorded,
            (true, false) => Looked::Copied(copy_through_shell(&sources, &into)),
        };
        let _ = tx.send(looked);
    });
    let copied = match rx.recv_timeout(PATIENCE) {
        Ok(Looked::Other) | Err(flume::RecvTimeoutError::Disconnected) => return None,
        Ok(Looked::Recorded) => {
            #[cfg(test)]
            RECORDED.with(|recorded| {
                if let Some(copies) = recorded.borrow_mut().as_mut() {
                    copies.push((paths.to_vec(), dest.to_path_buf()));
                }
            });
            return Some(Ok(()));
        }
        Ok(Looked::Copied(copied)) => copied,
        Err(flume::RecvTimeoutError::Timeout) => {
            // It goes on meanwhile; Arke's own transfer would only add an empty folder.
            log::warn!(
                "placeholder drop into {}: the shell's copy hasn't answered in {PATIENCE:?}",
                dest.display()
            );
            return Some(Ok(()));
        }
    };
    log::info!(
        "placeholder drop: {} empty folders copied through the shell into {} in {:?}: code {}, \
         aborted {}, {} there afterwards (a copy hook took the others)",
        paths.len(),
        dest.display(),
        started.elapsed(),
        copied.code,
        copied.aborted,
        copied.landed
    );
    Some(outcome(&copied))
}

/// The drop's outcome for what the shell's copy came to: a copy hook that cancels it is no error.
fn outcome(copied: &Copied) -> Result<(), ShellError> {
    if copied.code == 0 || copied.aborted || CANCELLED.contains(&copied.code) {
        Ok(())
    } else {
        Err(ShellError::Io(std::io::Error::from_raw_os_error(
            copied.code,
        )))
    }
}

/// Whether every one of `paths` is an empty folder: a folder itself, not a link to one, with
/// nothing in it. Stops at the first that isn't. Disk: not the UI thread.
fn all_empty_folders(paths: &[PathBuf]) -> bool {
    paths.iter().all(|path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
            && std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
    })
}

/// Copies `sources` into `dest` with `SHFileOperationW`, whose engine asks each folder's copy
/// hooks first, and waits for it. The paths go as they were dropped: a hook knows its folder by
/// that very path. No window and no question (the folders are empty, so nothing can be replaced);
/// a name taken gets a new one. A thread of its own.
fn copy_through_shell(sources: &[PathBuf], dest: &Path) -> Copied {
    // Both are lists, which end with a second NUL.
    let mut from: Vec<u16> = sources.iter().flat_map(wide).collect();
    from.push(0);
    let mut to = wide(dest);
    to.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_COPY,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: PCWSTR(to.as_ptr()),
        fFlags: (FOF_NO_UI.0 | FOF_RENAMEONCOLLISION.0) as u16,
        ..Default::default()
    };
    // SAFETY: this thread's own apartment, as the copy engine needs; undone below.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    // SAFETY: `from` and `to` are double-NUL terminated and outlive the call.
    let code = unsafe { SHFileOperationW(&raw mut op) };
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    let landed = sources
        .iter()
        .filter(|source| {
            source
                .file_name()
                .is_some_and(|name| dest.join(name).is_dir())
        })
        .count();
    Copied {
        code,
        aborted: op.fAnyOperationsAborted.as_bool(),
        landed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only empty folders are placeholders: not a folder that holds something, a file, or what
    /// isn't there.
    #[test]
    fn only_empty_folders_are_placeholders() {
        let base = tempfile::tempdir().unwrap();
        let (empty, full) = (base.path().join("empty"), base.path().join("full"));
        std::fs::create_dir(&empty).unwrap();
        std::fs::create_dir(&full).unwrap();
        std::fs::write(full.join("a.txt"), b"a").unwrap();
        assert!(all_empty_folders(std::slice::from_ref(&empty)));
        assert!(!all_empty_folders(&[empty, full.clone()]));
        assert!(!all_empty_folders(&[full.join("a.txt")]));
        assert!(!all_empty_folders(&[base.path().join("gone")]));
    }

    /// The shell's copy has put the folder where it was let go by the time it returns, for a
    /// program that watches for it to turn up there, and leaves the program's own where it was.
    /// Done again where the name is taken, it replaces nothing.
    #[test]
    fn the_shells_copy_is_there_when_it_returns() {
        let base = tempfile::tempdir().unwrap();
        let (placeholder, dest) = (base.path().join("placeholder-1"), base.path().join("dest"));
        std::fs::create_dir(&placeholder).unwrap();
        std::fs::create_dir(&dest).unwrap();
        let copied = copy_through_shell(std::slice::from_ref(&placeholder), &dest);
        assert_eq!((copied.code, copied.landed), (0, 1));
        assert!(outcome(&copied).is_ok());
        assert!(dest.join("placeholder-1").is_dir(), "there already");
        assert!(placeholder.is_dir(), "copied, not moved");

        std::fs::write(dest.join("placeholder-1").join("kept.txt"), b"k").unwrap();
        let _ = copy_through_shell(std::slice::from_ref(&placeholder), &dest);
        assert_eq!(
            std::fs::read(dest.join("placeholder-1").join("kept.txt")).unwrap(),
            b"k",
            "nothing replaced"
        );
    }

    /// A copy hook cancelling the copy is no failure; other answers are.
    #[test]
    fn a_cancel_is_no_failure() {
        let copied = |code: i32, aborted: bool| Copied {
            code,
            aborted,
            landed: 0,
        };
        assert!(outcome(&copied(1223, true)).is_ok());
        assert!(outcome(&copied(0x75, false)).is_ok());
        assert!(outcome(&copied(0, true)).is_ok());
        assert!(outcome(&copied(5, false)).is_err());
    }
}
