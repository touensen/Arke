// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The search box's search below the folder shown (subfolders) or across the PC (the index):
//! whether one is on, the walk it runs, its results and their order.
//!
//! The scopes and the search panel are in `scope.rs`, what is selected in the results in
//! `search_select.rs`, and the similar results in `similar.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::{SearchHit, SearchResults, SearchService, SearchSort};
use gpui::{Context, ScrollStrategy, UniformListScrollHandle};

use super::search_select::Fresh;
use super::{Explorer, similar};

/// A pane's search: its mode, the walk and what it found. The search ends with
/// [`Search::end`], which drops all of it at once.
pub(crate) struct Search {
    /// Walks the folders below the root and reports results.
    pub(super) service: SearchService,
    /// The filter box is in search mode (subfolders or this PC).
    pub(crate) mode: bool,
    /// A scope chosen with nothing typed yet (Ctrl+F with subfolders as the default, the scope
    /// panel): shown in the box, applied with the first character, so until then the list stays
    /// the folder's (#795). `mode` is off meanwhile.
    pub(crate) waiting: Option<super::scope::Scope>,
    /// Search scope is the whole PC (`mode` is also true; results come from the index).
    pub(super) global: bool,
    /// Root and include-hidden flag of the running walk. If neither changes, only the query is
    /// updated.
    pub(super) root: Option<(PathBuf, bool)>,
    /// "Search in this folder": the subfolder search walks this folder (below the one shown)
    /// instead of the folder shown. Cleared when search mode ends.
    pub(super) within: Option<PathBuf>,
    /// The search a restored tab was left with, until the pane is shown and runs it
    /// (`kept_search.rs`). Typing, or going to another folder, drops it.
    pub(super) kept: Option<crate::settings::SessionSearch>,
    /// What the search found, in the order shown.
    pub(crate) results: Option<SearchResults>,
    /// The order a header click chose for the results (#55); `None` keeps the relevance order.
    /// Ends with search mode.
    pub(crate) sort: Option<SearchSort>,
    /// The hits of `results` in relevance order, kept while `sort` reorders them (a click back
    /// to relevance doesn't search again).
    pub(super) relevance: Option<Arc<Vec<Arc<SearchHit>>>>,
    /// Deleted or moved away since the walk started: the walk doesn't watch for changes, so
    /// hits at or below these are left out of every result until the next fresh walk. Across
    /// the PC, until the index finds something there again (`scope.rs`).
    pub(super) gone: Vec<PathBuf>,
    /// Hits renamed since the query was typed: they stay listed (`search_rename.rs`).
    pub(super) renamed: Vec<super::search_rename::RenamedHit>,
    /// Something below the root was renamed since the walk: the next query walks again.
    pub(super) stale: bool,
    /// The results are what has the tags asked for (`tagging/search.rs`), not the walk's or the
    /// index's.
    pub(super) tagged: Option<super::tagging::TagSearch>,
    /// The results are what is on the shelf (`shelf_ops.rs`), listed again whenever it changes
    /// for as long as this is held. `mode` is on meanwhile, with nothing typed too.
    pub(super) shelf: Option<gpui::Subscription>,
    /// The keyboard cursor in the results.
    pub(crate) cursor: Option<usize>,
    /// The results list's scroll position.
    pub(super) scroll: UniformListScrollHandle,
}

