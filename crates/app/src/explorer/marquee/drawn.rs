// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The rectangle itself, the same over every list of items: from the press to the release, the
//! scrolling past an edge, the box that is drawn, and which rows or tiles it reaches. A list says
//! where it lies and selects what the box covers ([`MarqueeList`]).

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use arke_core::{Entry, Selection};
use gpui::{
    AnyElement, Axis, Bounds, Context, DispatchPhase, HitboxBehavior, MouseButton, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollHandle, Size, Task, TouchDragEvent, TouchPhase,
    UniformListScrollHandle, canvas, div, point, prelude::*, px,
};

use super::super::dnd::SCROLL_TICK;
use crate::theme;

/// Scroll per tick while dragged past the edge, as a fraction of the overshoot
const EDGE_SCROLL: f32 = 0.5;

/// Visible list bounds (for marquee and auto-scroll)
pub(crate) type ListBounds = Rc<Cell<Bounds<Pixels>>>;

/// A rectangle being drawn, or a press that may become one. `R` is how the list tells its rows.
pub(crate) struct Marquee<R> {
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
    row: Option<R>,
    /// Scrolls the list while the pointer rests past its edge (#2995); goes with the marquee.
    scrolling: Option<Task<()>>,
}

/// Where the list a marquee is drawn over lies.
pub(crate) struct Ground {
    /// The list, in the window.
    pub(crate) bounds: Bounds<Pixels>,
    /// Where its first row starts while nothing is scrolled, in the window.
    pub(crate) rows: Point<Pixels>,
    pub(crate) scroll: ScrollHandle,
    /// How far something around the list moved it sideways since the press (the column view's
    /// strip), besides its own scroll.
    pub(crate) strip: Pixels,
    /// It scrolls sideways only (the List view), not up and down.
    pub(crate) sideways: bool,
}

impl Ground {
    /// How far what the marquee started on has moved since it was at the list's start.
    fn content(&self) -> Point<Pixels> {
        self.scroll.offset() + point(self.strip, px(0.))
    }

    /// Dragged to `at` outside the list: scrolls that way. Whether it moved: not with `at`
    /// inside, nor at the list's end.
    fn scroll_past_edge(&self, at: Point<Pixels>) -> bool {
        let past = |at: Pixels, start: Pixels, end: Pixels| {
            if at > end {
                at - end
            } else if at < start {
                at - start
            } else {
                px(0.)
            }
        };
        let (offset, max) = (self.scroll.offset(), self.scroll.max_offset());
        let to = |now: Pixels, max: Pixels, over: Pixels| {
            (now - over * EDGE_SCROLL).min(px(0.)).max(-max)
        };
        let view = self.bounds;
        let next = if self.sideways {
            match past(at.x, view.left(), view.right()) {
                over if over != px(0.) => point(to(offset.x, max.x, over), offset.y),
                _ => return false,
            }
        } else {
            match past(at.y, view.top(), view.bottom()) {
                over if over != px(0.) => point(offset.x, to(offset.y, max.y, over)),
                _ => return false,
            }
        };
        self.scroll.set_offset(next);
        next != offset
    }
}

