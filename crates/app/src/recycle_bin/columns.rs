// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How the Recycle Bin's columns lie: against the right edge, Name taking what they leave. In a
//! narrow list the original location gives way (#1948). The headers, their dividers and the
//! fitting are a folder's (`explorer/header.rs`), the widths those of the Details view and the
//! search results.

use std::borrow::Cow;

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, Pixels, Point, SharedString, Window,
    div, prelude::*, px,
};

use super::select::BinItem;
use super::{Column, RecycleBin, size_text};
use crate::explorer::checks::CheckList as _;
use crate::explorer::{
    ColumnList, Divider, Measure, Resizing, SortedBy, ViewMode, beside_text, label_cell,
    lines_on_screen, text_width,
};
use crate::prefs::Col;
use crate::theme;

/// The narrowest the Name column is left when the other columns are shown (#1948).
fn name_min() -> Pixels {
    theme::scaled_px(200.)
}

/// Between two things in a row.
fn gap() -> Pixels {
    crate::explorer::col_gap()
}

impl RecycleBin {
    /// What a row has before its name: the check box, when there are any, and the icon, each with
    /// the gap after it.
    fn lead(&self) -> Pixels {
        let icon = theme::icon() + gap();
        if self.display.checkboxes {
            theme::icon() + gap() + icon
        } else {
            icon
        }
    }

    /// What a list row needs besides the Name column: the margins and padding, what is before the
    /// name and the columns after it with their gaps. `skip` is a column counted as empty (the one
    /// being sized), and the original location column counts as wide as it is drawn, `None` when
    /// it isn't.
    fn rows_fixed(&self, from: Option<Pixels>, skip: Option<Col>) -> Pixels {
        let width = |col: Col, w: Pixels| if skip == Some(col) { px(0.) } else { w };
        let mut fixed = theme::s_8() * 2.
            + theme::s_12() * 2.
            + self.lead()
            + gap() * 2.
            + width(Col::Modified, crate::prefs::modified_width())
            + width(Col::Size, crate::prefs::size_width());
        if let Some(from) = from {
            fixed += gap() + width(Col::Location, from);
        }
        fixed
    }

    /// How wide the original location column is drawn in a `list` this wide, `None` when Name
    /// needs its room (#1948). A width dragged beyond what the list has is cut to what is left, so
    /// the column and its divider stay where they can be dragged back (#2669); only a list too
    /// narrow for the column at its default width does without it.
    pub(super) fn origin_width(&self, list: Pixels) -> Option<Pixels> {
        let wanted = crate::prefs::width(Col::Location);
        let room = list - name_min() - self.rows_fixed(Some(px(0.)), None);
        (room >= wanted.min(Col::Location.default_width())).then(|| wanted.min(room))
    }
}

impl Column {
    /// The column whose width it has, `None` for Name, which takes what the others leave.
    const fn sized_as(self) -> Option<Col> {
        match self {
            Self::Name => None,
            Self::From => Some(Col::Location),
            Self::Deleted => Some(Col::Modified),
            Self::Size => Some(Col::Size),
        }
    }

    fn of(col: Col) -> Option<Self> {
        [Self::From, Self::Deleted, Self::Size]
            .into_iter()
            .find(|column| column.sized_as() == Some(col))
    }
}

impl ColumnList for RecycleBin {
    const DIVIDER: Divider = Divider::Left;

    fn resizing(&self) -> &Resizing {
        &self.resizing
    }

    fn resizing_mut(&mut self) -> &mut Resizing {
        &mut self.resizing
    }

