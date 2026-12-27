// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the selection adds up to: total size, files and folders, modified range and counts by
//! type, for the pane row, its tooltip and the preview pane's summary.
//!
//! Taken in one pass over the list on screen and kept until the list, the selection or the
//! folder sizes change. Each of those used to scan the whole list on every frame, hashing every
//! name against the selection, three to five times per frame.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::Entry;
use arke_core::filetype::{FileKind, file_kind};
use arke_core::format::type_label;
use arke_core::service::Gen;

use super::Explorer;
use super::groups::ListOf;
use super::sizes::FolderSize;
use super::view::SIZE_SUM_MAX;

/// Totals of the selected items in the list on screen (see [`Explorer::selection_totals`]).
#[derive(Debug, Default)]
pub(crate) struct SelectionTotals {
    /// Selected files (anything that isn't a folder or a link to one).
    pub(crate) files: usize,
    /// Selected folders and links to folders.
    pub(crate) dirs: usize,
    /// Size of the selected files plus the selected folders whose size is known; `None` when
    /// none of them has a size (only folders not computed yet).
    pub(crate) size: Option<u64>,
    /// Selected folders `size` leaves out that the status row may offer to work out (#991):
    /// where the list doesn't work out folder sizes.
    pub(crate) unsized_dirs: usize,
    /// Selected folders whose size isn't in `size`, for whatever reason (being worked out,
    /// unreadable, never asked for).
    pub(crate) uncounted_dirs: usize,
    /// Selected folders whose size the status row was asked for and is being worked out.
    pub(crate) asked_dirs_computing: usize,
    /// Oldest and newest modified time among the selected items that have one.
    pub(crate) modified: Option<(SystemTime, SystemTime)>,
    /// Creation time of the last selected item that has one: the item's own when one is selected
    /// (the status row shows it then).
    pub(crate) created: Option<SystemTime>,
}

/// Selected items per type: the Type column's label, the kind for the icon, and the count;
/// largest first, ties by label.
pub(crate) type KindCounts = Rc<[(String, FileKind, usize)]>;

/// What the totals were taken from. Anything else that changes them changes one of these.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    generation: Gen,
    /// Bumped whenever the folder's entries change, in place too.
    version: u64,
    /// [`arke_core::Selection::revision`].
    selection: u64,
    /// The folder sizes' revision (`None` while there are none).
    sizes: Option<u64>,
    /// The asked folder sizes' revision (`asked_sizes.rs`).
    asked: u64,
}

/// The cached totals.
struct Cached {
    /// The list on screen they were taken from: the folder, filter results or the expanded tree
    /// (held weakly, so the same address means the same items).
    list: ListOf,
    stamp: Stamp,
    totals: Rc<SelectionTotals>,
    /// Counts by type, once asked for, with the type names' version and the language they were
    /// made in (both change the labels).
    kinds: Option<(u32, String, KindCounts)>,
}

impl Cached {
    fn matches(&self, list: &Arc<Vec<Entry>>, stamp: Stamp) -> bool {
        self.list.is(list) && self.stamp == stamp
    }
}

/// The last selection totals computed, kept on the [`Explorer`]. Drawing reads it through
/// `&self`, hence the `RefCell`.
#[derive(Default)]
pub(crate) struct TotalsCache(RefCell<Option<Cached>>);

impl TotalsCache {
    /// Forgets the totals (`fresh.rs`); the next draw adds them up again.
    pub(super) fn forget(&self) {
        self.0.borrow_mut().take();
    }
}

