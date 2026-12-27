// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The List view (#364), as File Explorer's List: each item a small icon and its name, running
//! down a column and on into the next, the columns side by side and the list scrolling sideways
//! (the mouse wheel too). Its geometry lives here, free of GPUI state so it can be unit tested;
//! `view/flow.rs` draws it.
//!
//! - **Columns:** as many rows as the list's height holds; each column as wide as its own longest
//!   name needs, as Explorer sizes its List columns (#1736), between [`min_cell()`] and the list's
//!   width ([`max_cell()`]). Longer names are cut off and show whole in a tooltip. Only the
//!   columns drawn are measured, a few of their longest names (by length, [`longest`]) each, kept
//!   per name while the folder's list changes; and the names with tags after them, however short,
//!   with those tags (a folder where nothing is tagged looks none up). The columns before them are only placed, from the
//!   length of their longest name ([`column_estimate`]), and measured once drawn, the list scrolled
//!   by what that changed so nothing on screen moves ([`FlowState::lay_out`]): End in a folder of
//!   100,000 items costs a scan of the names' lengths and the measurements of a screen.
//! - **Drawing:** only the columns in view (and one on each side) are laid out; blank spacers
//!   stand in for the others, so the list's width and its scrollbar are right.
//! - **Keys:** Up and Down go to the previous and next item (on into the next column), Left and
//!   Right to the item beside in the column before or after, Page Up and Page Down a screen of
//!   columns, as in Explorer.
//! - **Marquee:** the box selects the items whose cells it reaches into ([`Flow::hits`]).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use gpui::{Bounds, Context, Pixels, ScrollStrategy, SharedString, Size, Window, px};

use super::groups::ListOf;
use super::{Explorer, Step, ViewList, ViewMode};

/// The narrowest cell an item takes (icon, a short name and the row's padding).
pub(super) fn min_cell() -> Pixels {
    crate::theme::width_for_text(140.)
}

/// The widest a column gets: the list's width (`view_w`) less the blank before the first column
/// (`left`) and the gap after it, so a column always fits in view whole. A longer name is cut off,
/// and its tooltip has it whole.
pub(super) fn max_cell(view_w: Pixels, left: Pixels, gap: Pixels) -> Pixels {
    (view_w - left - gap).max(min_cell())
}

/// Blank between two columns, so the highlights of items side by side don't touch.
pub(super) fn column_gap() -> Pixels {
    crate::theme::s_8()
}

/// How many of a column's longest names are measured for its width: names of the same length can
/// differ in width (wide letters), so a few of them, not only the longest.
pub(super) const MEASURED: usize = 4;

/// Items in a column of an area `height` high, rows `row_h` high: as many as fit between the
/// margins, at least one.
pub(crate) fn rows_in(height: Pixels, row_h: Pixels, margins: Margins) -> usize {
    let room = height - margins.top - margins.bottom;
    if row_h > Pixels::ZERO && room > Pixels::ZERO {
        ((room / row_h).floor() as usize).max(1)
    } else {
        1
    }
}

/// The widest a row of `items` needs for its name and what is drawn after it (`extra`, its tags):
/// of a few of the longest names (`width`), and of the items with something after their names,
/// however short those are. `None` as soon as `width` has none, before anything else is looked
/// at.
fn widest_row(
    items: &[Entry],
    mut width: impl FnMut(&Entry) -> Option<Pixels>,
    extra: &impl Fn(&Entry) -> Pixels,
) -> Option<Pixels> {
    let longest = longest(items, MEASURED);
    let mut widest = Pixels::ZERO;
    for &ix in &longest {
        let entry = items.get(ix)?;
        widest = widest.max(width(entry)? + extra(entry));
    }
    for (ix, entry) in items.iter().enumerate() {
        let more = extra(entry);
        if more > Pixels::ZERO && !longest.contains(&ix) {
            widest = widest.max(width(entry)? + more);
        }
    }
    Some(widest)
}

/// A column's cell for its `items`: what the widest of their longest names (`measure`) needs
/// besides `chrome` and what is drawn after the name (`extra`), between `min` and `cap`.
pub(crate) fn column_cell(
    items: &[Entry],
    chrome: Pixels,
    bounds: (Pixels, Pixels),
    mut measure: impl FnMut(&Entry) -> Pixels,
    extra: &impl Fn(&Entry) -> Pixels,
) -> Pixels {
    let widest = widest_row(items, |entry| Some(measure(entry)), extra).unwrap_or(Pixels::ZERO);
    fit(chrome + widest, bounds)
}

/// A column's cell as [`column_cell`] has it, from names measured before (`known`); `None` as
/// soon as one of them wasn't, so a column that has to be placed costs a lookup.
pub(crate) fn column_known(
    items: &[Entry],
    chrome: Pixels,
    bounds: (Pixels, Pixels),
    known: impl FnMut(&Entry) -> Option<Pixels>,
    extra: &impl Fn(&Entry) -> Pixels,
) -> Option<Pixels> {
    let widest = widest_row(items, known, extra)?;
    Some(fit(chrome + widest, bounds))
}

/// A cell `wanted` wide kept between `min` and `cap`.
fn fit(wanted: Pixels, (min, cap): (Pixels, Pixels)) -> Pixels {
    wanted.max(min).min(cap.max(min))
}

/// A column's cell reckoned from the length of the longest name in `items` alone, `per_byte` a
/// byte, besides `chrome` and between `min` and `cap`: only to place a column that isn't drawn,
/// never to draw one, so no text is shaped and a name is never cut off by it.
pub(crate) fn column_estimate(
    items: &[Entry],
    chrome: Pixels,
    bounds: (Pixels, Pixels),
    per_byte: Pixels,
) -> Pixels {
    let longest = items.iter().map(|e| e.name.len()).max().unwrap_or(0);
    fit(chrome + per_byte * longest as f32, bounds)
}

