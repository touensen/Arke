//! The List view (#364), as File Explorer's List: each item a small icon and its name, running
//! down a column and on into the next, the columns side by side and the list scrolling sideways
//! (the mouse wheel too). Its geometry lives here, free of GPUI state so it can be unit tested;
//! `view/flow.rs` draws it.
//!
//! - **Columns:** as many rows as the list's height holds; every column is as wide as the widest
//!   name in the folder needs, between [`min_cell()`] and [`max_cell()`], as Explorer sizes its
//!   List columns by the longest name. Longer names are cut off and show whole in a tooltip. Only
//!   the longest names (by length, [`longest`]) are measured, once per listing, so a folder of
//!   100,000 items costs a scan of their lengths and a few text measurements.
//! - **Drawing:** only the columns in view (and one on each side) are laid out; blank spacers
//!   stand in for the others, so the list's width and its scrollbar are right.
//! - **Keys:** Up and Down go to the previous and next item (on into the next column), Left and
//!   Right to the item beside in the column before or after, Page Up and Page Down a screen of
//!   columns, as in Explorer.
//! - **Marquee:** the box selects the items whose cells it reaches into ([`Flow::hits`]).

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use gpui::{Bounds, Context, Pixels, ScrollStrategy, Size, Window};

use super::groups::ListOf;
use super::{Explorer, Step, ViewList, ViewMode};

/// The narrowest cell an item takes (icon, a short name and the row's padding).
pub(super) fn min_cell() -> Pixels {
    crate::theme::scaled_px(140.)
}

/// The widest: a longer name is cut off with an ellipsis, and its tooltip has it whole.
pub(super) fn max_cell() -> Pixels {
    crate::theme::scaled_px(320.)
}

/// Blank between two columns, so the highlights of items side by side don't touch.
pub(super) fn column_gap() -> Pixels {
    crate::theme::s_8()
}

/// How many of the longest names are measured for the column width: names of the same length
/// can differ in width (wide letters), so a few of them, not only the longest.
pub(super) const MEASURED: usize = 24;

