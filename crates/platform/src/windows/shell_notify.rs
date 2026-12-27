// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Telling File Explorer windows and the desktop about changes Arke makes itself (#831).
//!
//! What goes through the copy engine (`IFileOperation`) is reported to the shell by the engine.
//! What Arke does itself (fast move, fast copy, fast recycle, permanent delete, renames and new
//! items past `MAX_PATH`, folders a move emptied and removes, folders made back for an undo or a
//! restore) is reported here with `SHChangeNotify`, once it is done, on the thread that did it: a
//! file operation thread, never the UI thread. `SHCNF_FLUSHNOWAIT` hands each notice over without
//! waiting for the windows to handle it.
//!
//! Up to [`EACH_MAX`] items are reported one by one; past that each folder that changed is
//! reported once (`SHCNE_UPDATEDIR`), so a batch of thousands costs a handful of calls.
//!
//! A move to another folder is reported as the rename the copy engine reports, and also as the
//! item leaving its folder and arriving in the other one: a view that doesn't take a rename across
//! folders by path (the desktop kept a moved file's icon, #831) still drops the item.
//!
//! The notices go to the shell, not to the file system: Arke's folder watchers
//! (`ReadDirectoryChangesW`) see only the change itself, as before. Arke hears two kinds back:
//! `SHCNE_RENAMEFOLDER` everywhere (`devnotify.rs`, a tab following its folder), which a folder
//! moved here sent before too, as the copy engine sends it; and, while a pane shows a cloud folder,
//! the item notices about that one folder (`folder_visit.rs`), where a burst of them makes one
//! relist, as an operation through the engine already did.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use arke_core::path::{key, unverbatim, verbatim};
use windows::Win32::UI::Shell::SHCNE_ID;

/// Most items reported one by one; past this each folder that changed is reported once.
pub const EACH_MAX: usize = 64;

/// A change Arke made to one item without the copy engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A new file or folder.
    Created {
        /// Where it is.
        path: PathBuf,
        /// It is a folder.
        is_dir: bool,
    },
    /// A file or folder gone: deleted, or moved to the Recycle Bin.
    Removed {
        /// Where it was.
        path: PathBuf,
        /// It was a folder.
        is_dir: bool,
    },
    /// An item renamed in its folder or moved to another one.
    Moved {
        /// Where it was.
        from: PathBuf,
        /// Where it is now.
        to: PathBuf,
        /// It is a folder.
        is_dir: bool,
    },
}

impl Change {
    /// The folders it changed: the one it is (or was) in and, for a move, the one it went to.
    fn folders(&self) -> impl Iterator<Item = &Path> {
        let (first, second) = match self {
            Self::Created { path, .. } | Self::Removed { path, .. } => (path.parent(), None),
            Self::Moved { from, to, .. } => (from.parent(), to.parent()),
        };
        first.into_iter().chain(second)
    }
}

/// What a notice says happened (`SHCNE_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// `SHCNE_CREATE`: a new file.
    Create,
    /// `SHCNE_MKDIR`: a new folder.
    MakeDir,
    /// `SHCNE_DELETE`: a file gone.
    Delete,
    /// `SHCNE_RMDIR`: a folder gone.
    RemoveDir,
    /// `SHCNE_RENAMEITEM`: a file renamed or moved.
    RenameItem,
    /// `SHCNE_RENAMEFOLDER`: a folder renamed or moved.
    RenameFolder,
    /// `SHCNE_UPDATEDIR`: anything in a folder may have changed.
    UpdateDir,
    /// `SHCNE_UPDATEITEM`: a file's content or properties changed.
    UpdateItem,
}

impl Event {
    const fn id(self) -> SHCNE_ID {
        use windows::Win32::UI::Shell::{
            SHCNE_CREATE, SHCNE_DELETE, SHCNE_MKDIR, SHCNE_RENAMEFOLDER, SHCNE_RENAMEITEM,
            SHCNE_RMDIR, SHCNE_UPDATEDIR, SHCNE_UPDATEITEM,
        };
        match self {
            Self::Create => SHCNE_CREATE,
            Self::MakeDir => SHCNE_MKDIR,
            Self::Delete => SHCNE_DELETE,
            Self::RemoveDir => SHCNE_RMDIR,
            Self::RenameItem => SHCNE_RENAMEITEM,
            Self::RenameFolder => SHCNE_RENAMEFOLDER,
            Self::UpdateDir => SHCNE_UPDATEDIR,
            Self::UpdateItem => SHCNE_UPDATEITEM,
        }
    }
}

