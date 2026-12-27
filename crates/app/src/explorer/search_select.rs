// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Selecting in search results (#413) and opening a hit's folder from its Location (#398).
//!
//! The results use the file list's own [`Selection`], keyed by each hit's path below the search
//! root (`rel`, unique where names repeat across folders). Clicks with Ctrl and Shift, the keys,
//! Ctrl+A and the marquee make the same `Selection` calls as in a folder, and the actions (menu,
//! clipboard, drag, delete, shelf) take [`Explorer::selected_hits`].
//!
//! Until the user selects something, the hit under the cursor counts as selected, as the first
//! hit always did while results come in; the first gesture makes that the real selection.
//!
//! Nothing here runs per frame: rows only look their hit up in the selection. The hits as
//! entries `Selection` takes are made once per set of hits, when a gesture first needs them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use arke_core::{Entry, NavKind, SearchHit, SearchResults, Selection};
use gpui::{Bounds, Context, Modifiers, Pixels, ScrollStrategy, point, px};

use super::Explorer;
use super::similar::{hit_at_row, row_of_hit};

/// Most tabs one "Open file location in new tab" opens (#487, #695).
pub(crate) const MAX_LOCATION_TABS: usize = 8;

/// The hits, and the same hits as entries named by `rel` (what `Selection` takes).
type HitKeys = (Arc<Vec<Arc<SearchHit>>>, Arc<Vec<Entry>>);

/// The hit as an entry named by its path below the search root, as a row of an expanded folder is
/// named by its path from the folder shown. Reference counts only.
pub(super) fn rel_entry(hit: &SearchHit) -> Entry {
    let mut entry = hit.entry.clone();
    entry.name = Arc::clone(&hit.rel);
    entry
}

/// Why results come to the screen ([`Explorer::show_search_results`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fresh {
    /// They are a query's the user made, or its walk goes on: the cursor keeps its row.
    Query,
    /// The query on screen asked again because something changed on disk: nothing moves but what
    /// changed. The cursor and the row at the top stay on their hits, and results that are the
    /// same leave the ones on screen alone.
    Changed,
}

/// Where the results were scrolled to ([`Explorer::search_top`]).
struct SearchTop {
    /// The hit at the top.
    hit: usize,
    /// Where "Similar results" was.
    at: Option<usize>,
    top: Pixels,
    row_h: Pixels,
}

/// Where the hits that were shown are among the ones shown now.
struct Moves(Vec<Option<usize>>);

impl Moves {
    fn new(before: &[Arc<SearchHit>], now: &[Arc<SearchHit>]) -> Self {
        let at: HashMap<&str, usize> = now
            .iter()
            .enumerate()
            .map(|(ix, hit)| (&*hit.rel, ix))
            .collect();
        Self(
            before
                .iter()
                .map(|hit| at.get(&*hit.rel).copied())
                .collect(),
        )
    }

    /// Where hit `ix` is now.
    fn now(&self, ix: usize) -> Option<usize> {
        self.0.get(ix).copied().flatten()
    }

    /// The first hit from `ix` on that is still there: where it was, and where it is.
    fn next_there(&self, ix: usize) -> Option<(usize, usize)> {
        (ix..self.0.len()).find_map(|old| Some((old, self.now(old)?)))
    }
}

/// Puts the hits of `shown` in place of the equal ones in `results`, so what didn't change is the
/// same hit still.
fn keep_same_hits(shown: &[Arc<SearchHit>], results: &mut SearchResults) {
    let known: HashMap<&str, &Arc<SearchHit>> = shown.iter().map(|hit| (&*hit.rel, hit)).collect();
    let same = |a: &Entry, b: &Entry| {
        a.name == b.name
            && a.kind == b.kind
            && a.size == b.size
            && a.modified == b.modified
            && a.attributes == b.attributes
    };
    results.hits = Arc::new(
        results
            .hits
            .iter()
            .map(|hit| {
                let old = known.get(&*hit.rel).copied();
                Arc::clone(
                    old.filter(|old| same(&old.entry, &hit.entry))
                        .unwrap_or(hit),
                )
            })
            .collect(),
    );
}

/// Selection state of the search results (see the module docs).
#[derive(Default)]
pub(crate) struct SearchPick {
    /// The selected hits, by `rel`.
    pub(crate) selection: Selection,
    /// The user chose the selection. Until then the hit under the cursor counts as selected.
    pub(crate) picked: bool,
    /// The hits `keys` was made from, and the hits as entries named by `rel`.
    keys: Option<HitKeys>,
    /// The last press landed on this hit's Location (set by the cell, read by the row's
    /// handler, which runs after it).
    location_pressed: Option<usize>,
    /// Single-click mode: the press on this hit's Location opens the folder on release.
    location_click: Option<usize>,
}

