// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Files another program unlocks only while it is dragging them (#482).
//!
//! WeChat keeps the files it received read-only, and a file dragged out of a chat into File
//! Explorer arrives writable all the same. File Explorer copies before the drop returns; Arke's
//! copy runs in the background after it, when the file is read-only again, and took that along.
//! So which files could be written to is noted as they are dropped, and their copies are left the
//! same.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The most files looked at while a drop is handled: one look is some microseconds on a local
/// disk, and programs that do this hand over a few.
const MOST: usize = 64;
/// How long a drop waits for the look at its files: far longer than it takes, unless the disk is
/// asleep.
const PATIENCE: Duration = Duration::from_millis(100);

/// The dropped files that weren't read-only as they were dropped, with their sizes.
#[derive(Debug, Default)]
pub(crate) struct Writable(Vec<(PathBuf, u64)>);

impl Writable {
    /// Looks at the dropped `paths`, those `local` says are on a disk of this PC. Call while the
    /// drop is handled: the disk is asked on another thread, waited for [`PATIENCE`] at most.
    pub(crate) fn note(paths: &[PathBuf], local: impl Fn(&Path) -> bool + Send + 'static) -> Self {
        let paths: Vec<PathBuf> = paths.iter().take(MOST).cloned().collect();
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("drop-writable", move || {
            // Ignored: the drop went on without it.
            let _ = tx.send(Self::look(&paths, local));
        });
        rx.recv_timeout(PATIENCE).unwrap_or_default()
    }

    fn look(paths: &[PathBuf], local: impl Fn(&Path) -> bool) -> Self {
        Self(
            paths
                .iter()
                .filter(|path| local(path))
                .filter_map(|path| {
                    let meta = std::fs::metadata(path).ok()?;
                    (meta.is_file() && !meta.permissions().readonly())
                        .then(|| (path.clone(), meta.len()))
                })
                .collect(),
        )
    }

    /// Takes the read-only mark off the copies in `dest` of files that had none as they were
    /// dropped. `landed` is what the copied items are called there. Background thread.
    pub(crate) fn unlock_copies(&self, dest: &Path, landed: &[Arc<str>]) {
        for name in landed {
            let copy = dest.join(&**name);
            let ext = copy.extension();
            let Ok(meta) = std::fs::metadata(&copy) else {
                continue;
            };
            let dropped_writable = self
                .0
                .iter()
                .any(|(path, size)| *size == meta.len() && path.extension() == ext);
            if !meta.is_file() || !meta.permissions().readonly() || !dropped_writable {
                continue;
            }
            let mut permissions = meta.permissions();
            #[expect(
                clippy::permissions_set_readonly_false,
                reason = "Windows' read-only mark, which the dropped file didn't have"
            )]
            permissions.set_readonly(false);
            match std::fs::set_permissions(&copy, permissions) {
                Ok(()) => log::info!("a dropped file was read-only only after the drop: unlocked"),
                Err(e) => log::warn!("can't unlock the copy of a dropped file: {e}"),
            }
        }
    }

    /// Whether there is nothing to do once the copy is made.
    pub(crate) const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn set_readonly(path: &Path, on: bool) {
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(on);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    fn is_readonly(path: &Path) -> bool {
        std::fs::metadata(path).unwrap().permissions().readonly()
    }

    /// What WeChat does: the file is read-only again by the time it is copied. One that was
    /// read-only as it was dropped stays so, as does a file that was in the folder already.
    #[test]
    fn a_file_locked_again_after_the_drop_is_copied_writable() {
        let guard = tempfile::Builder::new()
            .prefix("arke-writable-test-")
            .tempdir()
            .unwrap();
        let (from, to) = (guard.path().join("from"), guard.path().join("to"));
        std::fs::create_dir(&from).unwrap();
        std::fs::create_dir(&to).unwrap();
        let (chat, locked) = (from.join("chat.xlsx"), from.join("locked.docx"));
        std::fs::write(&chat, b"sheet").unwrap();
        std::fs::write(&locked, b"document").unwrap();
        set_readonly(&locked, true);

        let writable = Writable::note(&[chat.clone(), locked.clone()], |_| true);
        set_readonly(&chat, true);
        let there = to.join("there.xlsx");
        std::fs::write(&there, b"sheet").unwrap();
        set_readonly(&there, true);
        // Kept both: the copy has another name than the file dropped.
        let copies = [to.join("chat (2).xlsx"), to.join("locked.docx")];
        std::fs::copy(&chat, &copies[0]).unwrap();
        std::fs::copy(&locked, &copies[1]).unwrap();
        assert!(is_readonly(&copies[0]), "the copy took the mark along");

        writable.unlock_copies(&to, &["chat (2).xlsx".into(), "locked.docx".into()]);
        assert!(!is_readonly(&copies[0]));
        assert!(is_readonly(&copies[1]));
        assert!(is_readonly(&there));
        for path in [&chat, &locked, &copies[1], &there] {
            set_readonly(path, false);
        }
    }

    #[test]
    fn files_on_other_pcs_are_not_looked_at() {
        let here = std::env::current_exe().unwrap();
        assert!(Writable::note(std::slice::from_ref(&here), |_| false).is_empty());
    }
}