/// The columns' cells, from the first as far as the list has been shown (#1736): each column as
/// wide as its own longest name, measured once drawn, before that placed by an estimate. The
/// columns past them count as `rest` wide each, the mean of those worked out, only for how wide
/// the whole list is (its scrollbar).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Widths {
    /// Each column's cell, from the first.
    cells: Vec<Pixels>,
    /// Where each of them ends, the gap after it included, from the first column's start.
    ends: Vec<Pixels>,

    /// Whether each of them is only placed, from its names' lengths ([`column_estimate`]).
    estimated: Vec<bool>,
    /// The cell of a column not worked out yet.
    rest: Pixels,
    /// Blank between two columns.
    gap: Pixels,
}

impl Widths {
    /// None worked out yet: every column `cell` wide, `gap` between them.
    pub(crate) fn new(cell: Pixels, gap: Pixels) -> Self {
        Self {
            cells: Vec::new(),
            ends: Vec::new(),

            estimated: Vec::new(),
            rest: cell,
            gap,
        }
    }

    /// Whether column `col` is only placed, not measured.
    pub(crate) fn is_estimated(&self, col: usize) -> bool {
        self.estimated.get(col).copied().unwrap_or(false)
    }

    /// Adds the next column, placed by an estimate `cell` wide.
    pub(crate) fn push_estimate(&mut self, cell: Pixels) {
        self.push(cell);
        if let Some(last) = self.estimated.last_mut() {
            *last = true;
        }
    }

    /// Column `col`, placed by an estimate, measured: `cell` wide. Returns how much wider it got;
    /// every column after it moves by that much.
    pub(crate) fn measured(&mut self, col: usize, cell: Pixels) -> Pixels {
        let Some(old) = self.cells.get(col).copied() else {
            return Pixels::ZERO;
        };
        let delta = cell - old;
        self.cells[col] = cell;

        self.estimated[col] = false;
        for end in &mut self.ends[col..] {
            *end += delta;
        }
        self.rest = self.known_end() / self.cells.len() as f32 - self.gap;
        delta
    }

    /// Columns worked out.
    pub(crate) fn known(&self) -> usize {
        self.cells.len()
    }

    /// Where the columns worked out end.
    fn known_end(&self) -> Pixels {
        self.ends.last().copied().unwrap_or(Pixels::ZERO)
    }

    /// Adds the next column, `cell` wide.
    pub(crate) fn push(&mut self, cell: Pixels) {
        let end = self.known_end() + cell + self.gap;
        self.cells.push(cell);
        self.ends.push(end);

        self.estimated.push(false);
        self.rest = end / self.cells.len() as f32 - self.gap;
    }

    fn cell(&self, col: usize) -> Pixels {
        self.cells.get(col).copied().unwrap_or(self.rest)
    }

    /// Where column `col` starts, from the first column's start.
    fn start(&self, col: usize) -> Pixels {
        let Some(before) = col.checked_sub(1) else {
            return Pixels::ZERO;
        };
        match self.ends.get(before) {
            Some(&end) => end,
            None => self.known_end() + (self.rest + self.gap) * (col - self.known()) as f32,
        }
    }

    /// The column `x` (from the first column's start) is in, the gap after its cell included; the
    /// first before it.
    fn column_at(&self, x: Pixels) -> usize {
        let end = self.known_end();
        if x < end {
            return self.ends.partition_point(|&e| e <= x);
        }
        let pitch = self.rest + self.gap;
        let past = if pitch > Pixels::ZERO {
            ((x - end) / pitch).floor().max(0.) as usize
        } else {
            0
        };
        self.known() + past
    }
}

/// The List view's geometry for one list, from the size of the area that scrolls.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Flow {
    /// Items in a column, at least one.
    pub(crate) rows: usize,
    /// A row's height.
    pub(crate) row_h: Pixels,
    /// Blank before the first column.
    pub(crate) left: Pixels,
    /// Blank above the first row.
    pub(crate) top: Pixels,
    /// Blank after the last column, to right-click or drop into the folder past its last item.
    pub(crate) tail: Pixels,
    /// The size of the area that scrolls, as laid out.
    pub(crate) view: Size<Pixels>,
    /// The columns' cells.
    widths: Rc<Widths>,
}

/// The blank around the columns: before the first (`left`), above the rows (`top`), under them
/// (`bottom`, where the sideways scrollbar runs) and after the last column (`tail`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Margins {
    pub(crate) left: Pixels,
    pub(crate) top: Pixels,
    pub(crate) bottom: Pixels,
    pub(crate) tail: Pixels,
}

impl Flow {
    /// The geometry for an area of `view`, rows `row_h` high, the columns as `widths` has them.
    pub(crate) fn new(
        view: Size<Pixels>,
        row_h: Pixels,
        widths: Rc<Widths>,
        margins: Margins,
    ) -> Self {
        Self {
            rows: rows_in(view.height, row_h, margins),
            row_h,
            left: margins.left,
            top: margins.top,
            tail: margins.tail,
            view,
            widths,
        }
    }

    /// Columns `len` items take.
    pub(crate) const fn columns(&self, len: usize) -> usize {
        len.div_ceil(self.rows)
    }

    /// The column item `ix` is in.
    pub(crate) const fn column_of(&self, ix: usize) -> usize {
        ix / self.rows
    }

    /// Column `col`'s cell (its rows, highlight included).
    pub(crate) fn cell(&self, col: usize) -> Pixels {
        self.widths.cell(col)
    }

    /// From column `col`'s start to the next one's: its cell and the gap after it.
    pub(crate) fn pitch(&self, col: usize) -> Pixels {
        self.widths.cell(col) + self.widths.gap
    }

    /// Where column `col` starts, from the start of the list.
    pub(crate) fn column_left(&self, col: usize) -> Pixels {
        self.left + self.widths.start(col)
    }

    /// The column `x` (list coordinates, unscrolled) is in, the gap after its cell included; the
    /// first before it.
    fn column_at(&self, x: Pixels) -> usize {
        self.widths.column_at(x - self.left)
    }

    /// The width of everything that scrolls for `len` items: the margins and every column.
    pub(crate) fn content_w(&self, len: usize) -> Pixels {
        self.column_left(self.columns(len)) + self.tail
    }

