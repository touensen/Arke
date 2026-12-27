// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Similar results" in search results (#396) and in the folder's own filtered list (#1364).
//!
//! A search lists the names that have the text as typed, in every scope. Names that only have its
//! letters in order (fuzzy matches) wait behind one closed row after them, without a count, and
//! aren't looked for until it is opened: the usual search costs nothing more. When nothing matches
//! as typed, the similar names are listed right away under a note saying so. A query starting with
//! `'` asks for exact matches only and gets no such row.
//!
//! - The hits keep the exact ones first and the similar ones last
//!   ([`arke_core::SearchResults::similar`], `Filtered` for the folder's list), in any sort order.
//! - "This folder" keeps its view. In Details, the column view and the icons the row is between the
//!   items as it is between hits (after the groups, when grouped). The List view and the photo wall
//!   have no rows to put it between: it stays under the list.
//! - The row is a list row, not a hit: the menus, opening and the count in the status bar only see
//!   hits (so similar results left closed aren't counted). Rows and hits are converted for drawing
//!   and scrolling only, as with group headers (`explorer/groups.rs`).
//! - The keyboard stops on it like on a row (`Similar::focus`, with no hit under the cursor): Up
//!   and Down go through it, Enter and Space open or close it, and the cursor stays on it, so Down
//!   then goes to the first similar hit. Closed, it is the last stop.

use std::ops::Range;
use std::sync::Arc;

use arke_core::index_query::{self as iq, NameMatch};
use arke_core::{SearchHit, SearchSort};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, Pixels, ScrollStrategy,
    SharedString, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::groups::Groups;
use super::{Explorer, Step};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;

/// The extra row of a search's results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimilarRow {
    /// After the exact hits, closed: similar names aren't looked for.
    Closed,
    /// After the exact hits, open: the similar hits follow it.
    Open,
    /// Nothing matched as typed: a note above the similar hits.
    Only,
}

impl SimilarRow {
    /// The extra row of `listed` hits, the last `similar` of them similar ones, with the hit it
    /// comes before; `None` when there is none. `opened`: the similar ones were asked for;
    /// `possible`: the query can have any.
    pub(super) fn of(
        listed: usize,
        similar: usize,
        opened: bool,
        possible: impl FnOnce() -> bool,
    ) -> Option<(usize, Self)> {
        let exact = listed.saturating_sub(similar);
        if exact == 0 {
            return (similar > 0).then_some((0, Self::Only));
        }
        if !possible() {
            return None;
        }
        let open = opened || similar > 0;
        Some((exact, if open { Self::Open } else { Self::Closed }))
    }
}

/// `hits` in `sort` order, with the last `similar` of them (the similar matches) kept after the
/// others.
pub(crate) fn sort_hits(
    hits: &[Arc<SearchHit>],
    similar: usize,
    sort: SearchSort,
) -> Vec<Arc<SearchHit>> {
    let split = hits.len().saturating_sub(similar);
    let mut out = arke_core::sort_search_hits(&hits[..split], sort);
    out.extend(arke_core::sort_search_hits(&hits[split..], sort));
    out
}

/// Hit at list row `row` when the extra row is at `at`; `None` for the extra row itself.
pub(crate) const fn hit_at_row(row: usize, at: Option<usize>) -> Option<usize> {
    match at {
        Some(at) if row == at => None,
        Some(at) if row > at => Some(row - 1),
        _ => Some(row),
    }
}

/// List row of hit `ix` when the extra row is at `at`.
pub(crate) const fn row_of_hit(ix: usize, at: Option<usize>) -> usize {
    match at {
        Some(at) if ix >= at => ix + 1,
        _ => ix,
    }
}

/// What a cursor key does with the selection when it lands on a hit.
#[derive(Clone, Copy)]
enum Landing {
    /// Selects only the hit.
    Select,
    /// Shift: extends the selection to the hit.
    Extend,
    /// Ctrl: leaves the selection as it is.
    Cursor,
}