impl Explorer {
    /// The hits as entries named by `rel`, which `Selection`'s index arguments refer to. Made
    /// again only when the hits changed (Arc clones: a few ms for 100k hits).
    pub(super) fn search_keys(&mut self) -> Option<Arc<Vec<Entry>>> {
        let hits = &self.search.results.as_ref()?.hits;
        if let Some((of, keys)) = &self.search_pick.keys
            && Arc::ptr_eq(of, hits)
        {
            return Some(Arc::clone(keys));
        }
        let keys: Arc<Vec<Entry>> = Arc::new(hits.iter().map(|hit| rel_entry(hit)).collect());
        self.search_pick.keys = Some((Arc::clone(hits), Arc::clone(&keys)));
        Some(keys)
    }

    /// A new query, or no results: nothing chosen yet, and nothing renamed.
    pub(super) fn reset_search_pick(&mut self) {
        self.search_pick = SearchPick::default();
        self.search.renamed.clear();
    }

    /// Whether hit `ix` is selected.
    pub(crate) fn hit_selected(&self, ix: usize, hit: &SearchHit) -> bool {
        if self.search_pick.picked {
            self.search_pick.selection.contains(&hit.rel)
        } else {
            self.search.cursor == Some(ix)
        }
    }

    /// Hit `ix` is selected (`false` past the end).
    pub(super) fn hit_ix_selected(&self, ix: usize) -> bool {
        self.search
            .results
            .as_ref()
            .and_then(|r| r.hits.get(ix))
            .is_some_and(|hit| self.hit_selected(ix, hit))
    }

    /// How many hits are selected.
    pub(crate) fn search_selected_count(&self) -> usize {
        if self.search_pick.picked {
            self.search_pick.selection.len()
        } else {
            usize::from(self.search_hit(self.search.cursor).is_some())
        }
    }

    /// The selected hits in list order, with their full paths.
    pub(crate) fn selected_hits(&self) -> Vec<(PathBuf, Arc<SearchHit>)> {
        let Some(results) = self.search.results.as_ref() else {
            return Vec::new();
        };
        let at = |hit: &Arc<SearchHit>| (results.root.join(&*hit.rel), Arc::clone(hit));
        if !self.search_pick.picked {
            return self
                .search_hit(self.search.cursor)
                .map(|h| at(&h))
                .into_iter()
                .collect();
        }
        if self.search_pick.selection.is_empty() {
            return Vec::new();
        }
        results
            .hits
            .iter()
            .filter(|hit| self.search_pick.selection.contains(&hit.rel))
            .map(at)
            .collect()
    }

    /// The selected hits with whether each is a folder (menus, the shelf).
    pub(crate) fn selected_hit_items(&self) -> Vec<(PathBuf, bool)> {
        self.selected_hits()
            .into_iter()
            .map(|(path, hit)| (path, hit.entry.is_dir_like()))
            .collect()
    }

    /// Dragged from hit `ix`: the selection if `ix` is in it, else just that hit.
    pub(crate) fn search_drag_items(&self, ix: usize) -> Vec<(PathBuf, bool)> {
        if self.hit_ix_selected(ix) {
            self.selected_hit_items()
        } else {
            self.path_at(ix).into_iter().collect()
        }
    }

    /// The first gesture makes the hit under the cursor the real selection, so Ctrl and Shift
    /// start from it.
    fn adopt_implicit(&mut self, keys: &[Entry]) {
        if self.search_pick.picked {
            return;
        }
        self.search_pick.picked = true;
        self.search_pick.selection = Selection::default();
        if let Some(ix) = self.search.cursor {
            self.search_pick.selection.select_only(keys, ix);
        }
    }

    /// Left press on hit `ix`, as in a folder's list (`press_selection` in
    /// `explorer/selection.rs`).
    pub(super) fn search_press(&mut self, ix: usize, m: Modifiers, click_count: usize) {
        self.similar.unfocus();
        self.press.on_release = None;
        let Some(keys) = self.search_keys() else {
            return;
        };
        self.adopt_implicit(&keys);
        self.press.on_release = super::selection::press_selection(
            &mut self.search_pick.selection,
            &keys,
            ix,
            m,
            click_count,
        )
        .map(|what| (ix, what));
        self.search.cursor = Some(ix);
    }

    /// A Ctrl+click on the selected hit `ix` was let go: it leaves the selection.
    pub(super) fn search_toggle(&mut self, ix: usize) {
        if let Some(keys) = self.search_keys() {
            self.search_pick.selection.toggle(&keys, ix);
        }
    }

