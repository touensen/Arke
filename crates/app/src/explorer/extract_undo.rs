// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Undoing an extraction: the new folder it made goes to the Recycle Bin, and only while
//! everything in it is still as the extraction left it.
//!
//! Extracted into a folder that was there already, what it made can't be told from the rest later
//! on. That is recorded too ([`UndoHistory::push_blocked`]): Ctrl+Z then says the extraction can't
//! be undone, and doesn't undo the operation before it in its place.

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::Context;

use super::Explorer;
use super::ops::UndoHistory;
use crate::shell::Undo;

const VERB: &str = "op.extract";

/// What is in a folder an extraction made: each item's place, kind, size and modified time, as
/// one number, so a big archive's are cheap to keep.
pub(crate) struct Made {
    folder: PathBuf,
    items: HashSet<u64>,
}

impl Made {
    /// Reads what is in `folder`, from its listings alone. Background thread.
    fn read(folder: PathBuf) -> io::Result<Self> {
        let items = items_in(&folder)?;
        Ok(Self { folder, items })
    }

    /// Whether all that is in the folder now was extracted there and hasn't changed since. Items
    /// taken out of it meanwhile don't matter. Background thread.
    pub(super) fn untouched(&self) -> bool {
        items_in(&self.folder).is_ok_and(|now| now.is_subset(&self.items))
    }

    /// The folder's name.
    pub(super) fn name(&self) -> String {
        super::confirm::item_name(&self.folder)
    }
}

/// The items in `folder` and the folders in it, each as one number (see [`Made`]). Links aren't
/// followed. A folder's own modified time says nothing: it changes with what is in it.
fn items_in(folder: &Path) -> io::Result<HashSet<u64>> {
    let mut found = HashSet::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(dir) = folders.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let is_dir = entry.file_type()?.is_dir();
            let mut hash = DefaultHasher::new();
            path.hash(&mut hash);
            is_dir.hash(&mut hash);
            if is_dir {
                folders.push(path);
            } else {
                let meta = entry.metadata()?;
                meta.len().hash(&mut hash);
                meta.modified().ok().hash(&mut hash);
            }
            found.insert(hash.finish());
        }
    }
    Ok(found)
}

/// What an extraction left to undo.
pub(crate) enum ExtractUndo {
    /// The new folder it made.
    Folder(Made),
    /// It made no folder that is still there: there is nothing to undo.
    Nothing,
    /// What it made can't be told from what was there.
    Mixed,
}

/// `folder`, if an extraction about to go into it will be the one to make it. Background thread.
pub(super) fn new_folder(folder: &Path) -> Option<PathBuf> {
    let there = std::fs::symlink_metadata(folder);
    there
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        .then(|| folder.to_path_buf())
}

impl ExtractUndo {
    /// Once the extraction is over, however it ended: `made` is the folder it made
    /// ([`new_folder`]). Background thread.
    pub(super) fn of(made: Option<PathBuf>) -> Self {
        let Some(folder) = made else {
            return Self::Mixed;
        };
        match Made::read(folder) {
            Ok(made) => Self::Folder(made),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::Nothing,
            Err(e) => {
                log::warn!("extract: what was extracted can't be read, so it can't be undone: {e}");
                Self::Mixed
            }
        }
    }
}

impl Explorer {
    /// Records how to undo the extraction that the operation center's `job` was, for Ctrl+Z and
    /// its row there; `files` is how many files it made.
    pub(super) fn record_extraction(
        &self,
        job: u64,
        undo: ExtractUndo,
        files: u64,
        cx: &mut Context<Self>,
    ) {
        match undo {
            ExtractUndo::Nothing => {}
            ExtractUndo::Mixed if files == 0 => {}
            // Where there is no Recycle Bin, undoing would delete for good.
            ExtractUndo::Folder(made) if self.services.shell.has_recycle_bin(&made.folder) => {
                let undo = Undo::Remove(vec![made.folder.clone()]);
                let id = UndoHistory::push_checked(cx, VERB, undo, Arc::new(made));
                crate::op_center::OpCenter::set_undo(cx, job, id);
            }
            ExtractUndo::Folder(_) | ExtractUndo::Mixed => UndoHistory::push_blocked(cx, VERB),
        }
    }
}
