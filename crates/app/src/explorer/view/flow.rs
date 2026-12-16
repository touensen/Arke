//! Drawing the List view (#364; its geometry and keys are `explorer/flow.rs`).
//!
//! The list is a row of columns in an area that scrolls sideways; the vertical wheel scrolls it
//! sideways too, as in File Explorer. Each column holds the rows the Details view draws, without
//! their other cells, so selection, the keyboard's item, renaming, dragging, drops, the check boxes
//! and what screen readers hear are the same. Only the columns in view are drawn: spacers before
//! and after them keep the list as wide as all of them.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use gpui::{AnyElement, Context, Pixels, Size, Window, canvas, div, point, prelude::*, px, size};

use super::super::flow::{self, Flow, Margins, WidthKey};
use super::super::{Explorer, layout};
use super::list::{list_tail, scrollbar_gutter};
use crate::theme;

/// Sizes this close are the same: the area's size comes back from layout rounded to device pixels.
const SAME: f32 = 0.5;

impl Explorer {
    /// The List view of the `len` items shown.
    pub(super) fn flow_list(
        &mut self,
        len: usize,
        focused: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entries) = self.view() else {
            return div().flex_1().into_any_element();
        };
        let flow = self.lay_out_flow(&entries, window);
        self.list_flow.set_laid(flow);
        // The list's own scroll handle, which the marquee, the drag's edge scrolling and the
        // sideways scrollbar read too; only its sideways offset is used here.
        let handle = self.scroll.0.borrow().base_handle.clone();
        let mut scroll = -handle.offset().x;
        let asked = self.list_flow.reveal.take();
        if let Some((ix, strategy)) = asked {
            scroll = flow.scroll_to(ix.min(len.saturating_sub(1)), strategy, scroll, len);
        }
        let scroll = scroll.clamp(Pixels::ZERO, flow.max_scroll(len));
        let offset = point(-scroll, Pixels::ZERO);
        if handle.offset() != offset {
            handle.set_offset(offset);
        }
        let shown = flow.shown(scroll, len);
        let first = shown.start * flow.rows;
        let end = (shown.end * flow.rows).min(len);
        let tips = self.flow_tips(&entries, first..end, flow, window);
        let mut rows = self.render_rows(first..end, focused, tips, cx).into_iter();
        let columns: Vec<AnyElement> = shown
            .clone()
            .map(|col| {
                div()
                    .debug_selector(move || format!("list-column-{col}"))
                    .flex_none()
                    .w(flow.pitch)
                    .pr(flow.pitch - flow.cell)
                    .flex()
                    .flex_col()
                    .children(rows.by_ref().take(flow.rows))
                    .into_any_element()
            })
            .collect();
        // Blank for the columns before and after those drawn, so the list is as wide as all of
        // them and its scrollbar right.
        let before = flow.left + flow.pitch * shown.start as f32;
        let after = flow.content_w(len) - flow.left - flow.pitch * shown.end as f32;
        let area = div()
            .id("list-flow")
            .debug_selector(|| "list-flow".to_owned())
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_row()
            .items_start()
            // Sideways only; the vertical wheel scrolls it sideways (GPUI turns it when the area
            // scrolls one way).
            .overflow_x_scroll()
            .overflow_y_hidden()
            .track_scroll(&handle)
            .pt(flow.top)
            .child(div().flex_none().w(before))
            .children(columns)
            .child(div().flex_none().w(after.max(Pixels::ZERO)));
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(area)
            .child(self.flow_watch(flow.view, asked))
            .child(crate::scrollbar::hscrollbar(
                handle,
                Rc::clone(&self.hscrollbar_drag),
            ))
            .into_any_element()
    }

    /// The List view's geometry for `entries` in the area as last drawn (before it was: the list
    /// as last laid out, or the pane).
    fn lay_out_flow(&self, entries: &Arc<Vec<Entry>>, window: &Window) -> Flow {
        let view = self.list_flow.seen.get().unwrap_or_else(|| {
            let laid = self.list_bounds.get().size;
            let width = if laid.width > Pixels::ZERO {
                laid.width
            } else {
                self.measured.pane_width - layout::paper_margin()
            };
            // The list's bottom padding, or the window less the bars above and below the list.
            let height = if laid.height > Pixels::ZERO {
                laid.height - theme::s_8()
            } else {
                window.viewport_size().height
                    - theme::h_bar()
                    - theme::h_ctx()
                    - theme::paper_gap()
                    - theme::s_8()
            };
            size(width, height)
        });
        // As they are drawn, in whole device pixels: at 125% a row of 26.25 pixels is 26 tall, and
        // the geometry would be off by a row far down a tall column (#1449).
        let snap = |length| window.pixel_snap(length);
        let (cell, capped) = self.flow_cell(entries, window);
        Flow::new(
            view,
            snap(self.row_height()),
            (snap(cell), capped),
            snap(flow::column_gap()),
            Margins {
                left: snap(theme::list_inset()),
                top: snap(theme::s_4()),
                bottom: scrollbar_gutter(),
                tail: list_tail(),
            },
        )
    }

    /// What a row of the List view takes besides its name: its padding, the check box and icon
    /// before the name, and a little air after it.
    fn flow_name_chrome(&self) -> Pixels {
        layout::row_pad_l() + self.name_lead(None) + theme::s_8() + layout::row_pad_r()
    }

    /// The cells' width for `entries`: what the widest of the longest names needs, within the
    /// bounds, and whether some name is cut off. Worked out once per listing (and when extensions
    /// or check boxes are shown or hidden): a pass over the names' lengths and
    /// [`flow::MEASURED`] text measurements, whatever the folder's size.
    fn flow_cell(&self, entries: &Arc<Vec<Entry>>, window: &Window) -> (Pixels, bool) {
        let key = WidthKey {
            extensions: self.display.show_extensions,
            checkboxes: self.display.show_checkboxes,
            text: theme::fs_14(),
        };
        if let Some(known) = self.list_flow.width_for(entries, key) {
            return known;
        }
        let widest = flow::longest(entries, flow::MEASURED)
            .into_iter()
            .filter_map(|ix| entries.get(ix))
            .map(|entry| name_width(window, &self.shown_name_of(entry)))
            .max()
            .unwrap_or(Pixels::ZERO);
        let wanted = self.flow_name_chrome() + widest;
        let cell = (
            wanted.clamp(flow::min_cell(), flow::max_cell()),
            wanted > flow::max_cell(),
        );
        self.list_flow.keep_width(entries, key, cell);
        cell
    }

    /// Which items of `range` get a tooltip with their whole name: those cut off, only measured
    /// when some name is ([`Flow::capped`]).
    fn flow_tips(
        &self,
        entries: &[Entry],
        range: Range<usize>,
        flow: Flow,
        window: &Window,
    ) -> Vec<bool> {
        if !flow.capped {
            return Vec::new();
        }
        let room = flow.cell - self.flow_name_chrome();
        range
            .filter_map(|ix| entries.get(ix))
            .map(|entry| name_width(window, &self.shown_name_of(entry)) > room)
            .collect()
    }

    /// Notes the size the area was drawn at. Laid out for another size (the first frame, the
    /// window resized, the view just switched to), the list is laid out again, and the item it
    /// was scrolled to (`asked`) is scrolled to again for the new size.
    fn flow_watch(
        &self,
        laid: Size<Pixels>,
        asked: Option<(usize, gpui::ScrollStrategy)>,
    ) -> impl IntoElement + use<> {
        let seen = Rc::clone(&self.list_flow.seen);
        let reveal = Rc::clone(&self.list_flow.reveal);
        canvas(
            move |bounds, window, _| {
                seen.set(Some(bounds.size));
                let moved = |a: Pixels, b: Pixels| (a - b).abs() > px(SAME);
                if moved(bounds.size.width, laid.width) || moved(bounds.size.height, laid.height) {
                    if let Some(asked) = asked
                        && reveal.get().is_none()
                    {
                        reveal.set(Some(asked));
                    }
                    window.refresh();
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    }
}

/// `name` as wide as a row draws it.
fn name_width(window: &Window, name: &str) -> Pixels {
    super::super::details::text_width(window, name, theme::fs_14(), gpui::FontWeight::NORMAL)
}