/// The List view's geometry for one list, from the size of the area that scrolls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Flow {
    /// Items in a column, at least one.
    pub(crate) rows: usize,
    /// From one column to the next: an item's cell and the gap after it.
    pub(crate) pitch: Pixels,
    /// An item's cell (its row, highlight included).
    pub(crate) cell: Pixels,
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
    /// Some name is wider than [`max_cell()`] lets it be: cut off, with a tooltip.
    pub(crate) capped: bool,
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
    /// The geometry for an area of `view`, rows `row_h` high, cells `cell` wide (`capped`: some
    /// name is cut off) with `gap` between the columns.
    pub(crate) fn new(
        view: Size<Pixels>,
        row_h: Pixels,
        (cell, capped): (Pixels, bool),
        gap: Pixels,
        margins: Margins,
    ) -> Self {
        let room = view.height - margins.top - margins.bottom;
        let rows = if row_h > Pixels::ZERO && room > Pixels::ZERO {
            ((room / row_h).floor() as usize).max(1)
        } else {
            1
        };
        Self {
            rows,
            pitch: cell + gap,
            cell,
            row_h,
            left: margins.left,
            top: margins.top,
            tail: margins.tail,
            view,
            capped,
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

    /// Where column `col` starts, from the start of the list.
    fn column_left(&self, col: usize) -> Pixels {
        self.left + self.pitch * col as f32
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
        if columns == 0 || self.pitch <= Pixels::ZERO {
            return 0..0;
        }
        let first = ((scroll - self.left) / self.pitch).floor().max(0.) as usize;
        let last = ((scroll + self.view.width - self.left) / self.pitch)
            .ceil()
            .max(0.) as usize;
        first.saturating_sub(1).min(columns)..(last + 1).min(columns)
    }

    /// Whole columns in view, at least one: how far Page Up and Page Down go.
    pub(crate) fn page(&self) -> usize {
        if self.pitch <= Pixels::ZERO {
            return 1;
        }
        ((self.view.width - self.left) / self.pitch).floor().max(1.) as usize
    }

    /// Where the list scrolls to (from `scroll`) to show item `ix` of `len` as `strategy` says.
    pub(crate) fn scroll_to(
        &self,
        ix: usize,
        strategy: ScrollStrategy,
        scroll: Pixels,
        len: usize,
    ) -> Pixels {
        let start = self.column_left(self.column_of(ix));
        // The last column brings the blank after it along, as File Explorer's End goes to the
        // very end: there is room to right-click or drop past the last item.
        let end = if self.column_of(ix) + 1 >= self.columns(len) {
            start + self.pitch + self.tail
        } else {
            start + self.pitch
        };
        let width = self.view.width;
        // The column first, with the blank before the first column kept; or last.
        let (first, last) = (start - self.left, end - width);
        let to = match strategy {
            ScrollStrategy::Top => first,
            ScrollStrategy::Bottom => last,
            ScrollStrategy::Center => start + self.pitch / 2. - width / 2.,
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
        let jump = self.rows * self.page();
        ix.checked_sub(jump).unwrap_or(ix % self.rows)
    }

    /// Page Down: a screen of columns on, in the same row; the last column's from nearer, or the
    /// last item when that column ends above the row.
    pub(crate) fn page_ahead(&self, ix: usize, len: usize) -> usize {
        let Some(last) = len.checked_sub(1) else {
            return 0;
        };
        let to = ix + self.rows * self.page();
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
        if columns == 0 || self.pitch <= Pixels::ZERO || self.row_h <= Pixels::ZERO {
            return Vec::new();
        }
        // A column is reached when the box starts before its cell ends and ends after it starts:
        // the gap after a cell is no item's.
        let first_col = ((area.left() - self.left - self.cell) / self.pitch).floor() + 1.;
        let last_col = ((area.right() - self.left) / self.pitch).floor();
        let first_row = ((area.top() - self.top) / self.row_h).floor();
        let last_row = ((area.bottom() - self.top) / self.row_h)
            .floor()
            .min((self.rows - 1) as f32);
        if last_col < first_col.max(0.) || last_row < first_row.max(0.) {
            return Vec::new();
        }
        let cols = first_col.max(0.) as usize..=(last_col as usize).min(columns - 1);
        let rows = first_row.max(0.) as usize..=last_row as usize;
        let mut hits = Vec::new();
        for col in cols {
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
        let at = x - self.left;
        if at < Pixels::ZERO || self.pitch <= Pixels::ZERO {
            return None;
        }
        let col = (at / self.pitch).floor();
        let inside = at - self.pitch * col;
        (inside < self.cell).then_some(inside)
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

/// What decides the cell width besides the list: names with or without their extensions, the
/// check box before them, and the text size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WidthKey {
    pub(super) extensions: bool,
    pub(super) checkboxes: bool,
    pub(super) text: Pixels,
}

/// The cell width worked out for a list.
struct CellWidth {
    list: ListOf,
    key: WidthKey,
    cell: Pixels,
    capped: bool,
}

/// The List view's state across frames, kept in the pane.
#[derive(Default)]
pub(crate) struct FlowState {
    /// The geometry as last laid out: the keys and the marquee read it.
    laid: Cell<Option<Flow>>,
    /// An item to scroll to on the next layout, and how (the scroll needs the geometry, which a
    /// view just switched to has yet to work out).
    pub(super) reveal: Rc<Cell<Option<(usize, ScrollStrategy)>>>,
    /// The size the area that scrolls had when last drawn; `None` before it was.
    pub(super) seen: Rc<Cell<Option<Size<Pixels>>>>,
    /// The cell width of the list shown.
    width: RefCell<Option<CellWidth>>,
}

impl FlowState {
    /// The geometry as last laid out.
    pub(super) fn laid(&self) -> Option<Flow> {
        self.laid.get()
    }

    pub(super) fn set_laid(&self, flow: Flow) {
        self.laid.set(Some(flow));
    }

    /// The cell width worked out for `list` with `key`, if it was.
    pub(super) fn width_for(
        &self,
        list: &Arc<Vec<Entry>>,
        key: WidthKey,
    ) -> Option<(Pixels, bool)> {
        self.width
            .borrow()
            .as_ref()
            .filter(|w| w.key == key && w.list.is(list))
            .map(|w| (w.cell, w.capped))
    }

    /// Keeps the cell width worked out for `list` with `key`.
    pub(super) fn keep_width(
        &self,
        list: &Arc<Vec<Entry>>,
        key: WidthKey,
        (cell, capped): (Pixels, bool),
    ) {
        *self.width.borrow_mut() = Some(CellWidth {
            list: ListOf::new(list),
            key,
            cell,
            capped,
        });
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

    /// 10 rows of 20 px in a 600 px wide area; cells 100 px with 10 px between the columns.
    fn flow() -> Flow {
        Flow::new(
            size(px(600.), px(4. + 200. + 12.)),
            px(20.),
            (px(100.), false),
            px(10.),
            Margins {
                left: px(8.),
                top: px(4.),
                bottom: px(12.),
                tail: px(96.),
            },
        )
    }

    #[test]
    fn items_run_down_a_column_and_on_into_the_next() {
        let f = flow();
        assert_eq!(f.rows, 10);
        assert_eq!(f.pitch, px(110.));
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
            (px(100.), false),
            px(10.),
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
        assert_eq!(f.page(), 5);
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
        let entries: Vec<Entry> = ["a", "abcdef", "abc", "abcdefgh", "ab", "abcd"]
            .iter()
            .map(|n| Entry::new(*n, arke_core::EntryKind::File, 0, None, 0))
            .collect();
        assert_eq!(longest(&entries, 3), [3, 1, 5]);
        assert_eq!(longest(&entries, 10).len(), 6);
        assert!(longest(&[], 3).is_empty());
        assert!(longest(&entries, 0).is_empty());
    }
}