    /// Whether the user selected some hit, so that every hit's check box shows; the one that only
    /// counts as selected until then shows its own.
    pub(super) fn search_picked_some(&self) -> bool {
        self.search_pick.picked && !self.search_pick.selection.is_empty()
    }

    /// A click on hit `ix`'s check box: in or out of the selection, as a Ctrl+click.
    pub(super) fn search_check(&mut self, ix: usize) {
        let Some(keys) = self.search_keys() else {
            return;
        };
        self.adopt_implicit(&keys);
        self.search_pick.selection.toggle(&keys, ix);
        self.search.cursor = Some(ix);
        self.press.on_release = None;
        self.similar.unfocus();
    }

    /// The header's check box: every hit, or none.
    pub(super) fn search_check_all(&mut self, all: bool) {
        if all {
            self.search_select_all();
        } else {
            self.search_pick.picked = true;
            self.search_pick.selection.clear();
            self.search.cursor = None;
        }
        self.similar.unfocus();
    }

    /// Selects only hit `ix` (arrow keys, a click inside a multi-selection, a right-click
    /// outside it).
    pub(super) fn search_select_only(&mut self, ix: usize) {
        let Some(keys) = self.search_keys() else {
            return;
        };
        self.search_pick.picked = true;
        self.search_pick.selection.select_only(&keys, ix);
        self.search.cursor = Some(ix);
        self.similar.unfocus();
    }

    /// Ctrl+arrows: the cursor goes to hit `ix`, and what is selected stays as it is. The hit the
    /// cursor was on, which counted as selected until the user chose, becomes the real selection
    /// first.
    pub(super) fn search_move_cursor(&mut self, ix: usize) {
        let Some(keys) = self.search_keys() else {
            return;
        };
        self.adopt_implicit(&keys);
        self.search_pick.selection.move_cursor(&keys, ix);
        self.search.cursor = Some(ix);
        self.similar.unfocus();
    }

    /// Right press on hit `ix`: selects only it unless it is selected already.
    pub(super) fn search_right_press(&mut self, ix: usize) {
        if !self.hit_ix_selected(ix) {
            self.search_select_only(ix);
        }
        self.search.cursor = Some(ix);
        self.similar.unfocus();
    }

