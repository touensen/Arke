// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the selection adds up to: total size, files and folders, modified range and counts by
//! type, for the pane row, its tooltip and the preview pane's summary.
//!
//! Taken in one pass over the list on screen and kept until the list or the selection changes.
//! Each of those used to scan the whole list on every frame, hashing every name against the
//! selection, three to five times per frame. The pass is done while drawing when the list is
//! short enough for that, and on a background thread otherwise
//! ([`Explorer::count_selection`]): until then there are no totals, only the number selected.
//! What folder sizes add is worked out from the selected folders alone, as sizes come in.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::Entry;
use arke_core::filetype::{FileKind, file_kind};
use arke_core::format::type_label;
use arke_core::pace::Pace;
use arke_core::selection::Selection;
use arke_core::service::Gen;
use gpui::{Context, Task};

use super::Explorer;
use super::groups::ListOf;
use super::sizes::FolderSize;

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
pub(crate) type KindCounts = Arc<[(String, FileKind, usize)]>;

/// A look at every item of the list for the selected ones.
static PASS: Pace = Pace::new(5_000);

/// What one pass over the list finds. It needs only the list and the selection, so any thread
/// can make it.
struct Counted {
    files: usize,
    /// The files' sizes together.
    bytes: u64,
    /// The selected folders: their sizes come from elsewhere, later.
    dirs: Vec<Arc<str>>,
    modified: Option<(SystemTime, SystemTime)>,
    created: Option<SystemTime>,
}

impl Counted {
    fn of<'a>(selected: impl Iterator<Item = &'a Entry>) -> Self {
        let mut counted = Self {
            files: 0,
            bytes: 0,
            dirs: Vec::new(),
            modified: None,
            created: None,
        };
        for entry in selected {
            if entry.is_dir_like() {
                counted.dirs.push(Arc::clone(&entry.name));
            } else {
                counted.files += 1;
                counted.bytes += entry.size;
            }
            if let Some(time) = entry.modified {
                counted.modified = Some(match counted.modified {
                    Some((oldest, newest)) => (oldest.min(time), newest.max(time)),
                    None => (time, time),
                });
            }
            counted.created = entry.created.or(counted.created);
        }
        counted
    }
}

/// The counts by type, and what the labels depend on besides the items: the type names Windows
/// gave so far and the language.
struct Kinds {
    names: u32,
    locale: String,
    counts: KindCounts,
}

impl Kinds {
    fn of<'a>(selected: impl Iterator<Item = &'a Entry>) -> Self {
        Self {
            // Read before counting: names arriving meanwhile then count again on the next frame.
            names: arke_core::format::type_names_version(),
            locale: rust_i18n::locale().to_string(),
            counts: kind_counts(selected),
        }
    }

    fn current(&self) -> bool {
        self.names == arke_core::format::type_names_version()
            && *self.locale == *rust_i18n::locale()
    }
}

/// What a pass was made over. Anything else that changes what it finds changes one of these.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    generation: Gen,
    /// Bumped whenever the folder's entries change, in place too.
    version: u64,
    /// [`arke_core::Selection::revision`].
    selection: u64,
}

/// The folder sizes' revision (`None` while there are none), and that of the asked folder sizes
/// (`asked_sizes.rs`).
type SizesStamp = (Option<u64>, u64);

/// The last pass and what follows from it.
struct Cached {
    /// The list on screen it was made over: the folder, filter results or the expanded tree
    /// (held weakly, so the same address means the same items).
    list: ListOf,
    stamp: Stamp,
    counted: Counted,
    totals: Option<(SizesStamp, Rc<SelectionTotals>)>,
    /// Counts by type, once asked for.
    kinds: Option<Kinds>,
}

/// The last selection totals computed, kept on the [`Explorer`]. Drawing reads it through
/// `&self`, hence the `RefCell`.
#[derive(Default)]
pub(crate) struct TotalsCache {
    last: RefCell<Option<Cached>>,
    /// The pass being made in the background, one at a time.
    counting: Option<Task<()>>,
}

impl TotalsCache {
    /// Forgets the totals (`fresh.rs`); the next draw adds them up again.
    pub(super) fn forget(&self) {
        self.last.borrow_mut().take();
    }
}

