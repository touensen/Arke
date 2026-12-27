// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drawing the List view (#364; its geometry and keys are `explorer/flow.rs`).
//!
//! The list is a row of columns in an area that scrolls sideways; the vertical wheel scrolls it
//! sideways too, as in File Explorer. Each column holds the rows the Details view draws, without
//! their other cells, so selection, the keyboard's item, renaming, dragging, drops, the check boxes
//! and what screen readers hear are the same. Only the columns in view are drawn: spacers before
//! and after them keep the list as wide as all of them.

use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use gpui::{
    AnyElement, App, Context, FontWeight, Pixels, Size, Window, canvas, div, point, prelude::*, px,
    size,
};

use super::super::flow::{self, Flow, Frame, Margins, Names, WidthKey};
use super::super::{Explorer, details, layout, tagging};
use super::list::states_width;
use super::list::{list_tail, scrollbar_gutter};
use super::tag_marks::row_tags_width;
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
        // The list's own scroll handle, which the marquee, the drag's edge scrolling and the
        // sideways scrollbar read too; only its sideways offset is used here.
        let handle = self.scroll.0.borrow().base_handle.clone();
        let asked = self.list_flow.reveal.take();
        let (flow, scroll) = self.lay_out_flow(&entries, -handle.offset().x, asked, window, cx);
        self.list_flow.set_laid(flow.clone());
        let offset = point(-scroll, Pixels::ZERO);
        if handle.offset() != offset {
            handle.set_offset(offset);
        }
        let shown = flow.shown(scroll, len);
        let first = shown.start * flow.rows;
        let end = (shown.end * flow.rows).min(len);
        let mut rows = self.render_rows(first..end, focused, cx).into_iter();
        let columns: Vec<AnyElement> = shown
            .clone()
            .map(|col| {
                div()
                    .debug_selector(move || format!("list-column-{col}"))
                    .flex_none()
                    .w(flow.pitch(col))
                    .pr(flow.pitch(col) - flow.cell(col))
                    .flex()
                    .flex_col()
                    .children(rows.by_ref().take(flow.rows))
                    .into_any_element()
            })
            .collect();
        // Blank for the columns before and after those drawn, so the list is as wide as all of
        // them and its scrollbar right.
        let before = flow.column_left(shown.start);
        let after = flow.content_w(len) - flow.column_left(shown.end);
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
    /// as last laid out, or the pane), scrolled `scroll` to the right or to the item `reveal`
    /// asks for, and where it is scrolled to: the columns drawn measured, those before them only
    /// placed ([`flow::FlowState::lay_out`]).
    fn lay_out_flow(
        &self,
        entries: &Arc<Vec<Entry>>,
        scroll: Pixels,
        reveal: Option<(usize, gpui::ScrollStrategy)>,
        window: &Window,
        cx: &App,
    ) -> (Flow, Pixels) {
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
        let row_h = snap(self.row_height());
        let margins = Margins {
            left: snap(theme::list_inset()),
            top: snap(theme::s_4()),
            bottom: scrollbar_gutter(),
            tail: list_tail(),
        };
        let gap = snap(flow::column_gap());
        let rows = flow::rows_in(view.height, row_h, margins);
        // In a sync root every item has a state after its name, so every row has its room: only
        // items with more than that one are measured besides the longest names.
        let in_cloud = self.current_path().is_some_and(|here| self.in_cloud(here));
        let common = usize::from(in_cloud);
        let key = WidthKey {
            extensions: self.display.show_extensions,
            text: theme::fs_14(),
            rows,
            chrome: snap(self.flow_name_chrome() + states_width(common)),
            cap: snap(flow::max_cell(view.width, margins.left, gap)),
            tags: tagging::tags_stamp(cx),
            states: self.states_stamp(),
            gap,
        };
        let frame = Frame {
            view,
            row_h,
            margins,
        };
        let measure = |entry: &Entry| snap(self.flow_name_width(entry, window));
        let known = |entry: &Entry| {
            let name = self.shown_name_of(entry);
            self.list_flow.known_width(&name).map(snap)
        };
        // The tags after the names: none looked up in a folder where nothing is tagged.
        let here = self
            .current_path()
            .and_then(|root| Self::folder_tags(root, cx));
        let tag_text =
            |text: &str| details::text_width(window, text, theme::fs_11(), FontWeight::NORMAL);
        let extra = |entry: &Entry| {
            let tags = here.as_ref().map_or(Pixels::ZERO, |here| {
                row_tags_width(&here.of(&entry.name), here.names, tag_text)
            });
            let states = states_width(self.states_of(entry, in_cloud)) - states_width(common);
            snap(tags) + snap(states)
        };
        let names = Names {
            measure,
            known,
            extra,
        };
        self.list_flow
            .lay_out(entries, key, frame, (scroll, reveal), names)
    }

    /// What a row of the List view takes besides its name: its padding, the check box and icon
    /// before the name, and a little air after it.
    fn flow_name_chrome(&self) -> Pixels {
        layout::row_pad_l() + self.name_lead(None) + theme::s_8() + layout::row_pad_r()
    }

    /// How wide `entry`'s name is drawn; measured once per name while the folder's list changes.
    fn flow_name_width(&self, entry: &Entry, window: &Window) -> Pixels {
        let name = self.shown_name_of(entry);
        self.list_flow
            .name_width(&name, || name_width(window, &name))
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
                    crate::redraw::after_this_frame(window);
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