/// "Similar results"' own state: the query text it was opened for, the text nothing matched as
/// typed and whether the keyboard cursor is on its row. Only this module reads it; the scope
/// strip closes it and the search results' keys move off its row.
pub(super) struct Similar {
    /// Opened for this query text; another text closes it.
    open: Option<String>,
    /// Nothing in the subfolders matched this query text as typed, so the walk lists similar
    /// names instead (#396).
    fallback: Option<String>,
    /// The keyboard cursor is on the row (`search.cursor` is then `None`: the row isn't a hit).
    focus: bool,
}

impl Similar {
    pub(super) const fn new() -> Self {
        Self {
            open: None,
            fallback: None,
            focus: false,
        }
    }

    /// Closed, and no longer listed for a query that matched nothing as typed.
    pub(super) fn close(&mut self) {
        self.open = None;
        self.fallback = None;
    }

    /// The keyboard cursor left the row.
    pub(super) const fn unfocus(&mut self) {
        self.focus = false;
    }
}

impl Explorer {
    /// Whether similar results could add anything to the exact ones for the query typed.
    fn query_has_similar(&self) -> bool {
        // The clock only shifts date ranges, which doesn't change the name text.
        iq::has_similar(&self.parsed_query(iq::Clock::default()).text)
    }

    /// Whether the user opened similar results for the query typed.
    pub(super) fn similar_opened(&self) -> bool {
        self.similar.open.as_deref() == Some(self.query.as_str())
    }

    /// How the subfolder search matches names now: as typed, or fuzzily once similar results
    /// were opened or nothing matched as typed.
    pub(super) fn search_names(&self) -> NameMatch {
        let fallback = self.similar.fallback.as_deref() == Some(self.query.as_str());
        if self.similar_opened() || fallback {
            NameMatch::Similar
        } else {
            NameMatch::Exact
        }
    }

    /// The subfolder search's query.
    pub(super) fn search_query(&self) -> iq::Query {
        iq::Query {
            names: self.search_names(),
            ..self.parsed_query(crate::platform::sys::clock())
        }
    }

    /// The finished exact search found nothing in the subfolders: look for similar names instead.
    /// Returns whether it did (the empty result is then not shown).
    pub(super) fn fall_back_to_similar(&mut self, results: &arke_core::SearchResults) -> bool {
        if results.searching
            || !results.hits.is_empty()
            || self.search_names() != NameMatch::Exact
            || !self.query_has_similar()
        {
            return false;
        }
        self.similar.fallback = Some(self.query.clone());
        self.search.service.set_parsed(self.search_query());
        true
    }

    /// The extra row of the results on screen, with the hit (in the folder's own list, the item)
    /// it comes before; `None` when there is none.
    pub(crate) fn similar_row(&self) -> Option<(usize, SimilarRow)> {
        if !self.search.mode {
            return self.filter_similar_row();
        }
        let results = self.search.results.as_ref()?;
        let opened = self.similar_opened();
        SimilarRow::of(results.hits.len(), results.similar, opened, || {
            self.query_has_similar()
        })
    }

    /// Whether the keyboard cursor is on "Similar results" (and the row is there to be on).
    pub(crate) fn similar_focused(&self) -> bool {
        self.similar.focus
            && (self.search.mode || self.cursor.is_none())
            && matches!(
                self.similar_row(),
                Some((_, SimilarRow::Closed | SimilarRow::Open))
            )
    }

    /// Puts the keyboard cursor on "Similar results": no hit is under it then. In the folder's
    /// list, what was selected goes as `landing` says.
    fn focus_similar_row(&mut self, landing: Landing, cx: &mut Context<Self>) {
        self.similar.focus = true;
        if self.search.mode {
            self.search.cursor = None;
            let at = self.similar_row().map_or(0, |(at, _)| at);
            self.search
                .scroll
                .scroll_to_item(at, ScrollStrategy::Nearest);
        } else {
            self.cursor = None;
            match landing {
                Landing::Select => {
                    self.selection.clear();
                    self.selection.set_cursor_name(None);
                }
                // The anchor stays, so Shift goes on past the row.
                Landing::Extend | Landing::Cursor => self.selection.leave_cursor(),
            }
            if let Some(row) = self.similar_list_row() {
                self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            }
        }
        cx.notify();
    }

    /// The row stays under the folder's list, whose items run on past where it would be: in the
    /// List view's columns and on the photo wall.
    fn similar_is_apart(&self) -> bool {
        self.flow_active() || self.photos_active()
    }