/// One `SHChangeNotify` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// What happened.
    pub event: Event,
    /// The item, as a plain path (never `\\?\`, which the shell doesn't parse).
    pub path: PathBuf,
    /// For a rename, where the item is now.
    pub new: Option<PathBuf>,
}

impl Notice {
    fn one(event: Event, path: &Path) -> Self {
        Self {
            event,
            path: unverbatim(path),
            new: None,
        }
    }
}

/// The notices that report `changes`: each item's own up to [`EACH_MAX`] items, else each folder
/// they changed once, in the order first seen.
#[must_use]
pub fn notices(changes: &[Change]) -> Vec<Notice> {
    if changes.len() > EACH_MAX {
        return folder_notices(changes.iter().flat_map(Change::folders));
    }
    let mut out = Vec::with_capacity(changes.len());
    for change in changes {
        match change {
            Change::Created { path, is_dir } => out.push(Notice::one(
                if *is_dir {
                    Event::MakeDir
                } else {
                    Event::Create
                },
                path,
            )),
            Change::Removed { path, is_dir } => out.push(Notice::one(
                if *is_dir {
                    Event::RemoveDir
                } else {
                    Event::Delete
                },
                path,
            )),
            Change::Moved { from, to, is_dir } => {
                let (rename, gone, made) = if *is_dir {
                    (Event::RenameFolder, Event::RemoveDir, Event::MakeDir)
                } else {
                    (Event::RenameItem, Event::Delete, Event::Create)
                };
                out.push(Notice {
                    event: rename,
                    path: unverbatim(from),
                    new: Some(unverbatim(to)),
                });
                if !same_folder(from, to) {
                    out.push(Notice::one(gone, from));
                    out.push(Notice::one(made, to));
                }
            }
        }
    }
    out
}

/// Whether `a` and `b` are in the same folder, in any case or spelling of it.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.parent(), b.parent()) {
        (Some(a), Some(b)) => key(a) == key(b),
        _ => false,
    }
}

/// `SHCNE_UPDATEDIR` for each of `folders` once, in the order first seen.
fn folder_notices<'a>(folders: impl IntoIterator<Item = &'a Path>) -> Vec<Notice> {
    let mut seen = HashSet::new();
    folders
        .into_iter()
        .filter(|folder| seen.insert(key(folder)))
        .map(|folder| Notice::one(Event::UpdateDir, folder))
        .collect()
}

/// Tells the shell about `changes` ([`notices`]). Call once the operation (or its part done
/// without the engine) is over, from the thread that did it. Background thread.
pub fn tell(changes: &[Change]) {
    for notice in notices(changes) {
        send(&notice);
    }
}

/// Changes collected while an operation runs, told to the shell ([`tell`]) when this is dropped,
/// also when the operation stops early on an error.
#[derive(Debug, Default)]
pub struct Pending(Vec<Change>);

impl Pending {
    /// Adds a change done.
    pub fn push(&mut self, change: Change) {
        self.0.push(change);
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        tell(&self.0);
    }
}

/// Tells the shell that anything in each of `folders` may have changed, once per folder.
pub fn tell_folders<'a>(folders: impl IntoIterator<Item = &'a Path>) {
    for notice in folder_notices(folders) {
        send(&notice);
    }
}

/// Tells the shell that the content or properties of each of `paths` changed.
pub fn tell_updated(paths: &[PathBuf]) {
    for path in paths {
        send(&Notice::one(Event::UpdateItem, path));
    }
}