impl Explorer {
    /// Totals of the selection in the list on screen, so items in expanded tree folders count
    /// too. `None` with nothing selected, more than [`SIZE_SUM_MAX`] selected, or no list.
    pub(crate) fn selection_totals(&self) -> Option<Rc<SelectionTotals>> {
        let count = self.selection.len();
        if count == 0 || count > SIZE_SUM_MAX {
            return None;
        }
        let model = self.model.as_ref()?;
        let list = self.view()?;
        let stamp = Stamp {
            generation: model.generation,
            version: model.version,
            selection: self.selection.revision(),
            sizes: self.folder_sizes.revision(),
            asked: self.asked_sizes.revision(),
        };
        if let Some(cached) = self
            .sel_totals
            .0
            .borrow()
            .as_ref()
            .filter(|c| c.matches(&list, stamp))
        {
            return Some(Rc::clone(&cached.totals));
        }
        let totals = Rc::new(self.add_up(&list));
        *self.sel_totals.0.borrow_mut() = Some(Cached {
            list: ListOf::new(&list),
            stamp,
            totals: Rc::clone(&totals),
            kinds: None,
        });
        Some(totals)
    }

    /// The selection's counts by type (see [`KindCounts`]); `None` like
    /// [`Self::selection_totals`].
    pub(crate) fn selection_kinds(&self) -> Option<KindCounts> {
        // Brings the cache up to date with the list and the selection.
        self.selection_totals()?;
        // Read before counting: names arriving meanwhile then count again on the next frame.
        let names = arke_core::format::type_names_version();
        let locale = rust_i18n::locale().to_string();
        if let Some((_, _, kinds)) = self
            .sel_totals
            .0
            .borrow()
            .as_ref()
            .and_then(|c| c.kinds.as_ref())
            .filter(|(n, l, _)| *n == names && *l == locale)
        {
            return Some(Rc::clone(kinds));
        }
        let list = self.view()?;
        let kinds = kind_counts(list.iter().filter(|e| self.selection.contains(&e.name)));
        if let Some(cached) = self.sel_totals.0.borrow_mut().as_mut() {
            cached.kinds = Some((names, locale, Rc::clone(&kinds)));
        }
        Some(kinds)
    }

    /// One pass over `list` for [`Self::selection_totals`].
    fn add_up(&self, list: &[Entry]) -> SelectionTotals {
        let mut totals = SelectionTotals::default();
        let mut size = 0u64;
        let mut any_size = false;
        // The list doesn't work out folder sizes here: the ones being worked out were asked for.
        let asked_here = self
            .model
            .as_ref()
            .is_some_and(|m| !self.folder_sizes.of(&m.path));
        for entry in list.iter().filter(|e| self.selection.contains(&e.name)) {
            if entry.is_dir_like() {
                totals.dirs += 1;
                // Folders count once their size is known.
                let folder = self.folder_size(&entry.name);
                if !matches!(folder, FolderSize::Known { .. }) {
                    totals.uncounted_dirs += 1;
                }
                match folder {
                    FolderSize::Known { bytes, .. } => {
                        size += bytes;
                        any_size = true;
                    }
                    FolderSize::Unknown if self.may_ask_size(&entry.name) => {
                        totals.unsized_dirs += 1;
                    }
                    FolderSize::Computing if asked_here => totals.asked_dirs_computing += 1,
                    FolderSize::Unknown | FolderSize::Computing => {}
                }
            } else {
                totals.files += 1;
                size += entry.size;
                any_size = true;
            }
            if let Some(time) = entry.modified {
                totals.modified = Some(match totals.modified {
                    Some((oldest, newest)) => (oldest.min(time), newest.max(time)),
                    None => (time, time),
                });
            }
            totals.created = entry.created.or(totals.created);
        }
        totals.size = any_size.then_some(size);
        totals
    }
}

/// Counts by type, largest first (ties by label).
fn kind_counts<'a>(entries: impl Iterator<Item = &'a Entry>) -> KindCounts {
    let mut kinds: Vec<(String, FileKind, usize)> = Vec::new();
    for entry in entries {
        let label = type_label(entry);
        match kinds.iter_mut().find(|k| k.0 == label) {
            Some(k) => k.2 += 1,
            None => kinds.push((label, file_kind(entry), 1)),
        }
    }
    kinds.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    kinds.into()
}