    /// Where the row is in the folder's list, in the rows (or the icons' slots) it scrolls by;
    /// `None` where it isn't in it.
    fn similar_list_row(&self) -> Option<usize> {
        let (at, _) = self.similar_row()?;
        if self.similar_is_apart() {
            None
        } else if self.grid_active() {
            self.grid_groups()?.similar_slot()
        } else {
            Some(self.lead_rows(at))
        }
    }

    /// A cursor key in the folder's filtered list (see [`Self::search_move_by`]): the keys go
    /// where the view takes them, and stop on the row on the way past it.
    fn filter_move_by(
        &mut self,
        step: Step,
        landing: Landing,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Quick Look covers the list: from item to item.
        if self.quick_look.open {
            return false;
        }
        let Some((at, kind @ (SimilarRow::Closed | SimilarRow::Open))) = self.similar_row() else {
            return false;
        };
        let len = self.list_len();
        // Under the list, it is past the last item.
        let at = if self.similar_is_apart() { len } else { at };
        if self.similar_focused() {
            let to = match step {
                Step::First => Some(0),
                Step::Prev | Step::Left | Step::PageUp => at.checked_sub(1),
                Step::Next | Step::Right | Step::PageDown => (at < len).then_some(at),
                Step::Last => (at < len).then(|| len - 1),
            };
            let back = matches!(step, Step::Prev | Step::Left | Step::PageUp);
            let Some(ix) = to.and_then(|ix| self.skip_collapsed(ix, !back)) else {
                return true;
            };
            self.land_on(ix, landing, cx);
            return true;
        }
        let Some(cursor) = self.cursor else {
            return false;
        };
        let to = self.target(step, window);
        let stops = match step {
            Step::Next | Step::Right => cursor < at && (to >= at || to == cursor),
            Step::PageDown => cursor < at && at == len && (to >= at || to == cursor),
            Step::Last => kind == SimilarRow::Closed,
            Step::Prev | Step::Left => cursor >= at && to < at,
            Step::PageUp | Step::First => false,
        };
        if stops {
            self.focus_similar_row(landing, cx);
        }
        stops
    }

    /// A cursor key in a list that has "Similar results" to stop on: moves by list rows, the row
    /// included. Returns `false` (nothing done) without such a row, or where the folder's own
    /// list has no stop on the way, so the key moves by items as before.
    pub(super) fn search_move(
        &mut self,
        step: Step,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.search_move_by(step, Landing::Select, window, cx)
    }

    /// [`Self::search_move`] with Shift: landing on a hit extends the selection to it (#413).
    pub(super) fn search_extend_move(
        &mut self,
        step: Step,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.search_move_by(step, Landing::Extend, window, cx)
    }

    /// [`Self::search_move`] with Ctrl: landing on a hit leaves the selection as it is (D#1160).
    pub(super) fn search_cursor_move(
        &mut self,
        step: Step,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.search_move_by(step, Landing::Cursor, window, cx)
    }

    fn search_move_by(
        &mut self,
        step: Step,
        landing: Landing,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.search.mode {
            return self.filter_move_by(step, landing, window, cx);
        }
        if matches!(step, Step::Left | Step::Right) {
            return false;
        }
        let Some((at, SimilarRow::Closed | SimilarRow::Open)) = self.similar_row() else {
            return false;
        };
        let last = self.search_row_count().saturating_sub(1);
        let current = if self.similar_focused() {
            Some(at)
        } else {
            self.search.cursor.map(|ix| row_of_hit(ix, Some(at)))
        };
        let page = self.page_rows(window);
        let to = match step {
            Step::Prev => current.map_or(0, |r| r.saturating_sub(1)),
            Step::Next => current.map_or(0, |r| (r + 1).min(last)),
            Step::PageUp => current.map_or(0, |r| r.saturating_sub(page)),
            Step::PageDown => current.map_or(0, |r| (r + page).min(last)),
            Step::First => 0,
            Step::Last | Step::Left | Step::Right => last,
        };
        match hit_at_row(to, Some(at)) {
            None => self.focus_similar_row(landing, cx),
            Some(ix) => self.land_on(ix, landing, cx),
        }
        true
    }

