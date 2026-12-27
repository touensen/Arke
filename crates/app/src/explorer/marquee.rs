// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Marquee selection: drag from empty list space (below or right of the rows, gaps in the grid) to
//! select everything inside the box, in a folder's list or in search results. With Ctrl the
//! selection from before the drag is kept and the box flips what it reaches, selecting unselected
//! items and unselecting selected ones (#1950); dragging past the edge auto-scrolls.
//! Pressing on an item still starts a file drag, like Explorer. In the Details view, the column
//! view's current column and the List view the blank space of a row that isn't selected counts as
//! empty space, as in File Explorer (#917): only its icon and the text of its cells drag the item.
//! A selected row drags from anywhere on it (#973). The List view scrolls sideways, so a box
//! dragged past its left or right edge scrolls it that way.
//!
//! A finger moving the way the list scrolls scrolls it. Any other way it is a press there, as in
//! File Explorer (#2409): on a selected item it drags what is selected, anywhere else, an item
//! that isn't selected included, it draws a marquee.
//!
//! The start point is kept in content coordinates (window minus scroll) so the box grows while
//! scrolling. Drag events are registered with the window during paint so they arrive outside the
//! list.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, Axis, Bounds, Context, DispatchPhase, HitboxBehavior, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, TouchDragEvent, TouchPhase,
    UniformListScrollHandle, Window, canvas, div, point, prelude::*, px,
};

use super::{Explorer, ViewMode, layout};
use crate::prefs::Col;
use crate::press_guard::is_double_click;
use crate::theme;

/// Scroll per mouse move when dragged past the edge, as a fraction of the overshoot
const EDGE_SCROLL: f32 = 0.5;

pub(crate) struct Marquee {
    /// Start point (content coordinates)
    start: Point<Pixels>,
    /// Current cursor (window coordinates)
    current: Point<Pixels>,
    /// Selection before the drag (kept with Ctrl)
    base: Vec<Arc<str>>,
    /// Started with Ctrl (#1950): the box flips what it reaches into instead of adding it, as in
    /// File Explorer, so dragging over selected items unselects them.
    toggle: bool,
    /// Past the threshold: only then draw the box and change the selection
    dragging: bool,
    /// The item whose row's blank space it was started from (#917): that row doesn't drag its
    /// item meanwhile. `None`: started from empty list space.
    row: Option<usize>,
}

/// Visible list bounds (for marquee and auto-scroll)
pub(crate) type ListBounds = Rc<Cell<Bounds<Pixels>>>;

impl Explorer {
    /// The list the marquee is over: the search results, or the folder's.
    pub(super) const fn marquee_list(&self) -> &UniformListScrollHandle {
        if self.search.mode {
            &self.search.scroll
        } else {
            &self.scroll
        }
    }

    fn scroll_offset(&self) -> Point<Pixels> {
        self.marquee_list().0.borrow().base_handle.offset()
    }

    /// How far what the marquee started on has moved since it was at the list's start: the list's
    /// scroll, and in the column view the strip's, which moves the current column sideways.
    fn content_offset(&self) -> Point<Pixels> {
        self.scroll_offset() + point(self.strip_back(), px(0.))
    }

    /// Marquee works in the plain list or grid, in search results and in the column view's
    /// current column.
    fn marquee_allowed(&self) -> bool {
        self.model.is_some() && self.renaming.is_none()
    }

    /// Where the rows start: the list's corner, and in the column view the current column's (right
    /// of the levels', under its top padding).
    fn marquee_origin(&self) -> Point<Pixels> {
        let origin = self.list_bounds.get().origin;
        if self.columns_active() {
            origin + point(self.current_column_left(), theme::s_4())
        } else {
            origin
        }
    }