    /// How far the list scrolls sideways at most.
    pub(crate) fn max_scroll(&self, len: usize) -> Pixels {
        (self.content_w(len) - self.view.width).max(Pixels::ZERO)
    }

    /// The columns to lay out when the list is scrolled `scroll` to the right: those in view, and
    /// one more on each side so a column coming in is there already.
    pub(crate) fn shown(&self, scroll: Pixels, len: usize) -> Range<usize> {
        let columns = self.columns(len);
        if columns == 0 {
            return 0..0;
        }
        let first = self.column_at(scroll);
        let last = self.column_at(scroll + self.view.width);
        first.saturating_sub(1).min(columns)..(last + 2).min(columns)
    }

    /// Whole columns in a screen from column `col` on (`ahead`) or back to it, at least one: how
    /// far Page Down and Page Up go.
    fn page_from(&self, col: usize, ahead: bool) -> usize {
        let room = self.view.width - self.left;
        let mut used = Pixels::ZERO;
        let mut whole = 0;
        loop {
            let at = if ahead {
                Some(col + whole)
            } else {
                col.checked_sub(whole)
            };
            let Some(at) = at else {
                break;
            };
            let pitch = self.pitch(at);
            if pitch <= Pixels::ZERO || used + pitch > room {
                break;
            }
            used += pitch;
            whole += 1;
        }
        whole.max(1)
    }

    /// Where the list scrolls to (from `scroll`) to show item `ix` of `len` as `strategy` says.
    pub(crate) fn scroll_to(
        &self,
        ix: usize,
        strategy: ScrollStrategy,
        scroll: Pixels,
        len: usize,
    ) -> Pixels {
        let col = self.column_of(ix);
        let start = self.column_left(col);
        let pitch = self.pitch(col);
        // The last column brings the blank after it along, as File Explorer's End goes to the
        // very end: there is room to right-click or drop past the last item.
        let end = if col + 1 >= self.columns(len) {
            start + pitch + self.tail
        } else {
            start + pitch
        };
        let width = self.view.width;
        // The column first, with the blank before the first column kept; or last.
        let (first, last) = (start - self.left, end - width);
        let to = match strategy {
            ScrollStrategy::Top => first,
            ScrollStrategy::Bottom => last,
            ScrollStrategy::Center => start + pitch / 2. - width / 2.,
            // Only as far as it takes to bring the column in.
            ScrollStrategy::Nearest => {
                if first < scroll {
                    first
                } else if last > scroll {
                    last
                } else {
                    scroll
                }
            }
        };
        to.clamp(Pixels::ZERO, self.max_scroll(len))
    }

    /// Left: the item beside `ix` in the column before; none from the first column.
    pub(crate) fn left_of(&self, ix: usize) -> usize {
        ix.checked_sub(self.rows).unwrap_or(ix)
    }

    /// Right: the item beside `ix` in the next column; the last item when that column is shorter
    /// and ends above it; none from the last column.
    pub(crate) fn right_of(&self, ix: usize, len: usize) -> usize {
        let Some(last) = len.checked_sub(1) else {
            return 0;
        };
        let to = ix + self.rows;
        if to < len {
            to
        } else if self.column_of(ix) < self.column_of(last) {
            last
        } else {
            ix.min(last)
        }
    }

    /// Page Up: a screen of columns back, in the same row; the first column's from nearer.
    pub(crate) fn page_back(&self, ix: usize) -> usize {
        let jump = self.rows * self.page_from(self.column_of(ix), false);
        ix.checked_sub(jump).unwrap_or(ix % self.rows)
    }

    /// Page Down: a screen of columns on, in the same row; the last column's from nearer, or the
    /// last item when that column ends above the row.
    pub(crate) fn page_ahead(&self, ix: usize, len: usize) -> usize {
        let Some(last) = len.checked_sub(1) else {
            return 0;
        };
        let to = ix + self.rows * self.page_from(self.column_of(ix), true);
        if to < len {
            return to;
        }
        let same_row = self.column_of(last) * self.rows + ix % self.rows;
        if same_row <= last && same_row >= ix {
            same_row
        } else {
            last
        }
    }

    /// The items of `len` whose cells the box `area` (list coordinates, unscrolled) reaches into,
    /// column by column.
    pub(crate) fn hits(&self, area: Bounds<Pixels>, len: usize) -> Vec<usize> {
        let columns = self.columns(len);
        if columns == 0 || self.row_h <= Pixels::ZERO || area.right() < self.left {
            return Vec::new();
        }
        // A column is reached when the box starts before its cell ends and ends after it starts:
        // the gap after a cell is no item's.
        let mut first_col = self.column_at(area.left());
        if area.left() >= self.column_left(first_col) + self.cell(first_col) {
            first_col += 1;
        }
        let last_col = self.column_at(area.right()).min(columns - 1);
        let first_row = ((area.top() - self.top) / self.row_h).floor();
        let last_row = ((area.bottom() - self.top) / self.row_h)
            .floor()
            .min((self.rows - 1) as f32);
        if last_col < first_col || last_row < first_row.max(0.) {
            return Vec::new();
        }
        let rows = first_row.max(0.) as usize..=last_row as usize;
        let mut hits = Vec::new();
        for col in first_col..=last_col {
            for row in rows.clone() {
                let ix = col * self.rows + row;
                if ix < len {
                    hits.push(ix);
                }
            }
        }
        hits
    }

    /// Where `x` (list coordinates, unscrolled) falls inside an item's cell, from the cell's left
    /// edge; `None` before the first column and in the gaps between them.
    pub(crate) fn in_cell(&self, x: Pixels) -> Option<Pixels> {
        if x < self.left {
            return None;
        }
        let col = self.column_at(x);
        let inside = x - self.column_left(col);
        (inside < self.cell(col)).then_some(inside)
    }
}