    /// A cursor key goes to hit `ix`.
    fn land_on(&mut self, ix: usize, landing: Landing, cx: &mut Context<Self>) {
        match landing {
            Landing::Extend => self.extend_index(ix, cx),
            Landing::Select => self.select_index(ix, cx),
            Landing::Cursor => self.move_cursor_to(ix, cx),
        }
    }

    /// Rows in the results list: the hits and the extra row.
    pub(crate) fn search_row_count(&self) -> usize {
        let hits = self.search.results.as_ref().map_or(0, |r| r.hits.len());
        hits + usize::from(self.similar_row().is_some())
    }

    /// List row of hit `ix` (for scrolling to it).
    pub(crate) fn search_row_of(&self, ix: usize) -> usize {
        if self.search_grid_active() {
            return ix / self.measured.grid_cols.max(1);
        }
        row_of_hit(ix, self.similar_row().map(|(at, _)| at))
    }

    /// Opens or closes "Similar results" (a click on the row, or a screen reader's expand and
    /// collapse).
    pub(crate) fn toggle_similar(&mut self, cx: &mut Context<Self>) {
        match self.similar_row() {
            Some((_, SimilarRow::Closed)) => {
                self.similar.open = Some(self.query.clone());
                if self.search.global {
                    self.run_global(cx);
                } else {
                    self.match_names_again(cx);
                }
            }
            Some((_, SimilarRow::Open)) => {
                self.similar.open = None;
                if self.search.mode {
                    self.drop_similar_hits();
                } else {
                    self.filter.drop_similar();
                }
                if self.search.global {
                    self.pc_similar_closed(cx);
                } else {
                    self.match_names_again(cx);
                }
            }
            Some((_, SimilarRow::Only)) | None => return,
        }
        cx.notify();
    }

    /// Similar names were opened or closed: asks the subfolder search, or the filter of the
    /// folder's list, for the names wanted now. What the filter has already is kept.
    fn match_names_again(&mut self, cx: &mut Context<Self>) {
        if self.search.mode {
            if self.searches_tags() {
                self.search_tagged(super::search_select::Fresh::Changed, cx);
            } else if self.search.root.is_some() {
                self.search.service.set_parsed(self.search_query());
            }
            return;
        }
        self.ensure_filtered(cx);
        self.drop_filtered_out();
        self.resolve_cursor();
    }

    /// Takes the similar hits off the results on screen (closing them needs no search).
    fn drop_similar_hits(&mut self) {
        let Some(results) = self.search.results.as_mut() else {
            return;
        };
        if results.similar == 0 {
            return;
        }
        let exact = results.hits.len().saturating_sub(results.similar);
        results.hits = Arc::new(results.hits[..exact].to_vec());
        results.matched = u32::try_from(exact).unwrap_or(u32::MAX);
        results.similar = 0;
        // The relevance order has the exact ones first too.
        if let Some(relevance) = self.search.relevance.take() {
            let kept = relevance[..exact.min(relevance.len())].to_vec();
            self.search.relevance = Some(Arc::new(kept));
        }
        self.search.cursor = self.search.cursor.and_then(|ix| {
            if ix < exact {
                Some(ix)
            } else {
                exact.checked_sub(1)
            }
        });
        self.sync_search_pick();
    }

    /// Rows `range` of the folder's filtered list with the extra row (`kind`) among them, before
    /// item `at`: the items before it, in their `groups` when grouped, then the row and the
    /// similar items.
    pub(super) fn render_rows_around_similar(
        &mut self,
        (at, kind): (usize, SimilarRow),
        groups: Option<&Groups>,
        range: Range<usize>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let lead = groups.map_or(at, |g| g.rows.len());
        let mut out = Vec::with_capacity(range.len());
        if range.start < lead {
            let rows = range.start..range.end.min(lead);
            if let Some(groups) = groups {
                out.extend(self.render_grouped_rows(groups, rows, focused, cx));
            } else {
                out.extend(self.render_rows(rows, focused, cx));
            }
        }
        if range.contains(&lead) {
            out.push(self.similar_row_element(lead, kind, None, focused, cx));
        }
        if range.end > lead + 1 {
            // The row takes a place the items don't count.
            let item = |row: usize| row - lead - 1 + at;
            let items = item(range.start.max(lead + 1))..item(range.end);
            out.extend(self.render_rows(items, focused, cx));
        }
        out
    }

