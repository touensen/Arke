// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Undoing a restore from the Recycle Bin: the items go back to the bin. Only where every one of
//! them was new where it went: one that took the place of something there, or was joined with it,
//! can't be told from it any more, and then Ctrl+Z says so and undoes nothing older either
//! ([`UndoHistory::push_blocked`]).

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use gpui::App;

use super::ops::{UndoHistory, split_by_recycle_bin};
use crate::shell::{RecycledItem, Shell, Undo};

const VERB: &str = "recycle.restore";

/// A restore about to run.
pub(crate) struct Restoring {
    /// Each item's place in the bin, and where it goes.
    items: Vec<(PathBuf, PathBuf)>,
    /// Nothing is in any of those places, the folders they are in are there, and what is put
    /// there can go to the Recycle Bin again.
    all_new: bool,
}

/// How to undo a restore that has run.
pub(crate) enum RestoreUndo {
    /// Nothing was restored.
    Nothing,
    /// These go back to the bin.
    Recycle(Vec<PathBuf>),
    /// What it did can't be told any more.
    Unknown,
}

fn is_gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

impl Restoring {
    /// `items` about to be restored into `to`, or where each was deleted from. Background thread.
    pub(crate) fn of(items: &[RecycledItem], to: Option<&Path>, shell: &dyn Shell) -> Self {
        let items: Vec<(PathBuf, PathBuf)> = items
            .iter()
            .map(|item| {
                let folder = to.unwrap_or(item.from.as_path());
                (PathBuf::from(&item.now), folder.join(&item.name))
            })
            .collect();
        let mut places = HashSet::new();
        let free = items.iter().all(|(_, place)| {
            places.insert(arke_core::path::key(place))
                && is_gone(place)
                && place.parent().is_some_and(Path::exists)
        });
        let all_new = free && {
            let places = items.iter().map(|(_, place)| place.clone()).collect();
            let (_, no_bin) = split_by_recycle_bin(places, |p| shell.has_recycle_bin(p));
            no_bin.is_empty()
        };
        Self { items, all_new }
    }

    /// Once the restore is over, however it ended. Background thread.
    pub(crate) fn over(self) -> RestoreUndo {
        // Cancelled or failed, the rest is still in the bin.
        let restored: Vec<PathBuf> = self
            .items
            .into_iter()
            .filter(|(now, _)| is_gone(now))
            .map(|(_, place)| place)
            .collect();
        if restored.is_empty() {
            RestoreUndo::Nothing
        } else if self.all_new && restored.iter().all(|place| !is_gone(place)) {
            RestoreUndo::Recycle(restored)
        } else {
            RestoreUndo::Unknown
        }
    }
}

impl RestoreUndo {
    /// Records it for Ctrl+Z; the id to undo it by, when it can be.
    pub(crate) fn record(self, cx: &mut App) -> Option<u64> {
        match self {
            Self::Nothing => None,
            Self::Recycle(places) => Some(UndoHistory::push(
                cx,
                VERB,
                Undo::Remove(places),
                None,
                true,
            )),
            Self::Unknown => {
                UndoHistory::push_blocked(cx, VERB);
                None
            }
        }
    }
}
