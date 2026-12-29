// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What is over the columns of a list, in a folder, the search results and the Recycle Bin alike:
//! a column's label with its sort arrow ([`label_cell`]), and the divider that sizes the column,
//! dragged, or double-clicked to fit what the rows on screen show ([`ColumnList`]).
//!
//! Which columns there are, how they lie and where their widths are kept is each list's own.

use std::borrow::Cow;

use gpui::{
    Context, CursorStyle, ElementId, FontWeight, IntoElement, MouseDownEvent, MouseMoveEvent,
    Pixels, SharedString, Window, div, prelude::*, px, svg,
};

use super::FitColumns;
use super::details::text_width;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::prefs::Col;
use crate::splitter::{DragEnd, Look, Splitter};
use crate::theme;

/// The column divider being dragged, and whether a width changed that isn't saved yet.
#[derive(Default)]
pub(crate) struct Resizing {
    /// Which column's, where (x) it was pressed, and the column's width then.
    drag: Option<(Col, Pixels, Pixels)>,
    /// Saved on release.
    changed: bool,
}

impl Resizing {
    /// A divider is being dragged and has moved.
    pub(super) const fn moved(&self) -> bool {
        self.changed && self.drag.is_some()
    }

    /// A divider is being dragged.
    #[cfg(test)]
    pub(super) const fn dragging(&self) -> bool {
        self.drag.is_some()
    }
}

/// Which of its edges a column's divider is on. The other one stays where it is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Divider {
    /// The columns run on from the left: the ones after it move along.
    Right,
    /// The columns lie against the right edge, and the first one takes what they leave.
    Left,
}

/// Measures a text at a size, in the weight the rows have.
pub(crate) type Measure<'a> = &'a dyn Fn(&str, Pixels) -> Pixels;

/// A list with columns to size.
pub(crate) trait ColumnList: Sized + 'static {
    const DIVIDER: Divider;

    fn resizing(&self) -> &Resizing;
    fn resizing_mut(&mut self) -> &mut Resizing;

    /// What `col`'s header says.
    fn column_label(&self, col: Col) -> Cow<'static, str>;

    /// The columns that can be sized, `None` while the list shows none.
    fn sized_columns(&self, window: &Window) -> Option<Vec<Col>>;

    /// How wide `col` is drawn.
    fn drawn_width(&self, col: Col, window: &Window) -> Pixels;

    /// How wide `col` can be made, where that has an end.
    fn widest(&self, _col: Col, _window: &Window) -> Option<Pixels> {
        None
    }

    /// Makes `col` as wide as `width` (`None`: its default) until the widths are saved.
    fn give_width(&mut self, col: Col, width: Option<Pixels>, cx: &mut Context<Self>);

    /// Saves the widths.
    fn save_widths(&mut self, cx: &mut Context<Self>);

    /// How wide what `col` shows in each row on screen is, `None` without a list.
    fn cell_widths(&self, col: Col, measure: Measure<'_>) -> Option<Vec<Pixels>>;

    /// What comes before the label in `col`'s header.
    fn before_label(&self, _col: Col) -> Pixels {
        px(0.)
    }

    /// A divider was pressed.
    fn divider_pressed(&mut self, _: &mut Context<Self>) {}

    fn resize(&mut self, col: Col, width: Option<Pixels>, cx: &mut Context<Self>) {
        self.give_width(col, width, cx);
        self.resizing_mut().changed = true;
    }

    fn save_resized(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.resizing_mut().changed) {
            self.save_widths(cx);
        }
    }

    /// `wanted` for `col`, which was `now` wide, as far as it goes: a column that is wider than
    /// it can be made isn't cut by a try to widen it.
    fn within(&self, col: Col, wanted: Pixels, now: Pixels, window: &Window) -> Pixels {
        match self.widest(col, window) {
            Some(widest) if wanted > now => wanted.min(widest.max(now)),
            _ => wanted,
        }
    }

    /// A divider was double-clicked, or "Size column to fit" chosen on the header's menu (#1398):
    /// fits `col` to what the visible rows show in it (and its header), like Explorer; with nothing
    /// to measure, back to its default width.
    fn autofit_column(&mut self, col: Col, window: &Window, cx: &mut Context<Self>) {
        let width = self
            .fitted_width(col, window)
            .map(|wanted| self.within(col, wanted, self.drawn_width(col, window), window));
        log::info!("column fit: {col:?} {width:?}");
        self.resize(col, width, cx);
        self.save_resized(cx);
        cx.notify();
    }

    /// Ctrl+numpad plus: fits every column to its content. Where there are none the key passes
    /// on.
    fn fit_columns(&mut self, _: &FitColumns, window: &mut Window, cx: &mut Context<Self>) {
        if !self.fit_all_columns(window, cx) {
            cx.propagate();
        }
    }

    /// Fits each shown column as a double-click on its divider does (the same measuring, so
    /// bounded to the rows on screen), saving the widths once. Returns false where there is no
    /// header to fit.
    fn fit_all_columns(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(columns) = self.sized_columns(window) else {
            return false;
        };
        // Without rows nothing is measured: the columns stay as they are.
        let mut fitted: Vec<(Col, Pixels)> = columns
            .into_iter()
            .filter_map(|col| Some((col, self.fitted_width(col, window)?)))
            .collect();
        // Where the columns share the list's width, those that get narrower make the room first.
        fitted.sort_by_key(|&(col, width)| width > self.drawn_width(col, window));
        log::info!("column fit all: {fitted:?}");
        for (col, wanted) in fitted {
            let width = self.within(col, wanted, self.drawn_width(col, window), window);
            self.resize(col, Some(width), cx);
        }
        self.save_resized(cx);
        cx.notify();
        true
    }

    /// The width `col` needs for its header and the rows on screen (`None` without rows).
    fn fitted_width(&self, col: Col, window: &Window) -> Option<Pixels> {
        let measure = |text: &str, size: Pixels| text_width(window, text, size, FontWeight::NORMAL);
        let widths = self.cell_widths(col, &measure)?;
        if widths.is_empty() {
            return None;
        }
        // The header: its label (semibold, as the primary sort key draws it) with room for the
        // sort arrow and the key's place.
        let label = self.column_label(col);
        let header = self.before_label(col)
            + text_width(window, &label, theme::fs_12(), theme::FW_STRONG)
            + (theme::s_4() + theme::icon_sm()) * 2.;
        // A little air so subpixel rounding never truncates the widest text.
        let widest = widths.into_iter().fold(header, Ord::max);
        Some((widest + theme::s_4()).ceil())
    }

    /// `cell` with its column's divider on its edge.
    fn resizable<E: ParentElement + Styled>(&self, cell: E, col: Col, cx: &mut Context<Self>) -> E {
        cell.relative().child(self.divider(col, cx))
    }

    /// The divider on a column header's edge, in the gap to the next column (or the row's padding
    /// after the last one): drag to resize, double-click to fit the content.
    fn divider(&self, col: Col, cx: &mut Context<Self>) -> impl IntoElement {
        // Columns are 12 px apart: the divider sits in the middle, 8 px wide for an easy grab.
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(theme::scaled_px(8.))
            .flex()
            .justify_center();
        let hit = match Self::DIVIDER {
            Divider::Right => hit.right(px(-10.)),
            Divider::Left => hit.left(px(-10.)),
        };
        let line = div()
            .w(px(1.))
            .h(theme::scaled_px(14.))
            .my_auto()
            .bg(theme::line());
        let dragging = self.resizing().drag.is_some_and(|d| d.0 == col);
        Splitter::new(("col-resize", col as usize), CursorStyle::ResizeLeftRight)
            .look(Look::Subtle)
            .dragging(dragging)
            .on_start(
                cx.listener(move |this, e: &MouseDownEvent, window: &mut Window, cx| {
                    log::info!("column resize start: {col:?}");
                    this.divider_pressed(cx);
                    let now = this.drawn_width(col, window);
                    this.resizing_mut().drag = Some((col, e.position.x, now));
                }),
            )
            .on_double_click(
                cx.listener(move |this, _: &MouseDownEvent, window: &mut Window, cx| {
                    this.divider_pressed(cx);
                    this.autofit_column(col, window, cx);
                }),
            )
            // The column's other edge stays put; this one moves as far as the cursor did since the
            // press, so it neither jumps to the cursor nor lags behind it.
            .on_drag(
                cx.listener(move |this, e: &MouseMoveEvent, window: &mut Window, cx| {
                    if let Some((c, from, start)) = this.resizing().drag
                        && c == col
                    {
                        let by = match Self::DIVIDER {
                            Divider::Right => e.position.x - from,
                            Divider::Left => from - e.position.x,
                        };
                        let width = this.within(col, start + by, start, window);
                        this.resize(col, Some(width), cx);
                        cx.notify();
                    }
                }),
            )
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if this.resizing_mut().drag.take().is_some() {
                    this.save_resized(cx);
                    cx.notify();
                }
            }))
            .render(hit, line)
    }
}