/// Makes the folder `path`, with any missing above it, and tells the shell about the topmost one
/// made, so a window on the folder above it shows it. Nothing is done when `path` is there or
/// can't be looked at. Background thread.
pub fn make_folders(path: &Path) -> std::io::Result<()> {
    let missing = |p: &Path| {
        std::fs::symlink_metadata(verbatim(p))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    if !missing(path) {
        return Ok(());
    }
    let mut top = path;
    while let Some(up) = top
        .parent()
        .filter(|up| !up.as_os_str().is_empty() && missing(up))
    {
        top = up;
    }
    std::fs::create_dir_all(verbatim(path))?;
    tell(&[Change::Created {
        path: top.to_path_buf(),
        is_dir: true,
    }]);
    Ok(())
}

/// One `SHChangeNotify` call, by the paths' shell forms (it takes nothing past `MAX_PATH`; after a
/// rename or delete only the folder of the old path has a short form, which is what it gets).
fn send(notice: &Notice) {
    use crate::windows::long_path::shell_form;
    use windows::Win32::UI::Shell::{SHCNF_FLUSHNOWAIT, SHCNF_PATHW, SHChangeNotify};
    #[cfg(test)]
    SENT.with_borrow_mut(|sent| sent.push(notice.clone()));
    let first = arke_core::wide(shell_form(&notice.path).as_os_str());
    let second = notice
        .new
        .as_deref()
        .map(|new| arke_core::wide(shell_form(new).as_os_str()));
    // SAFETY: NUL-terminated paths that outlive the call; FLUSHNOWAIT returns without waiting
    // for the windows told.
    unsafe {
        SHChangeNotify(
            notice.event.id(),
            SHCNF_PATHW | SHCNF_FLUSHNOWAIT,
            Some(first.as_ptr().cast()),
            second.as_ref().map(|p| p.as_ptr().cast()),
        );
    }
}

#[cfg(test)]
thread_local! {
    /// What [`send`] sent on this thread, for tests to read with [`recorded`].
    static SENT: std::cell::RefCell<Vec<Notice>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The notices sent on this thread since the last call, oldest first.
#[cfg(test)]
pub(crate) fn recorded() -> Vec<Notice> {
    SENT.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn one(event: Event, path: &str) -> Notice {
        Notice {
            event,
            path: p(path),
            new: None,
        }
    }

    fn rename(event: Event, from: &str, to: &str) -> Notice {
        Notice {
            event,
            path: p(from),
            new: Some(p(to)),
        }
    }

    #[test]
    fn new_and_removed_items_are_reported_as_files_or_folders() {
        let changes = [
            Change::Created {
                path: p(r"C:\d\new.txt"),
                is_dir: false,
            },
            Change::Created {
                path: p(r"C:\d\New folder"),
                is_dir: true,
            },
            Change::Removed {
                path: p(r"C:\d\old.txt"),
                is_dir: false,
            },
            Change::Removed {
                path: p(r"C:\d\Old folder"),
                is_dir: true,
            },
        ];
        assert_eq!(
            notices(&changes),
            [
                one(Event::Create, r"C:\d\new.txt"),
                one(Event::MakeDir, r"C:\d\New folder"),
                one(Event::Delete, r"C:\d\old.txt"),
                one(Event::RemoveDir, r"C:\d\Old folder"),
            ]
        );
    }

    #[test]
    fn a_rename_in_its_folder_is_only_a_rename() {
        let changes = [
            Change::Moved {
                from: p(r"C:\d\a.txt"),
                to: p(r"C:\d\b.txt"),
                is_dir: false,
            },
            // The same folder spelled in another case.
            Change::Moved {
                from: p(r"C:\d\x"),
                to: p(r"c:\D\y"),
                is_dir: true,
            },
        ];
        assert_eq!(
            notices(&changes),
            [
                rename(Event::RenameItem, r"C:\d\a.txt", r"C:\d\b.txt"),
                rename(Event::RenameFolder, r"C:\d\x", r"c:\D\y"),
            ]
        );
    }

    /// #831: a file moved off the desktop also leaves it and arrives in the other folder, for
    /// views that don't take a rename across folders.
    #[test]
    fn a_move_to_another_folder_is_a_rename_a_removal_and_an_arrival() {
        let changes = [
            Change::Moved {
                from: p(r"C:\Users\me\Desktop\test.txt"),
                to: p(r"C:\work\test.txt"),
                is_dir: false,
            },
            Change::Moved {
                from: p(r"C:\Users\me\Desktop\docs"),
                to: p(r"C:\work\docs"),
                is_dir: true,
            },
        ];
        assert_eq!(
            notices(&changes),
            [
                rename(
                    Event::RenameItem,
                    r"C:\Users\me\Desktop\test.txt",
                    r"C:\work\test.txt"
                ),
                one(Event::Delete, r"C:\Users\me\Desktop\test.txt"),
                one(Event::Create, r"C:\work\test.txt"),
                rename(
                    Event::RenameFolder,
                    r"C:\Users\me\Desktop\docs",
                    r"C:\work\docs"
                ),
                one(Event::RemoveDir, r"C:\Users\me\Desktop\docs"),
                one(Event::MakeDir, r"C:\work\docs"),
            ]
        );
    }

    #[test]
    fn verbatim_paths_are_sent_plain() {
        let changes = [
            Change::Removed {
                path: p(r"\\?\C:\d\a.txt"),
                is_dir: false,
            },
            Change::Moved {
                from: p(r"\\?\C:\d\b.txt"),
                to: p(r"\\?\C:\d\c.txt"),
                is_dir: false,
            },
        ];
        assert_eq!(
            notices(&changes),
            [
                one(Event::Delete, r"C:\d\a.txt"),
                rename(Event::RenameItem, r"C:\d\b.txt", r"C:\d\c.txt"),
            ]
        );
    }

    #[test]
    fn up_to_the_limit_each_item_is_reported() {
        let changes: Vec<Change> = (0..EACH_MAX)
            .map(|i| Change::Removed {
                path: p(&format!(r"C:\d\f{i}.txt")),
                is_dir: false,
            })
            .collect();
        let sent = notices(&changes);
        assert_eq!(sent.len(), EACH_MAX);
        assert!(sent.iter().all(|n| n.event == Event::Delete));
    }

    #[test]
    fn past_the_limit_each_folder_is_reported_once() {
        let mut changes: Vec<Change> = (0..=EACH_MAX)
            .map(|i| Change::Moved {
                from: p(&format!(r"C:\from\f{i}.txt")),
                to: p(&format!(r"C:\to\f{i}.txt")),
                is_dir: false,
            })
            .collect();
        changes.push(Change::Removed {
            path: p(r"c:\FROM\gone.txt"),
            is_dir: false,
        });
        changes.push(Change::Created {
            path: p(r"C:\other\new"),
            is_dir: true,
        });
        assert_eq!(
            notices(&changes),
            [
                one(Event::UpdateDir, r"C:\from"),
                one(Event::UpdateDir, r"C:\to"),
                one(Event::UpdateDir, r"C:\other"),
            ]
        );
    }

    #[test]
    fn folders_told_are_told_once_each() {
        tell_folders([Path::new(r"C:\a"), Path::new(r"c:\A"), Path::new(r"C:\b")]);
        assert_eq!(
            recorded(),
            [
                one(Event::UpdateDir, r"C:\a"),
                one(Event::UpdateDir, r"C:\b")
            ]
        );
    }

    #[test]
    fn telling_sends_the_notices() {
        let changes = [Change::Moved {
            from: p(r"C:\d\a.txt"),
            to: p(r"C:\e\a.txt"),
            is_dir: false,
        }];
        tell(&changes);
        assert_eq!(recorded(), notices(&changes));
        assert!(recorded().is_empty(), "taken");
    }

    /// Folders made back are reported by the topmost one made, once.
    #[test]
    fn missing_folders_are_made_and_the_topmost_is_reported() {
        let root = crate::windows::long_tempdir("arke-notify-");
        let deep = root.path().join("a").join("b").join("c");
        make_folders(&deep).unwrap();
        assert!(deep.is_dir());
        assert_eq!(
            recorded(),
            [Notice::one(Event::MakeDir, &root.path().join("a"))]
        );
        make_folders(&deep).unwrap();
        assert!(recorded().is_empty(), "nothing made, nothing told");
    }
}