    /// A button drawn over the list's empty space (Retry on the error page, the buttons of an empty
    /// state): its press is its own, not one on empty space. It starts no marquee and, with
    /// "double-click empty space to go up" on, a quick second press on it is not a double click
    /// there (#1675).
    pub(super) fn own_press(
        button: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        button.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, _, _| this.press.row = true),
        )
    }

    /// Left press on the list. Items handle their own presses; empty space starts a marquee.
    pub(super) fn on_list_left_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.press.row) || !self.marquee_allowed() {
            return;
        }
        // While a tag is stuck on items, a press beside them is a miss.
        if super::tagging::carried(cx).is_some() {
            return;
        }
        // Presses in the levels above are not the current column's: no marquee, nothing cleared.
        if self.columns_active() && event.position.x < self.marquee_origin().x {
            return;
        }
        let additive = event.modifiers.control;
        // Click on empty space clears the selection, like Explorer.
        let base = if self.search.mode {
            self.search_marquee_base(additive)
        } else {
            self.drop_level_pick();
            if !additive {
                self.selection.clear();
                self.cursor = None;
            }
            self.selection.names().cloned().collect()
        };
        let offset = self.content_offset();
        self.marquee = Some(Marquee {
            start: event.position - offset,
            current: event.position,
            base,
            toggle: additive,
            dragging: false,
            row: None,
        });
        cx.notify();
    }

    /// Whether a finger that went down at `start` in the list and has moved `by` presses there
    /// instead of scrolling (#2409): it moves a way the list doesn't scroll.
    fn takes_finger(&self, start: Point<Pixels>, by: Point<Pixels>, cx: &Context<Self>) -> bool {
        let axis = if by.x.abs() > by.y.abs() {
            Axis::Horizontal
        } else {
            Axis::Vertical
        };
        // The levels above the column view's current column have no marquee.
        let above = self.columns_active() && start.x < self.marquee_origin().x;
        self.marquee_allowed()
            && !above
            && super::tagging::carried(cx).is_none()
            && !self.finger_scrolls(axis)
    }

    /// A left press on item `ix`'s row (`on_name`: on its name). When it lands on the row's blank
    /// space, returns the selection a marquee drawn from there starts from, as one from empty
    /// space does: the selection before the press with Ctrl, nothing without. `None`: the press
    /// is on the item (its icon or a text) or the item was selected already, and may drag it.
    /// A finger that swiped (#2409) draws one from anywhere on an item that isn't selected.
    pub(super) fn blank_press_base(
        &self,
        ix: usize,
        on_name: bool,
        event: &MouseDownEvent,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Vec<Arc<str>>> {
        let selected = if self.search.mode {
            self.hit_ix_selected(ix)
        } else {
            self.view()
                .and_then(|v| v.get(ix).map(|e| self.selection.contains(&e.name)))
                .unwrap_or(false)
        };
        let blank = || {
            crate::touch_hold::swiped(cx)
                || self.press_on_blank(ix, on_name, event.position, window)
        };
        if selected || is_double_click(event.click_count) || !self.marquee_allowed() || !blank() {
            return None;
        }
        Some(if event.modifiers.control {
            self.selection.names().cloned().collect()
        } else {
            Vec::new()
        })
    }

    /// Starts the marquee [`Self::blank_press_base`] allowed, from item `ix`'s row. The press has
    /// already selected the row, as a click does; the box replaces that selection with `base`
    /// and the rows it reaches once the pointer moves past the drag threshold.
    pub(super) fn start_row_marquee(
        &mut self,
        ix: usize,
        position: Point<Pixels>,
        base: Vec<Arc<str>>,
        toggle: bool,
    ) {
        let offset = self.content_offset();
        self.marquee = Some(Marquee {
            start: position - offset,
            current: position,
            base,
            toggle,
            dragging: false,
            row: Some(ix),
        });
    }

    /// Whether item `ix`'s row drags its item: not while a marquee started from its blank space.
    pub(super) fn row_drags(&self, ix: usize) -> bool {
        self.marquee.as_ref().is_none_or(|m| m.row != Some(ix))
    }

    /// Whether a left press at `position` on item `ix`'s row lands on the row's blank space rather
    /// than on the item's icon or the text of one of its cells, in the Details view or the column
    /// view's current column (`on_name`: it landed on the name, whose own handler tells). Measured
    /// only now, at the press, and only the cell under the pointer: drawing the rows costs
    /// nothing more. A text cut off with an ellipsis covers its cell.
    fn press_on_blank(
        &self,
        ix: usize,
        on_name: bool,
        position: Point<Pixels>,
        window: &Window,
    ) -> bool {
        let columns = self.columns_active();
        let details = self.view_mode == ViewMode::Details && !self.search.mode;
        let flow = self.list_flow.laid().filter(|_| self.flow_active());
        if on_name || !(columns || details || flow.is_some()) {
            return false;
        }
        let Some(view) = self.view() else {
            return false;
        };
        let Some(entry) = view.get(ix) else {
            return false;
        };
        // Rows start after the list's left inset, moved by its sideways scroll; their content
        // after the row's padding, which is blank. In the List view each column's rows start
        // their own cell; the gap between two columns is blank.
        let in_list = position.x - self.marquee_origin().x - self.scroll_offset().x;
        let row_x = match flow {
            Some(flow) => match flow.in_cell(in_list) {
                Some(x) => x,
                None => return true,
            },
            None => in_list - theme::list_inset(),
        };
        let x = row_x - layout::row_pad_l();
        if x < px(0.) {
            return true;
        }
        // Before the name: the checkbox and the tree's chevron take their own presses; the
        // tree's indent and a file's empty chevron slot are blank. The icon and the gap after it,
        // up to the name, are the item's.
        let depth = self.tree_active().then(|| self.tree_row(ix).depth);
        let lead = self.name_lead(depth);
        if x < lead {
            return x < lead - layout::col_gap() - theme::icon();
        }
        // Past the lead the Name column is blank but for the name, which told already. The
        // column view's rows have nothing else to drag by (the folder arrow is a sign, not text).
        let Some(cols) = self.measured.cols.filter(|_| details) else {
            return true;
        };
        let text_w = |text: &str, size: Pixels| {
            super::details::text_width(window, text, size, gpui::FontWeight::NORMAL)
        };
        let cells = self
            .detail_columns()
            .map(|col| (col, self.col_width(col), col == Col::Size));
        beside_text(x - cols.name, layout::col_gap(), cells, |col| {
            self.cell_text_width(col, entry, &text_w)
        })
    }

    fn marquee_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        // A file drag that started anyway (the press moved on before the row was drawn without
        // its drag) wins over a marquee from that row.
        if self.marquee.as_ref().is_some_and(|m| m.row.is_some()) && cx.has_active_drag() {
            self.marquee = None;
            cx.notify();
            return;
        }
        // Read from the list before the marquee is borrowed.
        let handle = self.marquee_list().0.borrow().base_handle.clone();
        let offset = handle.offset();
        let view = self.list_bounds.get();
        let sideways = self.flow_active();
        let content = self.content_offset();
        let Some(marquee) = self.marquee.as_mut() else {
            return;
        };
        marquee.current = position;
        let moved = (position - (marquee.start + content)).map(|v| v.abs());
        let threshold = cx.drag_threshold();
        if !marquee.dragging && moved.x < threshold.width && moved.y < threshold.height {
            return;
        }
        marquee.dragging = true;
        // Dragged outside the list: scroll that way (sideways in the List view, which scrolls
        // only that way).
        let (at, start, end) = if sideways {
            (position.x, view.left(), view.right())
        } else {
            (position.y, view.top(), view.bottom())
        };
        let over = if at > end {
            at - end
        } else if at < start {
            at - start
        } else {
            px(0.)
        };
        if over != px(0.) {
            if sideways {
                let max = handle.max_offset().x;
                let x = (offset.x - over * EDGE_SCROLL).min(px(0.)).max(-max);
                handle.set_offset(point(x, offset.y));
            } else {
                let max = handle.max_offset().y;
                let y = (offset.y - over * EDGE_SCROLL).min(px(0.)).max(-max);
                handle.set_offset(point(offset.x, y));
            }
        }
        self.apply_marquee();
        cx.notify();
    }

    fn marquee_up(&mut self, cx: &mut Context<Self>) {
        let Some(marquee) = self.marquee.take() else {
            return;
        };
        if marquee.dragging && marquee.row.is_some() {
            // Drawn from a row: letting go over that row selects only the box's rows, opens
            // nothing and renames nothing (this runs before the row's click).
            self.press.after_marquee = true;
            self.press.on_release = None;
            self.press.rename = None;
        }
        cx.notify();
    }

    /// Update the selection from the box.
    fn apply_marquee(&mut self) {
        let Some(marquee) = &self.marquee else {
            return;
        };
        let offset = self.scroll_offset();
        let origin = self.marquee_origin();
        // Convert to list content coordinates (origin at the list's top-left when scrolled to top).
        let to_content = |p: Point<Pixels>| p - origin;
        let a = to_content(marquee.start + self.content_offset()) - offset;
        let b = to_content(marquee.current) - offset;
        let area = Bounds::from_corners(
            point(a.x.min(b.x), a.y.min(b.y)),
            point(a.x.max(b.x), a.y.max(b.y)),
        );
        let base = marquee.base.clone();
        let toggle = marquee.toggle;
        if self.search.mode {
            self.apply_search_marquee(area, base, toggle);
            return;
        }
        let Some(view) = self.view() else {
            return;
        };
        let len = view.len();
        let hits = if self.photos_active() {
            self.photo_marquee(area)
        } else if self.flow_active() {
            self.flow_marquee(area, len)
        } else if self.view_mode == ViewMode::Icons {
            self.marquee_tiles(area, len)
        } else {
            // Grouped rows include headers: map to items and skip the headers.
            self.marquee_rows(area, len, |row| self.item_at_row(row))
        };
        // The selection before the drag (kept with Ctrl) and the items in the box: added, or with
        // Ctrl flipped (#1950).
        let inside = hits
            .iter()
            .filter_map(|&ix| view.get(ix).map(|e| Arc::clone(&e.name)));
        self.selection
            .select_names(marquee_selection(base, inside, toggle));
        if let Some(&last) = hits.last() {
            self.cursor = Some(last);
            self.selection
                .set_cursor_name(view.get(last).map(|e| Arc::clone(&e.name)));
        }
    }

    /// Tiles the box (`area`, list content coordinates) reaches into, of `len` items.
    fn marquee_tiles(&self, area: Bounds<Pixels>, len: usize) -> Vec<usize> {
        let (x0, x1, y0, y1) = (area.left(), area.right(), area.top(), area.bottom());
        let cols = self.measured.grid_cols.max(1);
        let top = theme::s_4();
        let left = self.measured.grid_left;
        let tile = self.tile();
        let pitch = tile.w + self.measured.grid_gap;
        // The column a point is over or after; a box starting in the space after a tile reaches
        // the next one, and one ending there reaches back only to that tile.
        let col = |x: Pixels| ((x - left) / pitch).floor();
        let first = |x: Pixels| {
            let c = col(x);
            if x - left - pitch * c >= tile.w {
                c + 1.
            } else {
                c
            }
        };
        let (c0, c1) = (first(x0).max(0.), col(x1).min((cols - 1) as f32));
        let mut hits: Vec<usize> = Vec::new();
        // Grouped grid works per cell: find the cell rows that overlap the box.
        if let Some(groups) = self.grid_groups() {
            let slot_h = self.laid_out_item_height(super::groups::slot_height(tile.h));
            let slot = |y: Pixels| ((y - top) / slot_h).floor().max(0.);
            let (s0, s1) = (slot(y0) as usize, slot(y1) as usize);
            if c1 >= c0 {
                let (c0, c1) = (c0 as usize, c1 as usize);
                for range in groups.rows_in_slots(s0, s1) {
                    hits.extend(
                        (range.start + c0..=range.start + c1).filter(|ix| range.contains(ix)),
                    );
                }
            }
        } else {
            let row_h = self.laid_out_item_height(tile.h);
            let row = |y: Pixels| ((y - top) / row_h).floor();
            let (r0, r1) = (row(y0).max(0.), row(y1));
            if r1 < r0 || c1 < c0 {
                return hits;
            }
            for r in (r0 as usize)..=(r1 as usize) {
                for c in (c0 as usize)..=(c1 as usize) {
                    let ix = r * cols + c;
                    if ix < len {
                        hits.push(ix);
                    }
                }
            }
        }
        hits
    }

    /// The height of a row as the list shown really draws it ([`Self::laid_out_item_height`]):
    /// what turns a place in the list into a row, and back.
    pub(super) fn laid_out_row_height(&self) -> Pixels {
        self.laid_out_item_height(self.row_height())
    }

    /// The pitch the list shown really draws its items at: the height it laid out (whole device
    /// pixels, so at 125% or 150% not what the row or tile sizes add up to) over its item count.
    /// A computed height drifts from it by a fraction a row, a row and more far down a long folder
    /// (#1270, #1449). `fallback` is used before the first layout.
    fn laid_out_item_height(&self, fallback: Pixels) -> Pixels {
        let items = self.measured.laid_items;
        let contents = self
            .marquee_list()
            .0
            .borrow()
            .last_item_size
            .map(|s| s.contents.height);
        match contents {
            Some(h) if items > 0 && h > Pixels::ZERO => h / items as f32,
            _ => fallback,
        }
    }

    /// Items whose rows the box (`area`, list content coordinates) reaches into, of `len` items.
    /// `item` maps a list row to its item: `None` for a group header or "Similar results".
    pub(super) fn marquee_rows(
        &self,
        area: Bounds<Pixels>,
        len: usize,
        item: impl Fn(usize) -> Option<usize>,
    ) -> Vec<usize> {
        let height = self.laid_out_row_height();
        let (r0, r1) = (
            (area.top() / height).floor().max(0.),
            (area.bottom() / height).floor(),
        );
        // Rows start after the list's left inset and end with the last column (in the column
        // view they span the list); the box has to reach into them.
        let left = theme::list_inset();
        let overlaps = area.right() >= left
            && self
                .measured
                .cols
                .is_none_or(|c| area.left() <= left + c.row);
        if !overlaps || r1 < r0 {
            return Vec::new();
        }
        (r0 as usize..=r1 as usize)
            .filter_map(item)
            .take_while(|&ix| ix < len)
            .collect()
    }

    /// Tests: list bounds (set after the first paint).
    #[cfg(test)]
    pub(crate) fn list_bounds_for_test(&self) -> Bounds<Pixels> {
        self.list_bounds.get()
    }

    /// Tests: the space left of the grid's first column.
    #[cfg(test)]
    pub(crate) const fn grid_left_for_test(&self) -> Pixels {
        self.measured.grid_left
    }

    /// Tests: a marquee selection has started (pressed on empty space).
    #[cfg(test)]
    pub(crate) const fn marquee_started_for_test(&self) -> bool {
        self.marquee.is_some()
    }

    /// Tests: current list scroll offset.
    #[cfg(test)]
    pub(crate) fn list_scroll_for_test(&self) -> Point<Pixels> {
        self.scroll.0.borrow().base_handle.offset()
    }

    /// Tests: how far the list can scroll each way.
    #[cfg(test)]
    pub(crate) fn list_scroll_max_for_test(&self) -> Point<Pixels> {
        self.scroll.0.borrow().base_handle.max_offset()
    }

    /// Tests: the sideways scroll the header was drawn at (`None`: no header).
    #[cfg(test)]
    pub(crate) fn header_offset_for_test(&self) -> Option<Pixels> {
        self.measured.header_x.get()
    }

    /// Tests: scrolls the list as the wheel would (`top` pixels down from the start).
    #[cfg(test)]
    pub(crate) fn set_list_scroll_for_test(&self, top: Pixels) {
        let state = self.scroll.0.borrow();
        state
            .base_handle
            .set_offset(gpui::point(Pixels::ZERO, -top));
    }

    /// Marquee layer over the list: measures the list, registers drag events, draws the box.
    pub(super) fn render_marquee(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let bounds = Rc::clone(&self.list_bounds);
        let active = self.marquee.is_some();
        let this = cx.entity();
        let capture = canvas(
            // A new width draws again: the icon grid's columns come from it (#854).
            move |b, window, _| {
                if bounds.replace(b).size.width != b.size.width {
                    crate::redraw::after_this_frame(window);
                }
                window.insert_hitbox(b, HitboxBehavior::Normal)
            },
            move |_, hitbox, window, _| {
                let target = this.clone();
                window.on_mouse_event(move |e: &TouchDragEvent, phase, window, cx| {
                    let by = e.position - e.start_position;
                    // Offered as it goes down too, when it isn't known yet which way it moves.
                    if phase == DispatchPhase::Bubble
                        && e.phase == TouchPhase::Started
                        && by != Point::default()
                        && hitbox.is_hovered(window)
                        && target.update(cx, |this, cx| this.takes_finger(e.start_position, by, cx))
                    {
                        crate::touch_hold::start_swipe(e, window, cx);
                    }
                });
                if !active {
                    return;
                }
                let target = this.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        target.update(cx, |this, cx| {
                            if e.pressed_button == Some(MouseButton::Left) {
                                this.marquee_move(e.position, cx);
                            } else {
                                this.marquee_up(cx);
                            }
                        });
                    }
                });
                let target = this;
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        target.update(cx, Self::marquee_up);
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element();
        let mut out = vec![capture];
        if let Some(marquee) = self.marquee.as_ref().filter(|m| m.dragging) {
            let origin = self.list_bounds.get().origin;
            // In the column view the box stays in the current column.
            let left = self.marquee_origin().x - origin.x;
            let start = marquee.start + self.content_offset() - origin;
            let end = marquee.current - origin;
            let (start, end) = (
                point(start.x.max(left), start.y),
                point(end.x.max(left), end.y),
            );
            out.extend(marquee_box(start, end, self.list_bounds.get().size));
        }
        out
    }
}