/// The indices of up to `n` of the longest names in `entries` (by their length in bytes, which
/// counts the wide letters of Chinese, Japanese and Korean more than Latin ones, as they are
/// drawn). One pass, nothing allocated but the `n` kept.
pub(crate) fn longest(entries: &[Entry], n: usize) -> Vec<usize> {
    let mut kept: Vec<(usize, usize)> = Vec::with_capacity(n + 1);
    for (ix, entry) in entries.iter().enumerate() {
        let len = entry.name.len();
        if kept.len() == n && kept.last().is_some_and(|&(shortest, _)| len <= shortest) {
            continue;
        }
        let at = kept.partition_point(|&(other, _)| other >= len);
        kept.insert(at, (len, ix));
        kept.truncate(n);
    }
    kept.into_iter().map(|(_, ix)| ix).collect()
}

/// What the columns' widths are worked out for, besides the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WidthKey {
    /// Names with or without their extensions.
    pub(super) extensions: bool,
    /// The names' text size.
    pub(super) text: Pixels,
    /// Items in a column.
    pub(super) rows: usize,
    /// What a row takes besides its name: its padding, the check box and the icon.
    pub(super) chrome: Pixels,
    /// The widest a column gets ([`max_cell()`]).
    pub(super) cap: Pixels,
    /// What the tags drawn after the names come from ([`super::tagging::tags_stamp`]).
    pub(super) tags: u64,
    /// What the states drawn after the names come from (`Explorer::states_stamp`).
    pub(super) states: (u64, u64, u64),
    /// Blank between two columns.
    pub(super) gap: Pixels,
}

/// The area the List view lays its columns out in: its size, a row's height and the margins.
#[derive(Clone, Copy, Debug)]
pub(super) struct Frame {
    pub(super) view: Size<Pixels>,
    pub(super) row_h: Pixels,
    pub(super) margins: Margins,
}

/// How wide the items' names are drawn, for [`FlowState::lay_out`].
pub(super) struct Names<M, K, E> {
    /// A name measured.
    pub(super) measure: M,
    /// A name as measured before, if it was.
    pub(super) known: K,
    /// What is drawn after an item's name (its tags and states), with the gap before it.
    pub(super) extra: E,
}

/// How many times [`FlowState::lay_out`] measures the columns on screen anew after measuring
/// moved them; one or two do.
const ROUNDS: usize = 8;

/// The columns' widths worked out for a list.
struct ColumnWidths {
    list: ListOf,
    key: WidthKey,
    widths: Rc<Widths>,
    /// The names measured for this list, their widths and their lengths in bytes summed: what a
    /// byte is reckoned at for the columns only placed.
    learned: (f32, usize),
}

impl ColumnWidths {
    /// What a byte of a name is reckoned at: the mean of the names measured, or before any is,
    /// half the text size (about a Latin letter's).
    fn per_byte(&self) -> Pixels {
        match self.learned {
            (width, bytes) if bytes > 0 => px(width / bytes as f32),
            _ => self.key.text * 0.5,
        }
    }
}

/// The items of column `col` of `list`, `rows` to a column.
fn column_items(list: &[Entry], rows: usize, col: usize) -> &[Entry] {
    let start = col * rows;
    let end = (start + rows).min(list.len());
    list.get(start..end).unwrap_or_default()
}

/// The names measured, kept for the list after: a list that changed (an item added or renamed, a
/// localized name come in) measures only its new names again. Those the list before had and this
/// one didn't look up go with the next list, so they don't pile up from folder to folder.
#[derive(Default)]
struct NameWidths {
    /// The text size they were measured at.
    text: Option<Pixels>,
    now: HashMap<SharedString, Pixels>,
    before: HashMap<SharedString, Pixels>,
}

impl NameWidths {
    /// A list to work the widths out for, its names at `text`.
    fn next_list(&mut self, text: Pixels) {
        if self.text == Some(text) {
            self.before = std::mem::take(&mut self.now);
        } else {
            self.text = Some(text);
            self.now.clear();
            self.before.clear();
        }
    }

    /// `name`'s width, measured (`measure`) only if it wasn't already.
    fn width(&mut self, name: &SharedString, measure: impl FnOnce() -> Pixels) -> Pixels {
        if let Some(&width) = self.now.get(name) {
            return width;
        }
        let width = self.before.remove(name).unwrap_or_else(measure);
        self.now.insert(name.clone(), width);
        width
    }

    /// `name`'s width if it was measured, nothing measured if not.
    fn known(&mut self, name: &SharedString) -> Option<Pixels> {
        if let Some(&width) = self.now.get(name) {
            return Some(width);
        }
        let width = self.before.remove(name)?;
        self.now.insert(name.clone(), width);
        Some(width)
    }
}

/// The List view's state across frames, kept in the pane.
#[derive(Default)]
pub(crate) struct FlowState {
    /// The geometry as last laid out: the keys and the marquee read it.
    laid: RefCell<Option<Flow>>,
    /// An item to scroll to on the next layout, and how (the scroll needs the geometry, which a
    /// view just switched to has yet to work out).
    pub(super) reveal: Rc<Cell<Option<(usize, ScrollStrategy)>>>,
    /// The size the area that scrolls had when last drawn; `None` before it was.
    pub(super) seen: Rc<Cell<Option<Size<Pixels>>>>,
    /// The columns' widths of the list shown.
    widths: RefCell<Option<ColumnWidths>>,
    /// The names measured for them.
    names: RefCell<NameWidths>,
}

impl FlowState {
    /// Forgets the column widths and the names measured for them (`fresh.rs`); the next draw
    /// works them out again.
    pub(super) fn forget_width(&self) {
        self.widths.borrow_mut().take();
        *self.names.borrow_mut() = NameWidths::default();
    }

    /// The geometry as last laid out.
    pub(super) fn laid(&self) -> Option<Flow> {
        self.laid.borrow().clone()
    }

    pub(super) fn set_laid(&self, flow: Flow) {
        *self.laid.borrow_mut() = Some(flow);
    }