    /// `list`, a view without rows of items, with the extra row under it.
    pub(super) fn with_similar_below(
        &self,
        list: AnyElement,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((at, kind)) = self.similar_row() else {
            return list;
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(list)
            .child(
                div()
                    .flex_none()
                    .px(theme::list_inset())
                    .child(self.similar_row_element(at, kind, None, focused, cx)),
            )
            .into_any_element()
    }

    /// How much of the list's height [`Self::with_similar_below`] takes.
    pub(super) fn similar_below_height(&self) -> Pixels {
        if self.similar_is_apart() && self.similar_row().is_some() {
            self.row_height()
        } else {
            Pixels::ZERO
        }
    }

    /// The extra row at list row `row`: "Similar results" with a chevron, opened and closed by a
    /// click, or the note that nothing matched as typed. As high as a row, or `height` (a slot of
    /// the icons).
    pub(super) fn similar_row_element(
        &self,
        row: usize,
        kind: SimilarRow,
        height: Option<Pixels>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shell = div()
            .id(("similar-row", row))
            .debug_selector(|| "similar-row".to_owned())
            // As wide as the hit rows: Details rows end with their last column.
            .map(|d| match self.measured.cols {
                Some(c) => d.w(c.row).flex_none(),
                None => d.w_full(),
            })
            .h(height.unwrap_or_else(|| self.row_height()))
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, _| {
                    // Not a press on empty space: no marquee.
                    this.press.row = true;
                }),
            );
        if kind == SimilarRow::Only {
            let note = t!("list.similar_only").into_owned();
            return shell
                .a11y(gpui::Role::Heading, note.clone())
                .aria_level(1)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(note),
                )
                .into_any_element();
        }
        let open = kind == SimilarRow::Open;
        // Under the cursor it looks and reads like a hit under the cursor (search rows show the
        // cursor as the selection), with the same inset highlight.
        let on = self.similar_focused();
        let group = SharedString::from(format!("similar-row-{row}"));
        let wash = super::view::cells::row_wash(row, &group, on, false, focused, None);
        shell
            .a11y_item(row, on, on, || t!("list.similar").into_owned())
            .a11y_open_close(open, cx.entity().downgrade(), |this, _, cx| {
                this.toggle_similar(cx);
            })
            .group(group)
            .relative()
            .cursor_pointer()
            .child(wash)
            .child(
                div()
                    .size(theme::tree_chevron())
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path(Icon::ChevronRight.path())
                            .size(theme::icon_sm())
                            .text_color(theme::text_subtle())
                            .with_transformation(gpui::Transformation::rotate(gpui::radians(
                                if open {
                                    std::f32::consts::FRAC_PI_2
                                } else {
                                    0.
                                },
                            ))),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_14())
                    .text_color(theme::text_muted())
                    .child(t!("list.similar").into_owned()),
            )
            .child(div().flex_1().h(px(1.)).bg(theme::line()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&this.list_focus, cx);
                // The cursor goes there, as on a clicked hit.
                this.focus_similar_row(Landing::Select, cx);
                this.toggle_similar(cx);
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The extra row sits between hits: rows and hits convert both ways around it.
    #[test]
    fn rows_skip_the_similar_row() {
        // Two exact hits, the row, then similar hits.
        assert_eq!(hit_at_row(0, Some(2)), Some(0));
        assert_eq!(hit_at_row(1, Some(2)), Some(1));
        assert_eq!(hit_at_row(2, Some(2)), None);
        assert_eq!(hit_at_row(3, Some(2)), Some(2));
        assert_eq!(row_of_hit(1, Some(2)), 1);
        assert_eq!(row_of_hit(2, Some(2)), 3);
        // The note above similar hits only.
        assert_eq!(hit_at_row(0, Some(0)), None);
        assert_eq!(hit_at_row(1, Some(0)), Some(0));
        assert_eq!(row_of_hit(0, Some(0)), 1);
        // No row.
        assert_eq!(hit_at_row(5, None), Some(5));
        assert_eq!(row_of_hit(5, None), 5);
    }
}