/// What a marquee selects: the selection before the drag (`base`) plus the names in the box, or
/// with `toggle` (Ctrl, #1950) `base` with each name in the box flipped. Worked out from `base`
/// each time, so a name the box leaves goes back to how it was.
pub(super) fn marquee_selection(
    base: Vec<Arc<str>>,
    inside: impl Iterator<Item = Arc<str>>,
    toggle: bool,
) -> Vec<Arc<str>> {
    if !toggle {
        return base.into_iter().chain(inside).collect();
    }
    // In the box's order, as without Ctrl; the sets only answer what is where.
    let inside: Vec<Arc<str>> = inside.collect();
    let in_box: std::collections::HashSet<&Arc<str>> = inside.iter().collect();
    let before: std::collections::HashSet<&Arc<str>> = base.iter().collect();
    let added: Vec<Arc<str>> = inside
        .iter()
        .filter(|name| !before.contains(name))
        .cloned()
        .collect();
    let mut kept: Vec<Arc<str>> = base
        .into_iter()
        .filter(|name| !in_box.contains(name))
        .collect();
    kept.extend(added);
    kept
}

/// Whether `x` along a row misses the text of its `cells`, so a press there is on blank space
/// (#917): in the `gap` before a cell, in what a cell's text leaves of it, or past the last one.
/// `x` counts from where the gap before the first cell starts. A cell is what `text_width` knows
/// it by, how wide it is, and whether its text is at its right edge; only the one at `x` is
/// measured.
pub(crate) fn beside_text<T>(
    x: Pixels,
    gap: Pixels,
    cells: impl IntoIterator<Item = (T, Pixels, bool)>,
    text_width: impl FnOnce(T) -> Pixels,
) -> bool {
    let mut start = px(0.);
    for (cell, width, right) in cells {
        // The gap between two columns is blank.
        start += gap;
        if x < start {
            return true;
        }
        if x < start + width {
            let text = text_width(cell).min(width);
            let at = x - start;
            return if right { at < width - text } else { at >= text };
        }
        start += width;
    }
    true
}

/// The marquee's box from `start` to `end` (relative to the list), cut to the list's `size`: once
/// the list has scrolled, where the drag started can be far above or below what is shown, and the
/// box drew over the tabs and the toolbar (#1313). `None` once nothing of it is in view.
pub(crate) fn marquee_box(
    start: Point<Pixels>,
    end: Point<Pixels>,
    size: gpui::Size<Pixels>,
) -> Option<AnyElement> {
    let clamp = |v: Pixels, max: Pixels| v.max(Pixels::ZERO).min(max);
    let (x0, x1) = (
        clamp(start.x.min(end.x), size.width),
        clamp(start.x.max(end.x), size.width),
    );
    let (y0, y1) = (
        clamp(start.y.min(end.y), size.height),
        clamp(start.y.max(end.y), size.height),
    );
    (x1 > x0 && y1 > y0).then(|| {
        div()
            .debug_selector(|| "marquee-box".to_owned())
            .absolute()
            .left(x0)
            .top(y0)
            .w(x1 - x0)
            .h(y1 - y0)
            .rounded(theme::r_4())
            .bg(theme::signal_wash())
            .border_1()
            .border_color(theme::signal_line())
            .into_any_element()
    })
}