impl Search {
    pub(super) fn new(service: SearchService) -> Self {
        Self {
            service,
            mode: false,
            waiting: None,
            global: false,
            root: None,
            within: None,
            kept: None,
            results: None,
            sort: None,
            relevance: None,
            gone: Vec::new(),
            renamed: Vec::new(),
            stale: false,
            tagged: None,
            shelf: None,
            cursor: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// Search mode ended: the walk stops and its root, results and order go; the next search
    /// starts with subfolders again.
    pub(super) fn end(&mut self) {
        self.service.stop();
        self.root = None;
        self.within = None;
        self.results = None;
        self.sort = None;
        self.relevance = None;
        self.gone.clear();
        self.renamed.clear();
        self.stale = false;
        self.tagged = None;
        self.shelf = None;
        self.cursor = None;
        self.global = false;
    }
}

impl Explorer {
    /// The list holds a search's results: `mode`, less the shelf's list, which is there without
    /// anything searched for.
    pub(crate) const fn searching(&self) -> bool {
        self.search.mode && !self.shows_shelf()
    }

    /// What this pane holds, for the problem report's memory line: the items its folder lists,
    /// and what its subfolder search keeps. Counts kept as they change, so this walks nothing.
    pub(crate) fn memory_held(&self) -> (usize, &arke_core::search::Footprint) {
        let listed = self.model.as_ref().map_or(0, |m| m.entries.len());
        (listed, self.search.service.footprint())
    }

    pub(super) fn set_search_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.search.mode == on {
            return;
        }
        self.search.mode = on;
        self.refresh_placeholders(&rust_i18n::locale(), cx);
        if on {
            self.update_search(cx);
        } else {
            self.search.end();
            self.reset_search_pick();
            self.pc_query.close();
        }
        self.ensure_filtered(cx);
        self.resolve_cursor();
        cx.notify();
    }

    /// Updates the subfolder search for the current query and folder. Rewalks only when the root or
    /// hidden setting changes.
    pub(super) fn update_search(&mut self, cx: &mut Context<Self>) {
        // A new query starts a new selection.
        self.reset_search_pick();
        if self.shows_shelf() {
            self.list_shelf(Fresh::Query, cx);
            return;
        }
        if self.search.global {
            self.run_global(cx);
            return;
        }
        if self.nothing_to_search() {
            // No query means no walk; keep an existing walk so typing again doesn't restart it.
            self.search.tagged = None;
            self.search.results = None;
            self.search.cursor = None;
            if self.search.root.is_some() {
                self.search
                    .service
                    .set_query("", crate::platform::sys::clock());
            }
            cx.notify();
            return;
        }
        if self.search_tagged(super::search_select::Fresh::Query, cx) {
            return;
        }
        let Some(root) = self
            .search
            .within
            .clone()
            .or_else(|| self.current_path().map(Path::to_path_buf))
        else {
            return;
        };
        let key = (root.clone(), self.display.show_hidden);
        // Names as typed first; similar ones once asked for (#396, `explorer/similar.rs`).
        let query = self.search_query();
        // The folder's own items as the pane lists them: the index may not have a file just made
        // there yet (#1216). Only a shared reference, so a key typed costs nothing.
        let listing = self.root_listing(&root);
        if self.search.root.as_ref() == Some(&key) && !self.search.stale {
            self.search.service.set_listed(query, listing);
        } else {
            self.search.stale = false;
            self.search
                .service
                .start_listed(root, self.display.show_hidden, query, listing);
            self.search.root = Some(key);
            self.search.gone.clear();
        }
        self.search.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.search.cursor = None;
        self.similar.unfocus();
    }

    /// What the pane lists for `root`, when that is the folder it shows and the listing is
    /// complete and made under the rules in force: the first level of a search there. It holds
    /// the items the pane shows, so what the pane hides (dot-prefixed names or protected files,
    /// when those settings are on) is not in the first level either. While another listing is
    /// on its way (a setting just changed what it holds) there is none, and the index or the
    /// walk gives the first level as before.
    fn root_listing(&self, root: &Path) -> Option<arke_core::RootListing> {
        if self.pending.is_some()
            || self.display.hidden_rules != arke_core::entry::hidden_rules_version()
        {
            return None;
        }
        self.model
            .as_ref()
            .filter(|m| m.complete && m.path == root)
            .map(|m| Arc::clone(&m.entries))
    }

    pub(crate) fn handle_search(&mut self, results: SearchResults, cx: &mut Context<Self>) {
        if !self.search.mode
            || self.search.global
            || results.generation != self.search.service.current_gen()
        {
            return;
        }
        if self.fall_back_to_similar(&results) {
            self.search.results = None;
            self.search.cursor = None;
            self.reset_search_pick();
            cx.notify();
            return;
        }
        self.show_search_results(results, Fresh::Query);
        cx.notify();
    }

    /// Fresh results in the order the header chose (they arrive in relevance order). Sorting a
    /// few thousand hits takes about a millisecond, and only happens once a header was clicked.
    pub(super) fn arrange_results(&mut self, mut results: SearchResults) -> SearchResults {
        self.search.relevance = None;
        if let Some(sort) = self.search.sort {
            self.search.relevance = Some(Arc::clone(&results.hits));
            results.hits = Arc::new(similar::sort_hits(&results.hits, results.similar, sort));
        }
        results
    }

    /// A search results header was clicked: sort by that column, flip it, or (a third click) go
    /// back to relevance. The results on screen are reordered without searching again (unless "this
    /// PC" found more than it lists, see [`Self::pc_sorted`]), and the cursor stays on its hit.
    pub(crate) fn click_search_header(
        &mut self,
        column: arke_core::SearchColumn,
        cx: &mut Context<Self>,
    ) {
        self.search.sort = arke_core::SearchSort::after_click(self.search.sort, column);
        let Some(results) = self.search.results.as_mut() else {
            cx.notify();
            return;
        };
        let at = self
            .search
            .cursor
            .and_then(|ix| results.hits.get(ix).cloned());
        let relevance = self
            .search
            .relevance
            .take()
            .unwrap_or_else(|| Arc::clone(&results.hits));
        match self.search.sort {
            Some(sort) => {
                results.hits = Arc::new(similar::sort_hits(&relevance, results.similar, sort));
                self.search.relevance = Some(relevance);
            }
            None => results.hits = relevance,
        }
        if let Some(hit) = at
            && let Some(ix) = results.hits.iter().position(|h| Arc::ptr_eq(h, &hit))
        {
            self.search.cursor = Some(ix);
            let row = self.search_row_of(ix);
            self.search
                .scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        } else {
            self.search.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.pc_sorted(cx);
        cx.notify();
    }

    /// Whether the hit (below `root`) was deleted or moved away.
    pub(super) fn hit_gone(&self, root: &Path, hit: &arke_core::SearchHit) -> bool {
        let path = root.join(&*hit.rel);
        self.search
            .gone
            .iter()
            .any(|g| arke_core::path::is_within(&path, g))
    }

    /// `results` without hits that were deleted or moved away (see `Search::gone`).
    pub(crate) fn without_gone(&self, mut results: SearchResults) -> SearchResults {
        if self.search.gone.is_empty() {
            return results;
        }
        let gone = |hit: &arke_core::SearchHit| self.hit_gone(&results.root, hit);
        if results.hits.iter().any(|hit| gone(hit)) {
            // The similar ones stay last and counted apart.
            let split = results.hits.len().saturating_sub(results.similar);
            results.similar = results.hits[split..]
                .iter()
                .filter(|hit| !gone(hit))
                .count();
            let kept: Vec<_> = results
                .hits
                .iter()
                .filter(|hit| !gone(hit))
                .cloned()
                .collect();
            let dropped = results.hits.len() - kept.len();
            results.matched = results
                .matched
                .saturating_sub(u32::try_from(dropped).unwrap_or(u32::MAX));
            results.hits = Arc::new(kept);
        }
        results
    }

    /// Items an operation deleted or moved away leave the search results now, and stay out of
    /// later results of the same walk.
    pub(crate) fn forget_search_hits(&mut self, removed: &[PathBuf], cx: &mut Context<Self>) {
        if removed.is_empty() || !self.search.mode {
            return;
        }
        self.search.gone.extend(removed.iter().cloned());
        self.pc_query.leave_out(removed);
        if let Some(results) = self.search.results.take() {
            let results = self.without_gone(results);
            // The relevance order loses them too.
            if let Some(relevance) = self.search.relevance.take() {
                let kept: Vec<_> = relevance
                    .iter()
                    .filter(|hit| !self.hit_gone(&results.root, hit))
                    .cloned()
                    .collect();
                self.search.relevance = Some(Arc::new(kept));
            }
            let len = results.hits.len();
            self.search.cursor = self
                .search
                .cursor
                .filter(|_| len > 0)
                .map(|ix| ix.min(len.saturating_sub(1)));
            self.search.results = Some(results);
            self.sync_search_pick();
        }
        cx.notify();
    }
}