/// A list a marquee can be drawn over.
pub(crate) trait MarqueeList: Sized + 'static {
    /// How it tells its rows.
    type Row: 'static;

    fn marquee(&self) -> Option<&Marquee<Self::Row>>;
    fn marquee_mut(&mut self) -> &mut Option<Marquee<Self::Row>>;

    /// Where the list was drawn: measured here, at every frame.
    fn list_bounds(&self) -> &ListBounds;

    fn ground(&self) -> Ground;

    /// Selects what `area` reaches into (from where the rows start, scrolled to the top), with
    /// what was selected before (`base`), or flipped in it with `toggle`.
    fn select_in_area(&mut self, area: Bounds<Pixels>, base: Vec<Arc<str>>, toggle: bool);

    /// A box drawn from a row was let go: this runs before that row's click, which then selects,
    /// opens and renames nothing.
    fn drew_from_row(&mut self);

    /// Whether a finger that went down at `start` in the list and moves along `axis` presses there
    /// instead of scrolling (#2409): it moves a way the list doesn't scroll.
    fn takes_finger(&self, start: Point<Pixels>, axis: Axis, cx: &Context<Self>) -> bool;

    /// A press at `position` may draw a box, from the selection `base`; on the blank space of a
    /// row, `row`. It does once the pointer moves past the drag threshold.
    fn start_marquee(
        &mut self,
        position: Point<Pixels>,
        base: Vec<Arc<str>>,
        toggle: bool,
        row: Option<Self::Row>,
    ) {
        let start = position - self.ground().content();
        *self.marquee_mut() = Some(Marquee {
            start,
            current: position,
            base,
            toggle,
            dragging: false,
            row,
            scrolling: None,
        });
    }

    fn marquee_moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        // An item's drag that started anyway (the press moved on before the row was drawn without
        // its drag) wins over a marquee from that row.
        if self.marquee().is_some_and(|m| m.row.is_some()) && cx.has_active_drag() {
            *self.marquee_mut() = None;
            cx.notify();
            return;
        }
        let ground = self.ground();
        let Some(marquee) = self.marquee_mut() else {
            return;
        };
        marquee.current = position;
        let moved = (position - (marquee.start + ground.content())).map(|v| v.abs());
        let threshold = cx.drag_threshold();
        if !marquee.dragging && moved.x < threshold.width && moved.y < threshold.height {
            return;
        }
        marquee.dragging = true;
        // Scrolls at once, then on every tick for as long as the pointer rests out there.
        if marquee.scrolling.is_none() && ground.scroll_past_edge(position) {
            marquee.scrolling = Some(Self::keep_scrolling(cx));
        }
        self.select_under_marquee(cx);
    }

    /// Scrolls on, a tick at a time, until the pointer is back inside or the list ends.
    fn keep_scrolling(cx: &Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SCROLL_TICK).await;
                if !this.update(cx, Self::scroll_tick).unwrap_or(false) {
                    break;
                }
            }
        })
    }

    /// One tick of [`Self::keep_scrolling`]: whether to go on.
    fn scroll_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let ground = self.ground();
        let Some(marquee) = self.marquee_mut() else {
            return false;
        };
        if !ground.scroll_past_edge(marquee.current) {
            marquee.scrolling = None;
            return false;
        }
        self.select_under_marquee(cx);
        true
    }

    /// Selects what the box reaches as the list is scrolled now.
    fn select_under_marquee(&mut self, cx: &mut Context<Self>) {
        let ground = self.ground();
        let Some(marquee) = self.marquee() else {
            return;
        };
        let (base, toggle) = (marquee.base.clone(), marquee.toggle);
        // From the rows' start, scrolled to the top.
        let offset = ground.scroll.offset();
        let from = marquee.start + ground.content() - ground.rows - offset;
        let to = marquee.current - ground.rows - offset;
        let area = Bounds::from_corners(
            point(from.x.min(to.x), from.y.min(to.y)),
            point(from.x.max(to.x), from.y.max(to.y)),
        );
        self.select_in_area(area, base, toggle);
        cx.notify();
    }

    fn marquee_released(&mut self, cx: &mut Context<Self>) {
        if let Some(marquee) = self.marquee_mut().take() {
            if marquee.dragging && marquee.row.is_some() {
                self.drew_from_row();
            }
            cx.notify();
        }
    }

    /// The layer over the list: measures it, listens for the drag and draws the box. The drag's
    /// events are heard from the whole window, so they arrive outside the list too.
    fn render_marquee(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let bounds = Rc::clone(self.list_bounds());
        let active = self.marquee().is_some();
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
                    let axis = if by.x.abs() > by.y.abs() {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    };
                    // Offered as it goes down too, when it isn't known yet which way it moves.
                    if phase == DispatchPhase::Bubble
                        && e.phase == TouchPhase::Started
                        && by != Point::default()
                        && hitbox.is_hovered(window)
                        && target
                            .update(cx, |this, cx| this.takes_finger(e.start_position, axis, cx))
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
                                this.marquee_moved(e.position, cx);
                            } else {
                                this.marquee_released(cx);
                            }
                        });
                    }
                });
                let target = this;
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        target.update(cx, Self::marquee_released);
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element();
        let mut out = vec![capture];
        if let Some(marquee) = self.marquee().filter(|m| m.dragging) {
            let ground = self.ground();
            let origin = ground.bounds.origin;
            // In the column view the box stays in the current column.
            let left = ground.rows.x - origin.x;
            let start = marquee.start + ground.content() - origin;
            let end = marquee.current - origin;
            out.extend(marquee_box(
                point(start.x.max(left), start.y),
                point(end.x.max(left), end.y),
                ground.bounds.size,
            ));
        }
        out
    }
}

impl<R: PartialEq> Marquee<R> {
    /// Whether it was started from the blank space of `row`: the row doesn't drag its item then.
    pub(crate) fn is_from(&self, row: &R) -> bool {
        self.row.as_ref() == Some(row)
    }
}