    fn column_label(&self, col: Col) -> Cow<'static, str> {
        Column::of(col).map_or(Cow::Borrowed(""), Column::label)
    }

    fn sized_columns(&self, window: &Window) -> Option<Vec<Col>> {
        let header = self.view == ViewMode::Details && !self.items.is_empty();
        header.then(|| {
            let from = self.origin_width(self.list_width(window));
            let from = from.map(|_| Col::Location);
            [Col::Modified, Col::Size].into_iter().chain(from).collect()
        })
    }

    /// The original location can be narrower than the width it was given.
    fn drawn_width(&self, col: Col, window: &Window) -> Pixels {
        (col == Col::Location)
            .then(|| self.origin_width(self.list_width(window)))
            .flatten()
            .unwrap_or_else(|| crate::prefs::width(col))
    }

    /// Name keeps its minimum: a column grows only into the room the others leave.
    fn widest(&self, col: Col, window: &Window) -> Option<Pixels> {
        let list = self.list_width(window);
        // Whole pixels, as widths are kept: rounded up, a column would take more than that.
        Some((list - name_min() - self.rows_fixed(self.origin_width(list), Some(col))).floor())
    }

    fn give_width(&mut self, col: Col, width: Option<Pixels>, cx: &mut Context<Self>) {
        crate::prefs::set_width(col, width, cx);
    }

    fn save_widths(&mut self, cx: &mut Context<Self>) {
        crate::prefs::save_widths(cx);
    }

    fn cell_widths(&self, col: Col, measure: Measure<'_>) -> Option<Vec<Pixels>> {
        let column = Column::of(col)?;
        let tall = self.list_bounds.get().size.height;
        let rows = lines_on_screen(&self.scroll, tall, self.line_h());
        let widths = rows.map_while(|row| {
            let (text, size) = self.cell_text(column, self.at_row(row)?);
            Some(measure(&text, size))
        });
        Some(widths.collect())
    }
}

impl RecycleBin {
    /// What `item`'s cell in `column` says, and how large.
    fn cell_text(&self, column: Column, item: &BinItem) -> (String, Pixels) {
        match column {
            Column::Name => (self.name_of(item).to_string(), theme::fs_14()),
            Column::From => (item.from.display().to_string(), theme::fs_12()),
            Column::Deleted => (
                self.deleted_text(item, crate::prefs::full_dates()),
                theme::fs_12(),
            ),
            Column::Size => (size_text(item), theme::fs_12()),
        }
    }

    /// Whether a press at `position` on `row` is on its blank space, rather than on its box, its
    /// icon or the text of one of its columns, by the rule of a folder's rows. A tile has none.
    pub(super) fn press_on_blank(
        &self,
        row: usize,
        position: Point<Pixels>,
        window: &Window,
    ) -> bool {
        let Some(item) = self.at_row(row).filter(|_| self.view == ViewMode::Details) else {
            return false;
        };
        let list = self.list_bounds.get();
        let x = position.x - list.left() - theme::s_8() - theme::s_12();
        if x < px(0.) {
            return true;
        }
        // The box, the icon and the gap after them are the item's.
        if x < self.lead() {
            return false;
        }
        let from = self.origin_width(list.size.width);
        let name = list.size.width - self.rows_fixed(from, None);
        let columns = [
            Some((Column::Name, name, false)),
            from.map(|width| (Column::From, width, false)),
            Some((Column::Deleted, crate::prefs::modified_width(), false)),
            Some((Column::Size, crate::prefs::size_width(), true)),
        ];
        let cells = columns.into_iter().flatten();
        // Each column comes after a gap, Name too.
        beside_text(x - self.lead() + gap(), gap(), cells, |column| {
            let (text, size) = self.cell_text(column, item);
            text_width(window, &text, size, FontWeight::NORMAL)
        })
    }

    pub(super) fn render_header(
        &self,
        from: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(theme::h_header())
            .mx(theme::s_8())
            .px(theme::s_12())
            .gap(gap())
            .border_b_1()
            .border_color(theme::line())
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            .children(self.display.checkboxes.then(|| self.header_checkbox(cx)))
            .child(div().w(theme::icon()).flex_none())
            .child(self.header_cell(Column::Name, None, cx))
            .children(from.map(|width| self.header_cell(Column::From, Some(width), cx)))
            .child(self.header_cell(Column::Deleted, Some(crate::prefs::modified_width()), cx))
            .child(self.header_cell(Column::Size, Some(crate::prefs::size_width()), cx))
    }

    fn header_cell(
        &self,
        column: Column,
        width: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sorted = (self.sort.0 == column).then(|| SortedBy::alone(self.sort.1));
        let cell = label_cell(
            ("recycle-header", column as usize),
            || format!("recycle-header-{column:?}"),
            SharedString::from(column.label()),
            sorted,
            true,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.set_sort(column, cx);
        }));
        match (width, column.sized_as()) {
            (Some(width), Some(col)) => {
                let cell = cell
                    .w(width)
                    .flex_none()
                    .when(column == Column::Size, gpui::Styled::justify_end);
                self.resizable(cell, col, cx).into_any_element()
            }
            // A narrow Name cuts its label; it never draws over the next header.
            _ => cell.flex_1().min_w_0().overflow_hidden().into_any_element(),
        }
    }
}