/// How a list is sorted by a column.
#[derive(Clone, Copy)]
pub(crate) struct SortedBy {
    pub(crate) ascending: bool,
    /// Its place among the columns sorted by, from 0.
    pub(crate) place: usize,
    /// There are more of them: the place is written.
    pub(crate) several: bool,
}

impl SortedBy {
    /// The only column sorted by.
    pub(crate) const fn alone(ascending: bool) -> Self {
        Self {
            ascending,
            place: 0,
            several: false,
        }
    }
}

/// A column's header: its label, and the arrow while the list is sorted by it (up for ascending),
/// with its place when it is sorted by more than one. The caller sets the width and, where the
/// column `sorts`, the click.
pub(crate) fn label_cell(
    id: impl Into<ElementId>,
    selector: impl FnOnce() -> String,
    label: SharedString,
    sorted: Option<SortedBy>,
    sorts: bool,
) -> gpui::Stateful<gpui::Div> {
    let arrow = sorted.map(|by| {
        svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .flex_none()
            .text_color(theme::text_muted())
            .with_transformation(gpui::Transformation::rotate(gpui::radians(
                if by.ascending {
                    -std::f32::consts::FRAC_PI_2
                } else {
                    std::f32::consts::FRAC_PI_2
                },
            )))
    });
    let place = sorted.filter(|by| by.several).map(|by| {
        div()
            .flex_none()
            .text_size(theme::fs_11())
            .text_color(theme::text_subtle())
            .child((by.place + 1).to_string())
    });
    div()
        .id(id)
        .debug_selector(selector)
        .a11y_column_header(label.clone(), sorted.map(|by| by.ascending))
        .flex()
        .h_full()
        .items_center()
        .gap(theme::s_4())
        .when(sorted.is_some(), |d| d.text_color(theme::text()))
        .when(sorted.is_some_and(|by| by.place == 0), |d| {
            d.font_weight(theme::FW_STRONG)
        })
        .child(div().min_w_0().truncate().child(label))
        .children(arrow)
        .children(place)
        .when(sorts, |d| {
            d.cursor_pointer().hover(|s| s.text_color(theme::text()))
        })
}