    /// Lays the columns of `list` (with `key`) out in `frame`, scrolled `scroll` to the right or
    /// as far as item `reveal` asks, and returns the geometry and the scroll. Every column drawn is
    /// measured (`measure` a name); the columns before them are placed by the names measured
    /// before (`known`, for a list that changed), or else from their names' lengths.
    /// A column placed so that is measured as it comes in, before the first column on screen,
    /// moves the list by what it changed, so that column stays where it was and nothing on screen
    /// moves. Started over when the list or the key changed; columns measured stay so while the
    /// list is shown.
    pub(super) fn lay_out<M, K, E>(
        &self,
        list: &Arc<Vec<Entry>>,
        key: WidthKey,
        frame: Frame,
        (scroll, reveal): (Pixels, Option<(usize, ScrollStrategy)>),
        names: Names<M, K, E>,
    ) -> (Flow, Pixels)
    where
        M: FnMut(&Entry) -> Pixels,
        K: FnMut(&Entry) -> Option<Pixels>,
        E: Fn(&Entry) -> Pixels,
    {
        let Names {
            mut measure,
            mut known,
            extra,
        } = names;
        // The geometry laid out last holds the widths too: let go of it, so they aren't copied.
        self.laid.borrow_mut().take();
        let mut slot = self.widths.borrow_mut();
        if !slot
            .as_ref()
            .is_some_and(|kept| kept.key == key && kept.list.is(list))
        {
            self.names.borrow_mut().next_list(key.text);
            *slot = Some(ColumnWidths {
                list: ListOf::new(list),
                key,
                widths: Rc::new(Widths::new(min_cell(), key.gap)),
                learned: (0., 0),
            });
        }
        let flow_of = |widths: &Rc<Widths>| {
            Flow::new(frame.view, frame.row_h, Rc::clone(widths), frame.margins)
        };
        let Some(kept) = slot.as_mut() else {
            let flow = flow_of(&Rc::new(Widths::new(min_cell(), key.gap)));
            return (flow, Pixels::ZERO);
        };
        let len = list.len();
        let rows = key.rows.max(1);
        let reveal = reveal
            .filter(|_| len > 0)
            .map(|(ix, how)| (ix.min(len - 1), how));
        let bounds = (min_cell(), key.cap);
        let mut scroll = scroll;
        for _ in 0..ROUNDS {
            // Placed first, up to the last column drawn (which placing may change).
            let (shown, first) = loop {
                let flow = flow_of(&kept.widths);
                if let Some((ix, how)) = reveal {
                    scroll = flow.scroll_to(ix, how, scroll, len);
                }
                scroll = scroll.clamp(Pixels::ZERO, flow.max_scroll(len));
                let shown = flow.shown(scroll, len);
                let first = flow.column_at(scroll);
                drop(flow);
                if kept.widths.known() >= shown.end {
                    break (shown, first);
                }
                let per_byte = kept.per_byte();
                let widths = Rc::make_mut(&mut kept.widths);
                while widths.known() < shown.end {
                    let items = column_items(list, rows, widths.known());
                    let before = column_known(items, key.chrome, bounds, &mut known, &extra);
                    if let Some(cell) = before {
                        widths.push(cell);
                    } else {
                        let cell = column_estimate(items, key.chrome, bounds, per_byte);
                        widths.push_estimate(cell);
                    }
                }
            };
            let placed: Vec<usize> = shown.filter(|&c| kept.widths.is_estimated(c)).collect();
            if placed.is_empty() {
                break;
            }
            let widths = Rc::make_mut(&mut kept.widths);
            let learned = &mut kept.learned;
            let mut moved = Pixels::ZERO;
            for col in placed {
                let items = column_items(list, rows, col);
                let measure = |entry: &Entry| {
                    let width = measure(entry);
                    learned.0 += f32::from(width);
                    learned.1 += entry.name.len();
                    width
                };
                let cell = column_cell(items, key.chrome, bounds, measure, &extra);
                let delta = widths.measured(col, cell);
                if col < first {
                    moved += delta;
                }
            }
            // The first column on screen stays put; a jump to an item finds it anew.
            if reveal.is_none() {
                scroll += moved;
            }
        }
        let flow = flow_of(&kept.widths);
        let scroll = scroll.clamp(Pixels::ZERO, flow.max_scroll(len));
        (flow, scroll)
    }

    /// How wide `name` is drawn, measured (`measure`) once while the folder's list changes.
    pub(super) fn name_width(
        &self,
        name: &SharedString,
        measure: impl FnOnce() -> Pixels,
    ) -> Pixels {
        self.names.borrow_mut().width(name, measure)
    }

    /// How wide `name` is drawn, if it was measured while the folder's list changes.
    pub(super) fn known_width(&self, name: &SharedString) -> Option<Pixels> {
        self.names.borrow_mut().known(name)
    }
}

impl Explorer {
    /// The List view is showing the folder (not search results).
    pub(crate) fn flow_active(&self) -> bool {
        self.view_mode == ViewMode::List && !self.search.mode
    }