impl Explorer {
    /// The list on screen and what a pass over it is good for; `None` with nothing selected or
    /// no list.
    fn to_count(&self) -> Option<(Arc<Vec<Entry>>, Stamp)> {
        if self.selection.is_empty() {
            return None;
        }
        let model = self.model.as_ref()?;
        let stamp = Stamp {
            generation: model.generation,
            version: model.version,
            selection: self.selection.revision(),
        };
        Some((self.view()?, stamp))
    }

    /// The only selected item, when it is the one the cursor is on: the usual selection, found
    /// without a look at the rest of the list.
    fn only_selected<'a>(&self, list: &'a [Entry]) -> Option<&'a Entry> {
        let entry = list.get(self.cursor?)?;
        (self.selection.len() == 1 && self.selection.contains(&entry.name)).then_some(entry)
    }

    /// Totals of the selection in the list on screen, so items in expanded tree folders count
    /// too. `None` with nothing selected or no list, and while a long list is counted for the
    /// first time.
    pub(crate) fn selection_totals(&self) -> Option<Rc<SelectionTotals>> {
        let (list, stamp) = self.to_count()?;
        let mut known = self.sel_totals.last.borrow_mut();
        if !known
            .as_ref()
            .is_some_and(|c| c.stamp == stamp && c.list.is(&list))
        {
            let counted = if let Some(entry) = self.only_selected(&list) {
                Counted::of(std::iter::once(entry))
            } else if PASS.fits(list.len()) {
                PASS.time(list.len(), || {
                    Counted::of(selected_in(&list, &self.selection))
                })
            } else {
                // The ones before stay for the few frames the count takes, so they don't blink
                // with every step of a selection being extended.
                let before = known.as_ref().and_then(|c| c.totals.as_ref())?;
                let many = |totals: &SelectionTotals| totals.files + totals.dirs > 1;
                return (self.sel_totals.counting.is_some()
                    && self.selection.len() > 1
                    && many(&before.1))
                .then(|| Rc::clone(&before.1));
            };
            *known = Some(Cached {
                list: ListOf::new(&list),
                stamp,
                counted,
                totals: None,
                kinds: None,
            });
        }
        let cached = known.as_mut()?;
        let sizes = (self.folder_sizes.revision(), self.asked_sizes.revision());
        if let Some((_, totals)) = cached.totals.as_ref().filter(|(of, _)| *of == sizes) {
            return Some(Rc::clone(totals));
        }
        let totals = Rc::new(self.with_folder_sizes(&cached.counted));
        cached.totals = Some((sizes, Rc::clone(&totals)));
        Some(totals)
    }

    /// The selection's counts by type (see [`KindCounts`]); `None` like
    /// [`Self::selection_totals`].
    pub(crate) fn selection_kinds(&self) -> Option<KindCounts> {
        // Brings the cache up to date with the list and the selection.
        self.selection_totals()?;
        let mut known = self.sel_totals.last.borrow_mut();
        let cached = known.as_mut()?;
        if let Some(kinds) = cached.kinds.as_ref().filter(|k| k.current()) {
            return Some(Arc::clone(&kinds.counts));
        }
        let list = self.view()?;
        let kinds = if let Some(entry) = self.only_selected(&list) {
            Kinds::of(std::iter::once(entry))
        } else if PASS.fits(list.len()) {
            Kinds::of(selected_in(&list, &self.selection))
        } else {
            // Counted again in the background; the labels before stay meanwhile.
            return cached.kinds.as_ref().map(|k| Arc::clone(&k.counts));
        };
        let counts = Arc::clone(&kinds.counts);
        cached.kinds = Some(kinds);
        Some(counts)
    }

    /// Before each render: has a list too long to be gone through while drawing counted in the
    /// background. A selection that changes meanwhile (Shift with an arrow key held down) is
    /// counted once the pass before it is done.
    pub(super) fn count_selection(&mut self, cx: &mut Context<Self>) {
        if self.sel_totals.counting.is_some() {
            return;
        }
        let Some((list, stamp)) = self.to_count() else {
            return;
        };
        if PASS.fits(list.len()) || self.only_selected(&list).is_some() {
            return;
        }
        let known = self.sel_totals.last.borrow().as_ref().is_some_and(|c| {
            c.stamp == stamp && c.list.is(&list) && c.kinds.as_ref().is_some_and(Kinds::current)
        });
        if known {
            return;
        }
        let selection = self.selection.clone();
        let of = ListOf::new(&list);
        self.sel_totals.counting = Some(cx.spawn(async move |this, cx| {
            let (counted, kinds) = cx
                .background_executor()
                .spawn(async move {
                    PASS.time(list.len(), || {
                        let kinds = Kinds::of(selected_in(&list, &selection));
                        (Counted::of(selected_in(&list, &selection)), kinds)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sel_totals.counting = None;
                *this.sel_totals.last.borrow_mut() = Some(Cached {
                    list: of,
                    stamp,
                    counted,
                    totals: None,
                    kinds: Some(kinds),
                });
                cx.notify();
            });
        }));
    }

    /// The totals of what a pass found, with the folders whose size is known.
    fn with_folder_sizes(&self, counted: &Counted) -> SelectionTotals {
        let mut totals = SelectionTotals {
            files: counted.files,
            dirs: counted.dirs.len(),
            modified: counted.modified,
            created: counted.created,
            ..SelectionTotals::default()
        };
        let mut size = counted.bytes;
        let mut any_size = counted.files > 0;
        // The list doesn't work out folder sizes here: the ones being worked out were asked for.
        let asked_here = self
            .model
            .as_ref()
            .is_some_and(|m| !self.folder_sizes.of(&m.path));
        for name in &counted.dirs {
            // Folders count once their size is known.
            match self.folder_size(name) {
                FolderSize::Known { bytes, .. } => {
                    size += bytes;
                    any_size = true;
                    continue;
                }
                FolderSize::Unknown if self.may_ask_size(name) => totals.unsized_dirs += 1,
                FolderSize::Computing if asked_here => totals.asked_dirs_computing += 1,
                FolderSize::Unknown | FolderSize::Computing => {}
            }
            totals.uncounted_dirs += 1;
        }
        totals.size = any_size.then_some(size);
        totals
    }
}

/// The items of `list` that are selected, in its order.
fn selected_in<'a>(list: &'a [Entry], selection: &'a Selection) -> impl Iterator<Item = &'a Entry> {
    list.iter().filter(|e| selection.contains(&e.name))
}

/// Counts by type, largest first (ties by label). A label is made once per extension, not once
/// per item.
fn kind_counts<'a>(entries: impl Iterator<Item = &'a Entry>) -> KindCounts {
    // Everything a label depends on (`type_label`).
    let sort = |entry: &'a Entry| {
        (
            entry.kind,
            arke_core::filetype::is_go_module_file(&entry.name),
            entry.extension(),
        )
    };
    let mut place = std::collections::HashMap::new();
    let mut sorts: Vec<(&Entry, usize)> = Vec::new();
    for entry in entries {
        let at = *place.entry(sort(entry)).or_insert_with(|| {
            sorts.push((entry, 0));
            sorts.len() - 1
        });
        sorts[at].1 += 1;
    }
    let mut kinds: Vec<(String, FileKind, usize)> = Vec::new();
    for (first, count) in sorts {
        let label = type_label(first);
        match kinds.iter_mut().find(|k| k.0 == label) {
            Some(k) => k.2 += count,
            None => kinds.push((label, file_kind(first), count)),
        }
    }
    kinds.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    kinds.into()
}

#[cfg(test)]
mod tests {
    use arke_core::EntryKind;

    use super::*;

    #[test]
    fn a_label_made_per_extension_counts_like_one_made_per_item() {
        let names = [
            "a.txt", "b.TXT", "c", "d.", "go.mod", "e.mod", "f.xyzzy", "g.XYZZY", "h.png",
        ];
        let mut entries: Vec<Entry> = names
            .iter()
            .map(|n| Entry::new(*n, EntryKind::File, 1, None, 0))
            .collect();
        entries.push(Entry::new("dir.txt", EntryKind::Dir, 0, None, 0));
        entries.push(Entry::new(
            "link.txt",
            EntryKind::Link { is_dir: true },
            0,
            None,
            0,
        ));
        let mut each: Vec<(String, usize)> = Vec::new();
        for entry in &entries {
            let label = type_label(entry);
            match each.iter_mut().find(|k| k.0 == label) {
                Some(k) => k.1 += 1,
                None => each.push((label, 1)),
            }
        }
        each.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let counts = kind_counts(entries.iter());
        let counted: Vec<(String, usize)> = counts.iter().map(|k| (k.0.clone(), k.2)).collect();
        assert_eq!(counted, each);
    }
}
