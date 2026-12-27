// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The tab's side of the shelf (`shelf.rs`): adding the selection, "Copy here" / "Move here" into
//! the current folder, and the shelf's own list.
//!
//! The shelf's list is a pane's search results with what is on the shelf for hits (`search.rs`):
//! the items come from many folders, and everything the results do (their columns and order, the
//! selection, drags, the preview, renaming) works on them. It has no folder of its own
//! ([`Explorer::current_path`] is `None`), other folders open beside it, and taking an item out of
//! it (Delete) takes it off the shelf and leaves the file alone.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, Window};
use rust_i18n::t;

use super::search_select::Fresh;
use super::tagging::Listed;
use super::{AddToShelf, Explorer};
use crate::shelf::ShelfStore;

impl Explorer {
    /// The pane lists what is on the shelf.
    pub(crate) const fn shows_shelf(&self) -> bool {
        self.search.shelf.is_some()
    }

    /// Lists the shelf in this pane in place of its folder, and goes on listing it as items come
    /// and go.
    pub(crate) fn show_shelf_items(&mut self, cx: &mut Context<Self>) {
        if self.shows_shelf() {
            return;
        }
        self.reset_filter(cx);
        let store = ShelfStore::global(cx);
        self.search.shelf = Some(cx.observe(&store, |this, _, cx| {
            this.list_shelf(Fresh::Changed, cx);
        }));
        self.locked = true;
        self.set_search_mode(true, cx);
        // The card marks what the list leaves out: the files that are gone.
        self.recheck_shelf(cx);
    }

    /// Lists what is on the shelf, less what the box's text leaves out. Each item is looked at
    /// where it is, in the background, and one that isn't there is left out.
    pub(super) fn list_shelf(&mut self, why: Fresh, cx: &mut Context<Self>) {
        // Every item is looked at afresh, so nothing is kept of what was deleted or renamed.
        self.search.gone.clear();
        self.search.renamed.clear();
        let mut query = self.search_query();
        let store = ShelfStore::global(cx);
        let items = store.read(cx).shelf().items().iter();
        let mut paths: Vec<PathBuf> = items.map(|item| item.path.clone()).collect();
        Self::keep_tagged(&mut query, &mut paths, cx);
        let listed = Listed {
            paths,
            root: PathBuf::new(),
            in_order: true,
            revision: self.tags_revision(cx),
        };
        self.look_at(listed, query, why, cx);
    }

    /// Delete in the shelf's list: the selected items leave the shelf, and the files stay.
    pub(super) fn take_selected_off_shelf(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected_hits();
        let paths: Vec<PathBuf> = targets.into_iter().map(|(path, _)| path).collect();
        let taken = ShelfStore::global(cx).update(cx, |s, cx| s.remove_all(&paths, cx));
        if taken > 0 {
            self.notice.text = Some(tn!("shelf.taken_off", taken).into_owned());
            cx.notify();
        }
    }

    /// Selected items (or search results) with whether each is a folder.
    fn shelf_targets(&self) -> Vec<(PathBuf, bool)> {
        if self.search.mode {
            return self.selected_hit_items();
        }
        let (Some(model), Some(view)) = (self.model.as_ref(), self.view()) else {
            return Vec::new();
        };
        view.iter()
            .filter(|e| self.selection.contains(&e.name))
            .map(|e| (model.path.join(&*e.name), e.is_dir_like()))
            .collect()
    }

    /// Ctrl+Shift+A and "Add to shelf": puts the selection on the shelf (paths only).
    pub(super) fn add_to_shelf(&mut self, _: &AddToShelf, _: &mut Window, cx: &mut Context<Self>) {
        self.add_selection_to_shelf(cx);
    }

    fn add_selection_to_shelf(&mut self, cx: &mut Context<Self>) {
        let targets = self.shelf_targets();
        self.add_paths_to_shelf(targets, cx);
    }

    /// Puts these items on the shelf and says how many were new.
    pub(super) fn add_paths_to_shelf(
        &mut self,
        targets: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let count = targets.len();
        let added = ShelfStore::global(cx).update(cx, |s, cx| s.add(targets, cx));
        self.notice.text = Some(if added == 0 {
            tn!("shelf.already", count).into_owned()
        } else {
            tn!("shelf.added", added).into_owned()
        });
        cx.notify();
    }

    /// "Copy here" / "Move here": `paths`, items on the shelf that still exist, into the current
    /// folder. Moved items leave the shelf once the move is done; copies stay for the next folder.
    pub(crate) fn shelf_to_here(
        &mut self,
        paths: &[PathBuf],
        is_move: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(dest) = self.current_path().map(PathBuf::from) else {
            return;
        };
        // Items already in this folder stay put; the rest go.
        let paths: Vec<PathBuf> = paths
            .iter()
            .filter(|p| p.parent() != Some(dest.as_path()) && !dest.starts_with(p))
            .cloned()
            .collect();
        if paths.is_empty() {
            self.notice.text = Some(t!("shelf.nothing_to_do").into_owned());
            cx.notify();
            return;
        }
        if is_move {
            ShelfStore::global(cx).update(cx, |s, _| s.note_moving(&paths));
        }
        self.run_told_transfer(paths, dest, is_move, cx);
    }

    /// Items dragged onto the Shelf row.
    pub(crate) fn add_dropped_to_shelf(
        &mut self,
        items: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        self.add_paths_to_shelf(items, cx);
    }

    /// Paths dragged from item `ix` (see `drag_paths`) with whether each is a folder. Read from
    /// the list shown, so nested rows of the Details tree (named by relative path) count too.
    pub(crate) fn drag_items(&self, ix: usize) -> Vec<(PathBuf, bool)> {
        if self.search.mode {
            return self.search_drag_items(ix);
        }
        let (Some(model), Some(view)) = (self.model.as_ref(), self.view()) else {
            return Vec::new();
        };
        if !view
            .get(ix)
            .is_some_and(|e| self.selection.contains(&e.name))
        {
            return self.path_at(ix).into_iter().collect();
        }
        view.iter()
            .filter(|e| self.selection.contains(&e.name))
            .map(|e| (model.path.join(&*e.name), e.is_dir_like()))
            .collect()
    }

    /// After a file operation: items on the shelf may have moved or been deleted.
    pub(super) fn recheck_shelf(&self, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.services.fs);
        ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
    }
}