    pub(super) fn view_list(&mut self, _: &ViewList, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::List, cx);
    }

    /// Scrolls to item `ix` once the List view is laid out (on the next frame).
    pub(super) fn flow_reveal(&self, ix: usize, strategy: ScrollStrategy) {
        self.list_flow.reveal.set(Some((ix, strategy)));
    }

    /// Where Left, Right, Page Up and Page Down go in the List view; `None` for the other keys,
    /// which move through the list's order as in Details, and before the view was laid out.
    pub(super) fn flow_target(&self, step: Step) -> Option<usize> {
        let flow = self.list_flow.laid()?;
        let len = self.list_len();
        if len == 0 {
            return None;
        }
        if matches!(step, Step::Prev | Step::Next | Step::First | Step::Last) {
            return None;
        }
        // Nothing under the keyboard yet: the first item, as in the other views.
        let Some(ix) = self.current_cursor() else {
            return Some(0);
        };
        Some(match step {
            Step::Left => flow.left_of(ix),
            Step::Right => flow.right_of(ix, len),
            Step::PageUp => flow.page_back(ix),
            _ => flow.page_ahead(ix, len),
        })
    }

    /// The items the marquee's box (`area`, list coordinates) reaches into, of `len`.
    pub(super) fn flow_marquee(&self, area: Bounds<Pixels>, len: usize) -> Vec<usize> {
        self.list_flow
            .laid()
            .map_or_else(Vec::new, |flow| flow.hits(area, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    fn margins() -> Margins {
        Margins {
            left: px(8.),
            top: px(4.),
            bottom: px(12.),
            tail: px(96.),
        }
    }

    /// 10 rows of 20 px in a 600 px wide area; cells 100 px with 10 px between the columns.
    fn flow() -> Flow {
        Flow::new(
            size(px(600.), px(4. + 200. + 12.)),
            px(20.),
            Rc::new(Widths::new(px(100.), px(10.))),
            margins(),
        )
    }

    /// As [`flow`], the first three columns worked out 100, 300 and 140 px wide.
    fn uneven() -> Flow {
        let mut widths = Widths::new(px(100.), px(10.));
        for cell in [100., 300., 140.] {
            widths.push(px(cell));
        }
        Flow::new(
            size(px(600.), px(4. + 200. + 12.)),
            px(20.),
            Rc::new(widths),
            margins(),
        )
    }

    fn named(names: &[&str]) -> Vec<Entry> {
        names
            .iter()
            .map(|n| Entry::new(*n, arke_core::EntryKind::File, 0, None, 0))
            .collect()
    }

    #[test]
    fn items_run_down_a_column_and_on_into_the_next() {
        let f = flow();
        assert_eq!(f.rows, 10);
        assert_eq!(f.pitch(0), px(110.));
        assert_eq!(f.columns(0), 0);
        assert_eq!(f.columns(10), 1);
        assert_eq!(f.columns(11), 2);
        assert_eq!(f.column_of(9), 0);
        assert_eq!(f.column_of(10), 1);
        // 8 before, 3 columns of 110 and the tail.
        assert_eq!(f.content_w(25), px(8. + 330. + 96.));
        assert_eq!(f.max_scroll(25), Pixels::ZERO, "fits");
        assert_eq!(f.max_scroll(100), px(8. + 1100. + 96. - 600.));
    }

    #[test]
    fn a_short_area_still_has_one_row() {
        let f = Flow::new(
            size(px(300.), px(10.)),
            px(20.),
            Rc::new(Widths::new(px(100.), px(10.))),
            Margins {
                left: px(0.),
                top: px(4.),
                bottom: px(12.),
                tail: px(0.),
            },
        );
        assert_eq!(f.rows, 1);
    }

    #[test]
    fn only_the_columns_in_view_and_one_beside_are_laid_out() {
        let f = flow();
        // 100 000 items: 10 000 columns, a handful drawn wherever the list is scrolled.
        let len = 100_000;
        assert_eq!(f.shown(Pixels::ZERO, len), 0..7);
        let far = px(8. + 110. * 5000.);
        let shown = f.shown(far, len);
        assert_eq!(shown, 4999..5007);
        assert!(shown.len() < 10);
        assert_eq!(f.shown(f.max_scroll(len), len).end, f.columns(len));
        assert_eq!(f.shown(Pixels::ZERO, 0), 0..0);
    }

    /// Each column as wide as it was worked out; those past them at the mean of them (#1736).
    #[test]
    fn columns_are_as_wide_as_worked_out() {
        let f = uneven();
        assert_eq!(f.cell(0), px(100.));
        assert_eq!(f.cell(1), px(300.));
        assert_eq!(f.cell(2), px(140.));
        assert_eq!(f.cell(3), px(180.), "the mean of the three");
        assert_eq!(f.column_left(1), px(8. + 110.));
        assert_eq!(f.column_left(2), px(8. + 420.));
        assert_eq!(f.column_left(3), px(8. + 570.));
        assert_eq!(f.column_left(5), px(8. + 570. + 2. * 190.));
        assert_eq!(f.content_w(40), px(8. + 570. + 190. + 96.));
        // In view (8 to 600): the first three and the fourth's start; one more beside.
        assert_eq!(f.shown(Pixels::ZERO, 100), 0..5);
        assert_eq!(f.shown(px(430.), 100), 1..7);
        // Presses: in the wide column's cell, in its gap, in the next.
        assert_eq!(f.in_cell(px(8. + 110. + 250.)), Some(px(250.)));
        assert_eq!(f.in_cell(px(8. + 415.)), None);
        assert_eq!(f.in_cell(px(8. + 425.)), Some(px(5.)));
        // A box from the wide column's gap over the next: only the next.
        let area =
            Bounds::from_corners(point(px(8. + 412.), px(4.)), point(px(8. + 450.), px(10.)));
        assert_eq!(f.hits(area, 100), [20]);
        // Scrolling to the wide column brings all of it in.
        assert_eq!(
            f.scroll_to(10, ScrollStrategy::Nearest, Pixels::ZERO, 100),
            Pixels::ZERO
        );
        assert_eq!(
            f.scroll_to(30, ScrollStrategy::Nearest, Pixels::ZERO, 100),
            px(8. + 570. + 190. - 600.)
        );
        // A page on from the first column: 110, 310 and 150 fit in 592, 190 more don't. Back
        // from the fourth: 190 and 150 do, 310 more don't.
        assert_eq!(f.page_from(0, true), 3);
        assert_eq!(f.page_ahead(3, 100), 33);
        assert_eq!(f.page_back(33), 13);
    }

    #[test]
    fn left_and_right_go_to_the_item_beside() {
        let f = flow();
        let len = 25;
        assert_eq!(f.right_of(3, len), 13);
        assert_eq!(f.right_of(13, len), 23);
        // Row 7 of the second column: the third column ends at row 4, so its last item.
        assert_eq!(f.right_of(17, len), 24);
        // From the last column nowhere.
        assert_eq!(f.right_of(22, len), 22);
        assert_eq!(f.left_of(23), 13);
        assert_eq!(f.left_of(3), 3, "the first column stays");
        assert_eq!(f.right_of(0, 0), 0);
    }

    #[test]
    fn page_keys_move_a_screen_of_columns() {
        let f = flow();
        // 600 px less the 8 before: 5 whole columns of 110.
        assert_eq!(f.page_from(0, true), 5);
        let len = 200;
        assert_eq!(f.page_ahead(3, len), 53);
        assert_eq!(f.page_back(53), 3);
        assert_eq!(f.page_back(23), 3, "the first column's, in the same row");
        assert_eq!(f.page_ahead(173, len), 193, "the last column's");
        assert_eq!(
            f.page_ahead(178, 195),
            194,
            "the last column ends above the row"
        );
    }

    #[test]
    fn scrolling_to_an_item_brings_its_column_in() {
        let f = flow();
        let len = 200;
        // Column 10 starts at 8 + 1100 and ends 110 later.
        let nearest = f.scroll_to(100, ScrollStrategy::Nearest, Pixels::ZERO, len);
        assert_eq!(nearest, px(8. + 1100. + 110. - 600.));
        assert_eq!(
            f.scroll_to(100, ScrollStrategy::Nearest, nearest, len),
            nearest,
            "already in view"
        );
        assert_eq!(
            f.scroll_to(0, ScrollStrategy::Nearest, nearest, len),
            Pixels::ZERO
        );
        assert_eq!(
            f.scroll_to(100, ScrollStrategy::Top, Pixels::ZERO, len),
            px(1100.)
        );
        assert_eq!(
            f.scroll_to(100, ScrollStrategy::Center, Pixels::ZERO, len),
            px(8. + 1100. + 55. - 300.)
        );
        // Never past either end.
        assert_eq!(
            f.scroll_to(199, ScrollStrategy::Top, Pixels::ZERO, len),
            f.max_scroll(len)
        );
        assert_eq!(
            f.scroll_to(3, ScrollStrategy::Center, Pixels::ZERO, len),
            Pixels::ZERO
        );
    }

    #[test]
    fn the_marquee_takes_the_cells_its_box_reaches() {
        let f = flow();
        let len = 25;
        let area = |x0: f32, y0: f32, x1: f32, y1: f32| {
            Bounds::from_corners(point(px(x0), px(y0)), point(px(x1), px(y1)))
        };
        // From the middle of the first column's row 1 to the second column's row 2.
        assert_eq!(
            f.hits(area(50., 4. + 30., 8. + 110. + 5., 4. + 50.), len),
            [1, 2, 11, 12]
        );
        // Started in the gap after the first column: the first isn't reached.
        assert_eq!(
            f.hits(area(8. + 104., 4. + 10., 8. + 150., 4. + 15.), len),
            [10]
        );
        // Below the last row of the third column, which has 5 items.
        assert!(
            f.hits(area(240., 4. + 150., 300., 4. + 190.), len)
                .is_empty()
        );
        // Past the rows and past the columns: nothing.
        assert!(f.hits(area(10., 4. + 205., 50., 4. + 210.), len).is_empty());
        assert!(f.hits(area(400., 10., 500., 50.), len).is_empty());
        assert!(f.hits(area(0., 0., 600., 300.), 0).is_empty());
    }

    #[test]
    fn a_press_in_the_gap_between_columns_is_in_no_cell() {
        let f = flow();
        assert_eq!(f.in_cell(px(4.)), None, "before the first column");
        assert_eq!(f.in_cell(px(8. + 30.)), Some(px(30.)));
        assert_eq!(f.in_cell(px(8. + 105.)), None, "in the gap");
        assert_eq!(f.in_cell(px(8. + 110. + 2.)), Some(px(2.)));
    }

    #[test]
    fn the_longest_names_are_found_in_one_pass() {
        let entries = named(&["a", "abcdef", "abc", "abcdefgh", "ab", "abcd"]);
        assert_eq!(longest(&entries, 3), [3, 1, 5]);
        assert_eq!(longest(&entries, 10).len(), 6);
        assert!(longest(&[], 3).is_empty());
        assert!(longest(&entries, 0).is_empty());
    }

    /// A column takes what its widest name needs, no less than the least and no more than the
    /// most, which cuts the name off.
    #[test]
    fn a_column_is_as_wide_as_its_widest_name_within_bounds() {
        // 10 px a letter, 20 more for the icon and padding; between 50 and 200.
        let measure = |e: &Entry| px(e.name.len() as f32 * 10.);
        let bounds = (px(50.), px(200.));
        let none = |_: &Entry| Pixels::ZERO;
        let cell = |names: &[&str]| column_cell(&named(names), px(20.), bounds, measure, &none);
        assert_eq!(cell(&["ab", "abcdef", "abc"]), px(80.));
        assert_eq!(cell(&["a", "b"]), px(50.), "the least");
        let thirty = "x".repeat(30);
        assert_eq!(cell(&["a", thirty.as_str()]), px(200.), "cut off");
        assert_eq!(cell(&[]), px(50.));
    }

    /// The tags after a name widen its column, a short name's too, which isn't among the
    /// longest measured.
    #[test]
    fn a_column_makes_room_for_the_tags_after_a_name() {
        let measure = |e: &Entry| px(e.name.len() as f32 * 10.);
        let bounds = (px(50.), px(400.));
        let tags = |e: &Entry| {
            if &*e.name == "a" {
                px(90.)
            } else {
                Pixels::ZERO
            }
        };
        let list = named(&["a", "bcdef", "ghijk", "lmnop", "qrstu"]);
        assert_eq!(
            column_cell(&list, px(20.), bounds, measure, &tags),
            px(120.)
        );
        let known = |e: &Entry| Some(measure(e));
        assert_eq!(
            column_known(&list, px(20.), bounds, known, &tags),
            Some(px(120.))
        );
        let none = |_: &Entry| Pixels::ZERO;
        assert_eq!(column_cell(&list, px(20.), bounds, measure, &none), px(70.));
    }

    /// The names measured by `measure`, looked up by `known`, with nothing after them.
    fn plain<M, K>(measure: M, known: K) -> Names<M, K, fn(&Entry) -> Pixels> {
        Names {
            measure,
            known,
            extra: |_| Pixels::ZERO,
        }
    }

    /// 10 rows to a column, as [`flow`]'s area.
    fn key() -> WidthKey {
        WidthKey {
            extensions: true,
            text: px(14.),
            rows: 10,
            chrome: px(20.),
            cap: px(400.),
            tags: 0,
            states: (0, 0, 0),
            gap: px(10.),
        }
    }

    fn frame() -> Frame {
        Frame {
            view: size(px(600.), px(4. + 200. + 12.)),
            row_h: px(20.),
            margins: margins(),
        }
    }

    fn list_of(names: &[String]) -> Arc<Vec<Entry>> {
        Arc::new(named(&names.iter().map(String::as_str).collect::<Vec<_>>()))
    }

    /// Only the columns drawn are measured, and a list that changed measures only the names it
    /// didn't have (#1736).
    #[test]
    fn only_the_columns_drawn_are_measured_and_names_once() {
        let state = FlowState::default();
        let names: Vec<String> = (0..1000).map(|i| format!("{i:04}.txt")).collect();
        let list = list_of(&names);
        let measured = Cell::new(0);
        let measure = |_: &Entry| {
            measured.set(measured.get() + 1);
            px(1.)
        };
        let shown_name = |entry: &Entry| SharedString::from(entry.name.to_string());
        let width = |entry: &Entry| state.name_width(&shown_name(entry), || measure(entry));
        let known = |entry: &Entry| state.known_width(&shown_name(entry));
        let (flow, scroll) = state.lay_out(
            &list,
            key(),
            frame(),
            (Pixels::ZERO, None),
            plain(width, known),
        );
        assert_eq!(scroll, Pixels::ZERO);
        let drawn = flow.shown(scroll, 1000);
        assert!(drawn.end < 10, "{drawn:?} of 100 columns");
        assert!(drawn.clone().all(|c| !flow.widths.is_estimated(c)));
        let first = measured.get();
        assert!(first <= drawn.len() * MEASURED);
        // Again for the same list, and for the list with a name added past the screen: nothing.
        state.lay_out(
            &list,
            key(),
            frame(),
            (Pixels::ZERO, None),
            plain(width, known),
        );
        let mut more = names;
        more.push("1000 new.txt".to_owned());
        let changed = list_of(&more);
        state.lay_out(
            &changed,
            key(),
            frame(),
            (Pixels::ZERO, None),
            plain(width, known),
        );
        assert_eq!(measured.get(), first);
    }

    /// A list that changed while scrolled far: the columns measured before keep their places, so
    /// the screen doesn't move (#1736).
    #[test]
    fn a_changed_list_keeps_the_places_measured() {
        let state = FlowState::default();
        let names: Vec<String> = (0..2000)
            .map(|i| format!("{i:04}{}.txt", "x".repeat(i % 7)))
            .collect();
        let list = list_of(&names);
        let shown_name = |entry: &Entry| SharedString::from(entry.name.to_string());
        let width = |entry: &Entry| {
            let measure = || px((entry.name.len() as f32).powf(1.5) * 2.);
            state.name_width(&shown_name(entry), measure)
        };
        let known = |entry: &Entry| state.known_width(&shown_name(entry));
        // Scrolled across every column, then the list comes again (a watcher's change).
        let mut scroll = Pixels::ZERO;
        let mut flow = state
            .lay_out(&list, key(), frame(), (scroll, None), plain(width, known))
            .0;
        while scroll < flow.max_scroll(2000) {
            scroll += px(400.);
            (flow, scroll) =
                state.lay_out(&list, key(), frame(), (scroll, None), plain(width, known));
        }
        let again = list_of(&names);
        let (next, at) = state.lay_out(&again, key(), frame(), (scroll, None), plain(width, known));
        assert!((at - scroll).abs() < px(0.5));
        assert!((next.column_left(150) - flow.column_left(150)).abs() < px(0.5));
        assert!(!next.widths.is_estimated(0));
    }

    /// End in a folder of 100,000 items measures the columns it draws, not the ones before them,
    /// which are only placed from their names' lengths; scrolling back measures each as it comes
    /// in, and the first column on screen stays where it was (#1736).
    #[test]
    fn end_measures_a_screen_and_scrolling_back_keeps_the_view_still() {
        let state = FlowState::default();
        let len = 100_000;
        let names: Vec<String> = (0..len)
            .map(|i| format!("{i:06}{}.txt", "x".repeat(i % 9)))
            .collect();
        let list = list_of(&names);
        let measured = Cell::new(0);
        // Not in proportion to the length, so the places reckoned are off.
        let measure = |e: &Entry| {
            measured.set(measured.get() + 1);
            px((e.name.len() as f32).powf(1.5) * 2.)
        };
        let unknown = |_: &Entry| None;
        let end = Some((len - 1, ScrollStrategy::Bottom));
        let (mut flow, mut scroll) = state.lay_out(
            &list,
            key(),
            frame(),
            (Pixels::ZERO, end),
            plain(measure, unknown),
        );
        assert!(
            (scroll - flow.max_scroll(len)).abs() < px(0.5),
            "at the end"
        );
        let drawn = flow.shown(scroll, len);
        assert_eq!(drawn.end, flow.columns(len));
        assert!(drawn.clone().all(|c| !flow.widths.is_estimated(c)));
        assert!(
            flow.widths.is_estimated(0),
            "the first column is only placed"
        );
        assert!(
            measured.get() <= (drawn.len() + 2) * MEASURED,
            "{} names measured for {drawn:?}",
            measured.get()
        );
        for _ in 0..40 {
            let asked = scroll - px(37.);
            let first = flow.column_at(asked);
            let x = flow.column_left(first) - asked;
            let before = measured.get();
            let (next, at) = state.lay_out(
                &list,
                key(),
                frame(),
                (asked, None),
                plain(measure, unknown),
            );
            assert!(
                (next.column_left(first) - at - x).abs() < px(0.5),
                "column {first} moved"
            );
            assert!(next.shown(at, len).all(|c| !next.widths.is_estimated(c)));
            assert!(measured.get() - before <= 2 * MEASURED);
            (flow, scroll) = (next, at);
        }
    }
}