    /// Shift+arrows: selects from the anchor to hit `ix`.
    pub(super) fn search_extend(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(keys) = self.search_keys() else {
            return;
        };
        let Some(last) = keys.len().checked_sub(1) else {
            return;
        };
        let ix = ix.min(last);
        self.adopt_implicit(&keys);
        self.search_pick.selection.extend_to(&keys, ix, false);
        self.search.cursor = Some(ix);
        self.similar.unfocus();
        let row = self.search_row_of(ix);
        self.search
            .scroll
            .scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Ctrl+A: every hit.
    pub(super) fn search_select_all(&mut self) {
        let Some(keys) = self.search_keys() else {
            return;
        };
        self.search_pick.picked = true;
        self.search_pick.selection.select_all(&keys);
    }

    /// Ctrl+Space: the hit under the cursor in or out of the selection.
    pub(super) fn search_toggle_cursor(&mut self) {
        let (Some(ix), Some(keys)) = (self.search.cursor, self.search_keys()) else {
            return;
        };
        self.adopt_implicit(&keys);
        self.search_pick.selection.toggle(&keys, ix);
    }

    /// Fresh results on screen, less what was deleted or moved away and in the order the header
    /// chose; `why` says what stays where it is. A selection the user made keeps the hits that are
    /// still there. Returns whether anything is shown otherwise than before.
    pub(super) fn show_search_results(&mut self, results: SearchResults, why: Fresh) -> bool {
        let mut results = self.with_renamed(self.without_gone(results));
        // The hits shown until now, when these are the same query's.
        let before = self
            .search
            .results
            .as_ref()
            .filter(|_| why == Fresh::Changed)
            .map(|shown| Arc::clone(&shown.hits));
        if let Some(shown) = &before {
            keep_same_hits(shown, &mut results);
            if self.already_lists(&results) {
                return false;
            }
        }
        let top = before.as_ref().and_then(|_| self.search_top());
        let results = self.arrange_results(results);
        let len = results.hits.len();
        let moves = before.map(|shown| Moves::new(&shown, &results.hits));
        self.search.cursor = match (self.search.cursor, &moves) {
            _ if len == 0 => None,
            // On its hit, or on the one now in its place.
            (Some(ix), Some(moves)) => Some(moves.next_there(ix).map_or(len - 1, |(_, now)| now)),
            (Some(ix), None) => Some(ix.min(len - 1)),
            // On "Similar results" (just opened): it stays there.
            (None, _) if self.similar_focused() => None,
            // The user took the selection away: a change elsewhere doesn't bring one.
            (None, Some(_)) if self.search_pick.picked => None,
            // Nothing is picked out of the whole shelf, as in a folder just opened.
            (None, _) if self.shows_shelf() && self.nothing_to_search() => None,
            (None, _) => Some(0),
        };
        self.search.results = Some(results);
        if let Some(moves) = moves {
            self.press_follows(&moves);
            if let Some(top) = top {
                self.keep_search_top(&top, &moves);
            }
        }
        self.sync_search_pick();
        true
    }

    /// Whether `results`, in relevance order and with the hits shown now in place of their equals
    /// ([`keep_same_hits`]), are what is listed.
    fn already_lists(&self, results: &SearchResults) -> bool {
        self.search.results.as_ref().is_some_and(|shown| {
            let hits = self.search.relevance.as_ref().unwrap_or(&shown.hits);
            shown.similar == results.similar
                && hits.len() == results.hits.len()
                && hits
                    .iter()
                    .zip(results.hits.iter())
                    .all(|(a, b)| Arc::ptr_eq(a, b))
        })
    }

    /// What a press left for its release goes on to its hit's new place.
    fn press_follows(&mut self, moves: &Moves) {
        self.press.on_release = self
            .press
            .on_release
            .take()
            .and_then(|(ix, what)| Some((moves.now(ix)?, what)));
        let pick = &mut self.search_pick;
        pick.location_pressed = pick.location_pressed.and_then(|ix| moves.now(ix));
        pick.location_click = pick.location_click.and_then(|ix| moves.now(ix));
    }

    /// Where the results are scrolled to; `None` at the very top, which stays the top.
    fn search_top(&self) -> Option<SearchTop> {
        let row_h = self.laid_out_row_height();
        let top = -self.search.scroll.0.borrow().base_handle.offset().y;
        if row_h <= px(0.) || top <= px(0.) {
            return None;
        }
        let at = self.similar_row().map(|(at, _)| at);
        // Not negative, and a row count.
        let row = (top / row_h).floor() as usize;
        // "Similar results" is no hit: the one under it.
        let hit = hit_at_row(row, at).unwrap_or(row);
        Some(SearchTop {
            hit,
            at,
            top,
            row_h,
        })
    }

    /// Scrolls so the hit that was at the top (or the next one still there) is where it was.
    fn keep_search_top(&self, was: &SearchTop, moves: &Moves) {
        let Some((old, now)) = moves.next_there(was.hit) else {
            return;
        };
        let by = self.search_row_of(now) as f32 - row_of_hit(old, was.at) as f32;
        let top = (was.top + was.row_h * by).max(px(0.));
        let state = self.search.scroll.0.borrow();
        let x = state.base_handle.offset().x;
        // The list clamps it to the end of the content when it paints.
        state.base_handle.set_offset(point(x, -top));
    }

    /// The hits changed: hits that left the results leave the selection, and the cursor follows
    /// its hit. When the cursor's hit left (deleted, moved) and nothing selected is left, the hit
    /// now in its place is selected, as after a delete in a folder.
    pub(super) fn sync_search_pick(&mut self) {
        if !self.search_pick.picked {
            return;
        }
        // Nothing was: nothing left.
        if self.search_pick.selection.is_empty() && self.search.cursor.is_none() {
            return;
        }
        let Some(keys) = self.search_keys() else {
            self.reset_search_pick();
            return;
        };
        self.search_pick.selection.retain_existing(&keys);
        // On "Similar results" there is no hit under the cursor.
        if self.similar_focused() {
            return;
        }
        let selection = &mut self.search_pick.selection;
        if let Some(ix) = selection.cursor_index(&keys, self.search.cursor) {
            self.search.cursor = Some(ix);
            return;
        }
        let Some(last) = keys.len().checked_sub(1) else {
            self.search.cursor = None;
            return;
        };
        let ix = self.search.cursor.unwrap_or(0).min(last);
        if selection.is_empty() {
            selection.select_only(&keys, ix);
        } else {
            selection.set_cursor_name(Some(Arc::clone(&keys[ix].name)));
        }
        self.search.cursor = Some(ix);
    }

    /// A marquee starts on empty space: without Ctrl the selection is cleared. Returns the
    /// selection it starts from (kept with Ctrl).
    pub(super) fn search_marquee_base(&mut self, additive: bool) -> Vec<Arc<str>> {
        let Some(keys) = self.search_keys() else {
            return Vec::new();
        };
        self.adopt_implicit(&keys);
        if !additive {
            self.search_pick.selection.clear();
            self.search.cursor = None;
        }
        self.search_pick.selection.names().cloned().collect()
    }

    /// The marquee covers `area` (list content coordinates): `base` and the hits it reaches
    /// into are selected, or with `toggle` (Ctrl, #1950) flipped.
    pub(super) fn apply_search_marquee(
        &mut self,
        area: Bounds<Pixels>,
        base: Vec<Arc<str>>,
        toggle: bool,
    ) {
        let Some(keys) = self.search_keys() else {
            return;
        };
        let at = self.similar_row().map(|(at, _)| at);
        let hits = self.marquee_rows(area, keys.len(), |row| hit_at_row(row, at));
        // The selection before the drag (kept with Ctrl) and the hits in the box.
        let selection = &mut self.search_pick.selection;
        let inside = hits
            .iter()
            .filter_map(|&ix| keys.get(ix).map(|e| Arc::clone(&e.name)));
        selection.select_names(super::marquee::marquee_selection(base, inside, toggle));
        if let Some(&last) = hits.last() {
            self.search.cursor = Some(last);
            self.similar.unfocus();
            selection.set_cursor_name(keys.get(last).map(|e| Arc::clone(&e.name)));
        }
    }

    // ───────────────────────── Location (#398) ─────────────────────────

    /// Records a press on hit `ix`'s Location; the row's own press handler runs next.
    pub(super) const fn on_location_pressed(&mut self, ix: usize) {
        self.search_pick.location_pressed = Some(ix);
    }

    /// The row's press: whether it landed on hit `ix`'s Location. Remembered for the release in
    /// single-click mode.
    pub(super) fn take_location_press(&mut self, ix: usize) -> bool {
        let on = self.search_pick.location_pressed.take() == Some(ix) && self.search.mode;
        self.search_pick.location_click = on.then_some(ix);
        on
    }

    /// Single-click mode, released on hit `ix`: whether the press was on its Location.
    pub(super) fn take_location_click(&mut self, ix: usize) -> bool {
        self.search_pick.location_click.take() == Some(ix) && self.search.mode
    }

    // ───────────────────────── Open file location (#487, #695) ─────────────────────────

    /// The folders the selected hits are in, in the order of the selection's first hit in each,
    /// with the names of the selected hits in that folder. One pass: a selection of 100k hits is
    /// grouped as fast as it is read.
    pub(crate) fn selected_hit_folders(&self) -> Vec<(PathBuf, Vec<Arc<str>>)> {
        let mut folders: Vec<(PathBuf, Vec<Arc<str>>)> = Vec::new();
        let mut at: HashMap<PathBuf, usize> = HashMap::new();
        for (path, hit) in self.selected_hits() {
            let Some(parent) = path.parent() else {
                continue;
            };
            let name = Arc::clone(&hit.entry.name);
            if let Some(&ix) = at.get(parent) {
                folders[ix].1.push(name);
            } else {
                at.insert(parent.to_path_buf(), folders.len());
                folders.push((parent.to_path_buf(), vec![name]));
            }
        }
        folders
    }

    /// "Open file location" on the selected hit: its folder here, with it selected (the menu
    /// offers it for one hit; with several, the first one's folder).
    pub(super) fn open_selected_hit_location(&mut self, cx: &mut Context<Self>) {
        if let Some((dir, names)) = self.selected_hit_folders().into_iter().next() {
            self.navigate_selecting_all(dir, NavKind::New, names, cx);
        }
    }

    /// "Open file location in new tab": one tab per folder the selected hits are in, the first
    /// folder's in front. Past [`MAX_LOCATION_TABS`] folders the rest are left out, so a select-all
    /// over a whole drive doesn't open hundreds of tabs.
    pub(super) fn open_selected_hit_locations_in_tabs(&mut self, cx: &mut Context<Self>) {
        let mut folders = self.selected_hit_folders();
        folders.truncate(MAX_LOCATION_TABS);
        if !folders.is_empty() {
            cx.emit(super::ExplorerEvent::OpenLocations { folders });
        }
    }

    /// Goes to hit `ix`'s folder and selects it there (Shift+Enter, a double-click on its
    /// Location).
    pub(super) fn open_hit_location(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(hit) = self.search_hit(Some(ix)) else {
            return;
        };
        let Some(root) = self.search.results.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        let path = root.join(&*hit.rel);
        if let Some(parent) = path.parent() {
            self.navigate_selecting(
                parent.to_path_buf(),
                NavKind::New,
                Some(Arc::clone(&hit.entry.name)),
                cx,
            );
        }
    }
}