/// Selects the items at `hits` of `list`, which a marquee reaches into: with the selection before
/// the drag (`base`), or flipped in it with `toggle` (Ctrl, #1950). The cursor goes to the last.
pub(crate) fn select_hits(
    selection: &mut Selection,
    list: &[Entry],
    cursor: &mut Option<usize>,
    hits: &[usize],
    base: Vec<Arc<str>>,
    toggle: bool,
) {
    let named = |ix: usize| list.get(ix).map(|e| Arc::clone(&e.name));
    let inside = hits.iter().filter_map(|&ix| named(ix));
    selection.select_names(marquee_selection(base, inside, toggle));
    if let Some(&last) = hits.last() {
        *cursor = Some(last);
    }
    selection.set_cursor_name(cursor.and_then(named));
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

/// The height a list really drew its items at: what it laid out (whole device pixels, so at 125%
/// or 150% not what the row or tile sizes add up to) over how many `items` it had. A computed
/// height drifts from it by a fraction a row, a row and more far down a long folder (#1270,
/// #1449). `computed` is used before the first layout.
pub(crate) fn drawn_height(
    list: &UniformListScrollHandle,
    items: usize,
    computed: Pixels,
) -> Pixels {
    match list.0.borrow().last_item_size.map(|s| s.contents.height) {
        Some(all) if items > 0 && all > Pixels::ZERO => all / items as f32,
        _ => computed,
    }
}

/// The lines of `height` that lie between `top` and `bottom` (from where the first one starts).
/// They may go on past the list's last line.
pub(crate) fn lines_between(top: Pixels, bottom: Pixels, height: Pixels) -> Range<usize> {
    if bottom < px(0.) || height <= px(0.) {
        return 0..0;
    }
    let first = (top / height).floor().max(0.) as usize;
    first..(bottom / height).floor() as usize + 1
}

/// The lines of a list `tall` high that are on screen, each `line` high. They may go on past the
/// list's last line.
pub(crate) fn lines_on_screen(
    list: &UniformListScrollHandle,
    tall: Pixels,
    line: Pixels,
) -> Range<usize> {
    let top = -list.0.borrow().base_handle.offset().y;
    // Counts of lines, never negative.
    let above = (top / line).floor().max(0.) as usize;
    above..((top + tall) / line).ceil().max(0.) as usize
}

/// How a list's tiles lie: from its first line down.
pub(crate) struct Tiles {
    /// How many are on a line.
    pub(crate) across: usize,
    /// The space left of the first.
    pub(crate) left: Pixels,
    pub(crate) width: Pixels,
    /// The space between two.
    pub(crate) gap: Pixels,
    /// How tall a line is.
    pub(crate) line: Pixels,
}

impl Tiles {
    /// The columns that lie between `left` and `right`. The space after a tile belongs to none: a
    /// box that starts in it reaches the next one, and one that ends there reaches back only to
    /// that tile.
    pub(super) fn columns(&self, left: Pixels, right: Pixels) -> Range<usize> {
        let pitch = self.width + self.gap;
        let column = |x: Pixels| ((x - self.left) / pitch).floor();
        let mut first = column(left);
        if left - self.left - pitch * first >= self.width {
            first += 1.;
        }
        let (first, last) = (first.max(0.), column(right));
        if last < first {
            return 0..0;
        }
        first as usize..(last as usize + 1).min(self.across.max(1))
    }

    /// The tiles `area` reaches into, of `len`.
    pub(crate) fn hits(&self, area: Bounds<Pixels>, len: usize) -> Vec<usize> {
        let across = self.across.max(1);
        let columns = self.columns(area.left(), area.right());
        let lines = lines_between(area.top(), area.bottom(), self.line);
        let end = lines.end.min(len.div_ceil(across));
        (lines.start..end)
            .flat_map(|line| columns.clone().map(move |column| line * across + column))
            .filter(|&ix| ix < len)
            .collect()
    }
}

/// The marquee's box from `start` to `end` (relative to the list), cut to the list's `size`: once
/// the list has scrolled, where the drag started can be far above or below what is shown, and the
/// box drew over the tabs and the toolbar (#1313). `None` once nothing of it is in view.
fn marquee_box(start: Point<Pixels>, end: Point<Pixels>, size: Size<Pixels>) -> Option<AnyElement> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x0: f32, y0: f32, x1: f32, y1: f32) -> Bounds<Pixels> {
        Bounds::from_corners(point(px(x0), px(y0)), point(px(x1), px(y1)))
    }

    /// Three tiles of 100 to a line, 10 apart, from 5 on; a line is 50 tall; eight tiles.
    #[test]
    fn a_box_reaches_the_tiles_it_touches() {
        let tiles = Tiles {
            across: 3,
            left: px(5.),
            width: px(100.),
            gap: px(10.),
            line: px(50.),
        };
        let hits = |x0, y0, x1, y1| tiles.hits(area(x0, y0, x1, y1), 8);
        assert_eq!(hits(0., 0., 10., 10.), [0]);
        assert_eq!(hits(50., 10., 150., 60.), [0, 1, 3, 4]);
        assert_eq!(hits(106., 0., 200., 10.), [1], "from the space after one");
        assert_eq!(hits(50., 0., 110., 10.), [0], "to the space after one");
        assert!(hits(106., 0., 112., 10.).is_empty(), "between two");
        assert_eq!(hits(0., 110., 1_000., 1_000.), [6, 7], "a short last line");
        assert!(hits(0., 400., 1_000., 500.).is_empty(), "under them");
        assert!(hits(0., -20., 1_000., -5.).is_empty(), "over them");
        assert!(hits(0., 0., 4., 10.).is_empty(), "left of them");
    }

    #[test]
    fn a_box_reaches_the_lines_it_touches() {
        let lines = |top, bottom| lines_between(px(top), px(bottom), px(20.));
        assert_eq!(lines(0., 5.), 0..1);
        assert_eq!(lines(-30., 41.), 0..3);
        assert_eq!(lines(25., 59.), 1..3);
        assert!(lines(-30., -1.).is_empty());
        assert!(lines_between(px(0.), px(5.), px(0.)).is_empty());
    }
}
