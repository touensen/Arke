// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Details view columns: the header (sorting, multi-key sorting, resizing, reordering, the
//! right-click column menu) and the cells of each row.
//!
//! - Click a header to sort by it alone (again to flip). Shift+click adds it as the next sort key
//!   (up to three); small 1/2/3 marks show the order once there is more than one.
//! - Columns run left to right from Name, each with its own width (saved app-wide). A column's
//!   divider is on its right edge: drag it to size that column, double-click it to fit the
//!   content on screen. Past the last column the list is blank; wider than the pane, it scrolls
//!   sideways and the header moves with it.
//! - Drag a header onto another to move it; the order is saved in settings, app-wide like widths.
//!   Name stays first.
//! - Right-click the header to switch columns on and off (the same settings as the Settings page).
//! - Link target is read in the background (`Fs::read_link`, never on the UI thread) and cached
//!   per listing.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use arke_core::recent::Recent;
use arke_core::{Entry, Gen, SearchColumn};
use gpui::{
    AnyElement, ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent, Pixels,
    SharedString, Window, div, prelude::*, px, svg,
};

use super::checks::CheckList as _;
use super::header::{ColumnList, Divider, Measure, Resizing, SortedBy, label_cell};
use super::marquee::lines_on_screen;
use super::view::cells::{date_cell, size_cell};
use super::{AppEvent, Explorer, ViewMode, layout, spawn_thread};
use crate::assets::Icon;
use crate::prefs::Col;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// What the Link target column knows about one link.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LinkState {
    Reading,
    Known(SharedString),
    Unreadable,
}

/// Link targets of the folder shown, read in the background once per listing version.
#[derive(Default)]
struct LinkTargets {
    /// Listing generation the targets belong to; a new folder or refresh starts over.
    generation: Option<Gen>,
    /// Listing generation and version, and Details tree revision, last scanned for links.
    seen: Option<(Gen, u64, u64)>,
    targets: HashMap<Arc<str>, LinkState>,
}

/// The Details view's own state: the column divider being dragged, widths not saved yet, and
/// where the folder's links point. Only this module changes it; the layout asks whether a drag
/// holds Name's width.
pub(super) struct DetailsView {
    /// The column divider being dragged.
    resizing: Resizing,
    /// Where the symlinks and junctions in this folder point (Link target column).
    link_targets: LinkTargets,
    /// Dates as their columns show them (see [`DateTexts`]); drawing reads them through `&self`.
    dates: RefCell<DateTexts>,
}

impl DetailsView {
    pub(super) fn new() -> Self {
        Self {
            resizing: Resizing::default(),
            link_targets: LinkTargets::default(),
            dates: RefCell::default(),
        }
    }

    /// A divider is being dragged and has moved: Name keeps its width until the release.
    pub(super) const fn holds_name(&self) -> bool {
        self.resizing.moved()
    }

    /// A column divider is being dragged.
    #[cfg(test)]
    pub(super) const fn dragging(&self) -> bool {
        self.resizing.dragging()
    }
}

/// Header being dragged to a new place.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DraggedHeader(Col);

/// The header label following the cursor while it is dragged.
struct HeaderGhost(SharedString);

impl Render for HeaderGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        theme::lifted(div())
            .px(theme::s_8())
            .py(theme::s_4())
            .rounded(theme::r_8())
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .child(self.0.clone())
    }
}

impl Explorer {
    /// Whether `col` is switched on here: in the folder's own columns (#1020), or app-wide. A zip
    /// always has its own two.
    pub(super) fn col_shown(&self, col: Col) -> bool {
        if Col::OF_ZIP.contains(&col) {
            return self.zip_columns();
        }
        self.folder_columns()
            .map_or_else(|| col.shown(), |own| own.shown(col))
    }

    /// `col`'s width here: the folder's own (#732), or the app-wide one.
    pub(super) fn col_width(&self, col: Col) -> Pixels {
        self.folder_columns()
            .map_or_else(|| crate::prefs::width(col), |own| own.width(col))
    }

    /// The width the user gave `col` here (`None`: its default).
    pub(super) fn col_user_width(&self, col: Col) -> Option<Pixels> {
        self.folder_columns()
            .map_or_else(|| crate::prefs::user_width(col), |own| own.user_width(col))
    }

    /// The Details columns after Name here, left to right (shown or not).
    pub(super) fn col_order(&self) -> [Col; Col::MOVABLE.len()] {
        self.folder_columns()
            .map_or_else(crate::prefs::order, crate::prefs::FolderColumns::order)
    }

    /// The Details columns after Name that are switched on, left to right: in the order they were
    /// put in, but for Type where it gives way ([`Self::type_gives_way`]), which comes last there.
    pub(super) fn detail_columns(&self) -> impl Iterator<Item = Col> + use<> {
        let shown = Col::ALL.map(|col| self.col_shown(col));
        let last = self.measured.type_last.then_some(Col::Type);
        self.col_order()
            .into_iter()
            .chain(Col::OF_ZIP)
            .filter(move |&col| Some(col) != last)
            .chain(last)
            .filter(move |&col| shown[col as usize])
    }

    /// Whether Type goes behind the other columns, a scroll to the right away (#3010). A split
    /// pane is half as wide: where the columns don't leave Name its minimum, Name, the date and
    /// the size are what is seen first. Asked before each render, not while a column is resized,
    /// which would move it from under the pointer.
    pub(super) fn type_gives_way(&self) -> bool {
        self.pane.split && self.col_shown(Col::Type) && {
            let others = self
                .col_order()
                .into_iter()
                .chain(Col::OF_ZIP)
                .filter(|&col| self.col_shown(col))
                .fold(px(0.), |sum, col| {
                    sum + layout::col_gap() + self.col_width(col)
                });
            let pad = layout::row_pad_l() + layout::row_pad_r();
            self.measured.pane_width - layout::list_chrome() < pad + layout::name_min() + others
        }
    }

    /// The columns after Name the list shows, left to right: the folder's in Details, those of
    /// the search results, none in the views that show names alone.
    pub(super) fn shown_columns(&self) -> Vec<Col> {
        if self.search.mode {
            vec![Col::Location, Col::Modified, Col::Size]
        } else if self.view_mode == ViewMode::Details {
            self.detail_columns().collect()
        } else {
            Vec::new()
        }
    }

    /// The fixed-width columns of the Details view or search results in this pane (`None` in the
    /// grid and the column view, whose rows span the list). `held_name` keeps an automatic Name
    /// width as it is (see `before_render`).
    pub(super) fn compute_columns(&self, held_name: Option<Pixels>) -> Option<layout::Columns> {
        let others: Vec<Pixels> = if self.search.mode && !self.search_grid_active() {
            vec![
                crate::prefs::width(Col::Location),
                crate::prefs::modified_width(),
                crate::prefs::size_width(),
            ]
        } else if !self.search.mode && self.view_mode == ViewMode::Details {
            self.detail_columns()
                .map(|col| self.col_width(col))
                .collect()
        } else {
            return None;
        };
        let room = self.measured.pane_width - layout::list_chrome();
        let name = self.col_user_width(Col::Name).or(held_name).or_else(|| {
            // Type behind the others takes nothing from Name: the pane is filled without it.
            let details = !self.search.mode && self.measured.type_last;
            let (_, seen) = others.split_last().filter(|_| details)?;
            Some(layout::columns(room, None, seen).name)
        });
        Some(layout::columns(room, name, &others))
    }

    /// Width of `col` as laid out now (Name's follows the pane until the user sizes it).
    pub(super) fn column_width(&self, col: Col) -> Pixels {
        match (col, self.measured.cols) {
            (Col::Name, Some(cols)) => cols.name,
            _ => self.col_width(col),
        }
    }

    /// Whether the list can still scroll sideways toward its start (`toward_start`) or its end:
    /// Details columns wider than the pane scroll that way, the List view's columns and the column
    /// view's levels. A touchpad's sideways swipe scrolls such a list until its end, then goes
    /// back or forward.
    pub(crate) fn can_scroll_sideways(&self, toward_start: bool) -> bool {
        let Some(handle) = self.sideways_scroll() else {
            return false;
        };
        let (at, max) = (handle.offset().x, handle.max_offset().x);
        if toward_start {
            at < px(-0.5)
        } else {
            -at < max - px(0.5)
        }
    }

    /// What scrolls sideways in this view, if anything can.
    fn sideways_scroll(&self) -> Option<gpui::ScrollHandle> {
        if let Some(strip) = self.strip_scroll() {
            Some(strip.clone())
        } else if self.measured.cols.is_some() || self.flow_active() {
            Some(self.header_list())
        } else {
            None
        }
    }

    /// Whether a finger moving along `axis` scrolls the list: what is in it is longer that way
    /// than the pane, wherever it is scrolled to.
    pub(super) fn finger_scrolls(&self, axis: gpui::Axis) -> bool {
        match axis {
            gpui::Axis::Horizontal => self
                .sideways_scroll()
                .is_some_and(|handle| handle.max_offset().x > px(0.5)),
            gpui::Axis::Vertical => self.header_list().max_offset().y > px(0.5),
        }
    }

    /// The scroll handle of the list under the header (search results or the folder's list).
    fn header_list(&self) -> gpui::ScrollHandle {
        let handle = if self.search.mode {
            &self.search.scroll
        } else {
            &self.scroll
        };
        handle.0.borrow().base_handle.clone()
    }

    // ───────────────────────── Header ─────────────────────────

    #[expect(
        clippy::too_many_lines,
        reason = "one header row: every column's label, sort arrow and resize handle"
    )]
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // The columns, laid out like the rows below (same padding and gaps). What's right of them
        // is blank, like the list.
        let row = div()
            .flex()
            .flex_none()
            .h_full()
            .items_center()
            .pl(layout::row_pad_l())
            .pr(layout::row_pad_r())
            .gap(layout::col_gap())
            // Thin line between header and list to give the columns structure. It belongs to the
            // row, so it scrolls with the columns like the rows' own washes do; the minimum width
            // keeps it running to the pane's right edge while everything fits.
            .border_b_1()
            .border_color(theme::line())
            .min_w(self.measured.pane_width);
        let row = if self.search.mode {
            let location = if self.shows_shelf() {
                t!("recycle.col_from")
            } else {
                t!("col.location")
            };
            // Search results start in relevance order; a click on a header sorts them.
            row.child(
                self.name_header(
                    self.search_header_cell(SearchColumn::Name, t!("col.name").into_owned(), cx)
                        .flex_1()
                        .min_w_0()
                        .into_any_element(),
                    cx,
                ),
            )
            .child(
                self.resizable(
                    self.search_header_cell(SearchColumn::Location, location.into_owned(), cx)
                        .w(crate::prefs::width(Col::Location))
                        .flex_none(),
                    Col::Location,
                    cx,
                ),
            )
            .child(
                self.resizable(
                    self.search_header_cell(
                        SearchColumn::Modified,
                        t!("col.modified").into_owned(),
                        cx,
                    )
                    .w(crate::prefs::modified_width())
                    .flex_none(),
                    Col::Modified,
                    cx,
                ),
            )
            .child(
                self.resizable(
                    self.search_header_cell(SearchColumn::Size, t!("col.size").into_owned(), cx)
                        .w(crate::prefs::size_width())
                        .flex_none()
                        .justify_end(),
                    Col::Size,
                    cx,
                ),
            )
        } else {
            let name = self.header_cell(Col::Name, cx);
            let cells: Vec<AnyElement> = self
                .detail_columns()
                .map(|col| self.header_cell(col, cx))
                .collect();
            row.child(self.name_header(name, cx)).children(cells)
        };
        let header = div()
            .id("details-header")
            .debug_selector(|| "details-header-box".to_owned())
            .flex()
            .flex_none()
            .h(theme::h_header())
            // Clipped where the rows are, at the list's left edge and 8 px short of its right one,
            // so the columns slide into the inset together with the rows; they start at the
            // inset when not scrolled.
            .pl(theme::list_inset())
            .mr(theme::s_8())
            .overflow_hidden()
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            // Moved with the list when it scrolls sideways (see `SideScroll`).
            .child(SideScroll {
                child: row.into_any_element(),
                handle: self.header_list(),
                seen: Rc::clone(&self.measured.header_x),
                content: None,
            })
            // Right-click anywhere on the header, the blank part too: which columns to show.
            .when(!self.search.mode, |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_header_menu(e.position, window, cx);
                        window.prevent_default();
                    }),
                )
            })
            .into_any_element();
        // The offset is clamped before anything reads it (see `SideScroll`).
        SideScroll {
            child: header,
            handle: self.header_list(),
            seen: Rc::default(),
            content: self
                .measured
                .cols
                .map(|c| c.row + theme::list_inset() + layout::list_gutter()),
        }
        .into_any_element()
    }

    /// The Name column's header: the select-all checkbox, room for the icon (and the tree's
    /// chevron), then `label`, with the column's divider on its right edge.
    fn name_header(&self, label: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        self.resizable(
            div()
                .w(self.column_width(Col::Name))
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .gap(layout::col_gap())
                .when(self.display.show_checkboxes, |d| {
                    d.child(self.header_checkbox(cx))
                })
                .child(div().w(self.name_lead_width()).flex_none())
                .child(label),
            Col::Name,
            cx,
        )
        .into_any_element()
    }

    /// A header of the search results: the label, and the sort arrow when the results are ordered
    /// by it. Clicking sorts (see `click_search_header`). The caller sets the width.
    fn search_header_cell(
        &self,
        column: SearchColumn,
        label: String,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let active = self.search.sort.filter(|s| s.column == column);
        label_cell(
            ("search-header", column as usize),
            || format!("search-header-{}", column.key()),
            label.into(),
            active.map(|s| SortedBy::alone(s.ascending)),
            true,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.click_search_header(column, cx);
        }))
    }

    fn header_cell(&self, col: Col, cx: &mut Context<Self>) -> AnyElement {
        // Not a place to sort by where the folder can't be (a server has no created time).
        let sort_column = col.sort_column().filter(|c| self.sort_offered(*c));
        let key = sort_column.and_then(|c| self.sort.key_of(c));
        let sorted = key.map(|(place, ascending)| SortedBy {
            ascending,
            place,
            several: self.sort.key_count() > 1,
        });
        let label: SharedString = col.label().into_owned().into();
        let order = self.col_order();
        // Type behind the others for lack of room isn't where it was put: moving it, or another
        // column beside it, would save a place that isn't the one seen.
        let out_of_place = col == Col::Type && self.measured.type_last;
        let cell = label_cell(
            ("details-header", col as usize),
            || format!("details-header-{}", col.key()),
            label.clone(),
            sorted,
            sort_column.is_some(),
        )
        .when_some(sort_column, |d, column| {
            d.tooltip_below(t!("col.sort_hint").into_owned())
                .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                    let sort = if e.modifiers().shift {
                        this.sort.shift_toggled(column)
                    } else {
                        this.sort.toggled(column)
                    };
                    this.set_sort(sort, cx);
                }))
        })
        // Reordering: drag any header but Name, and those of a zip, onto another.
        .when(col.movable() && !out_of_place, |d| {
            d.on_drag(DraggedHeader(col), move |_, _, _, cx| {
                cx.new(|_| HeaderGhost(label.clone()))
            })
        })
        .when(!out_of_place, |d| {
            d.drag_over::<DraggedHeader>(move |style, dragged, _, _| {
                // A line where the column will land: before this one when moving left, after it
                // when moving right.
                match drop_side(dragged.0, col, &order) {
                    Some(true) => style.border_r_2().border_color(theme::signal()),
                    Some(false) => style.border_l_2().border_color(theme::signal()),
                    None => style,
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedHeader, _, cx| {
                this.move_column(dragged.0, col, cx);
            }))
        });
        if col == Col::Name {
            // The label part of the Name header (see `name_header`).
            return cell.flex_1().min_w_0().into_any_element();
        }
        let cell = cell
            .w(self.col_width(col))
            .flex_none()
            .when(col.at_right(), gpui::Styled::justify_end);
        self.resizable(cell, col, cx).into_any_element()
    }

    /// A header was dropped on `target`: move `moved` there and save the order, for the folder
    /// shown while it remembers its view (#1020), otherwise app-wide.
    fn move_column(&mut self, moved: Col, target: Col, cx: &mut Context<Self>) {
        let current = self.col_order();
        let order = crate::prefs::reordered(current, moved, target);
        if order == current {
            return;
        }
        log::info!("column order: {order:?}");
        if let Some(columns) = self.own_columns_mut() {
            columns.set_order(order);
            self.remember_columns(cx);
            cx.notify();
            return;
        }
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.column_order = crate::prefs::order_keys(&order), cx);
        });
    }

    /// What comes before the name text in the Name column: the checkbox, the tree's indent and
    /// chevron at `depth`, and the icon, each with its gap.
    pub(super) fn name_lead(&self, depth: Option<u16>) -> Pixels {
        let mut w = theme::icon() + layout::col_gap();
        if self.display.show_checkboxes {
            w += theme::icon() + layout::col_gap();
        }
        if let Some(depth) = depth {
            w += theme::tree_indent() * f32::from(depth) + theme::tree_chevron() + theme::s_4();
        }
        w
    }

    /// A date as its column shows it (full date-times, or short forms like "Today 07:49"),
    /// formatted once a minute at most (see [`DateTexts`]).
    pub(super) fn date_text(&self, time: Option<SystemTime>, full: bool) -> SharedString {
        let Some(time) = time else {
            return SharedString::default();
        };
        self.details
            .dates
            .borrow_mut()
            .text(time, full, self.services.shell.as_ref())
    }

    /// Widths of `col`'s cells in the Details rows on screen, measured with `text_w`.
    fn detail_cell_widths(&self, col: Col, text_w: Measure<'_>) -> Option<Vec<Pixels>> {
        let view = self.view()?;
        let tree = self.tree_active();
        let mut widths = Vec::new();
        for row in self.rows_on_screen(&self.scroll) {
            let Some(ix) = self.item_at_row(row) else {
                continue;
            };
            let Some(entry) = view.get(ix) else {
                break;
            };
            widths.push(if col == Col::Name {
                let depth = tree.then(|| self.tree_row(ix).depth);
                // Room for a compare badge ("Only here", "Newer"…) after the name.
                let badge = self.compare_mark(&entry.name).map_or(px(0.), |_| {
                    theme::s_12() + crate::theme::width_for_text(64.)
                });
                self.name_lead(depth) + self.cell_text_width(col, entry, text_w) + badge
            } else {
                self.cell_text_width(col, entry, text_w)
            });
        }
        Some(widths)
    }

    /// Width of the text `entry`'s Details cell in `col` shows, measured with `text_w` in the
    /// cell's font size (the Name column's text alone, without what comes before it).
    pub(super) fn cell_text_width(
        &self,
        col: Col,
        entry: &Entry,
        text_w: &dyn Fn(&str, Pixels) -> Pixels,
    ) -> Pixels {
        match col {
            Col::Name => text_w(&self.shown_name_of(entry), theme::fs_14()),
            Col::Modified | Col::Created => {
                let time = if col == Col::Modified {
                    entry.modified
                } else {
                    entry.created
                };
                text_w(
                    &self.date_text(time, crate::prefs::full_dates()),
                    theme::fs_12(),
                )
            }
            Col::Size => {
                let text = super::view::cells::size_text(entry, self.folder_size(&entry.name)).0;
                text_w(&text, theme::fs_12())
            }
            Col::Type => text_w(&arke_core::format::type_label(entry), theme::fs_12()),
            // Permissions are always nine letters, in the monospace font: the column's own width.
            Col::Attributes if entry.mode != 0 => theme::col_permissions(),
            Col::Attributes => text_w(entry.attributes_shown(), theme::fs_12()),
            Col::LinkTarget => match self.details.link_targets.targets.get(&entry.name) {
                Some(LinkState::Known(target)) => text_w(target, theme::fs_12()),
                _ => px(0.),
            },
            // Only search results have it.
            Col::Location => px(0.),
            _ => text_w(&self.cell_text(col, entry), theme::fs_12()),
        }
    }

    /// What `entry`'s cell in `col` shows, for the columns that are a text and nothing more.
    pub(super) fn cell_text(&self, col: Col, entry: &Entry) -> SharedString {
        match col {
            Col::Extension => shown_extension(entry),
            Col::Dimensions => self.dimensions_text(entry),
            Col::Length => self.length_text(entry),
            Col::Bitrate => self.bitrate_text(entry),
            Col::Packed => self.packed_text(entry).into(),
            Col::Ratio => self.ratio_text(entry).into(),
            // Those have code of their own where they are drawn, measured and read out.
            Col::Name
            | Col::Modified
            | Col::Created
            | Col::Type
            | Col::Size
            | Col::Attributes
            | Col::LinkTarget
            | Col::Location => SharedString::default(),
        }
    }

    /// Widths of `col`'s cells in the search results on screen, measured with `text_w`.
    fn search_cell_widths(&self, col: Col, text_w: Measure<'_>) -> Option<Vec<Pixels>> {
        let results = self.search.results.as_ref()?;
        let mut widths = Vec::new();
        let base = self.search_in_name().map(std::path::PathBuf::from);
        // "Similar results" is a row of its own (`explorer/similar.rs`), not a hit.
        let similar = self.similar_row().map(|(at, _)| at);
        for row in self.rows_on_screen(&self.search.scroll) {
            let Some(ix) = super::similar::hit_at_row(row, similar) else {
                continue;
            };
            let Some(hit) = results.hits.get(ix) else {
                break;
            };
            let entry = &hit.entry;
            widths.push(match col {
                Col::Name => self.name_lead(None) + self.cell_text_width(col, entry, text_w),
                Col::Modified => text_w(&self.date_text(entry.modified, true), theme::fs_12()),
                Col::Location => text_w(
                    &super::view::cells::hit_location(base.as_deref(), hit),
                    theme::fs_12(),
                ),
                Col::Size => text_w(
                    &super::view::cells::size_text(entry, self.hit_size(hit)).0,
                    theme::fs_12(),
                ),
                _ => px(0.),
            });
        }
        Some(widths)
    }

    /// Indexes of the list rows (group headers included) that are on screen in the list
    /// scrolled by `handle`.
    pub(super) fn rows_on_screen(
        &self,
        handle: &gpui::UniformListScrollHandle,
    ) -> std::ops::Range<usize> {
        let height = self.list_bounds.get().size.height;
        lines_on_screen(handle, height, self.laid_out_row_height())
    }

    // ───────────────────────── Cells ─────────────────────────

    /// A Details row's cells after Name, in the header's order.
    pub(super) fn detail_cells(&self, entry: &Entry) -> Vec<AnyElement> {
        self.detail_columns()
            .map(|col| {
                let width = self.col_width(col);
                match col {
                    Col::Modified | Col::Created => {
                        let time = if col == Col::Modified {
                            entry.modified
                        } else {
                            entry.created
                        };
                        let text = self.date_text(time, crate::prefs::full_dates());
                        date_cell(text, width).into_any_element()
                    }
                    Col::Size => {
                        size_cell(entry, self.folder_size(&entry.name), width).into_any_element()
                    }
                    Col::Type => text_cell(col, width, arke_core::format::type_label(entry)),
                    // In the UI font a dash is narrow, and `rw-------` reads as a short smudge.
                    Col::Attributes if entry.mode != 0 => {
                        text_div(col, width, entry.attributes_shown())
                            .font_family(theme::mono_font())
                            .into_any_element()
                    }
                    Col::Attributes => text_cell(col, width, entry.attributes_shown()),
                    Col::LinkTarget => self.link_target_cell(entry, width),
                    // Never listed after Name (Location only exists in search results).
                    Col::Name | Col::Location => div().into_any_element(),
                    _ => text_cell(col, width, self.cell_text(col, entry)),
                }
            })
            .collect()
    }

    fn link_target_cell(&self, entry: &Entry, width: Pixels) -> AnyElement {
        let state = entry
            .is_link()
            .then(|| self.details.link_targets.targets.get(&entry.name))
            .flatten();
        match state {
            Some(LinkState::Known(target)) => text_cell(Col::LinkTarget, width, target.clone()),
            Some(LinkState::Reading) => div()
                .w(width)
                .flex_none()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child("…")
                .into_any_element(),
            Some(LinkState::Unreadable) | None => text_cell(Col::LinkTarget, width, ""),
        }
    }

    // ───────────────────────── Link targets ─────────────────────────

    /// Before each render: with the Link target column on, read the targets of links in a new or
    /// changed listing on a background thread.
    pub(super) fn sync_link_targets(&mut self) {
        if !self.col_shown(Col::LinkTarget)
            || self.view_mode != ViewMode::Details
            || self.search.mode
        {
            return;
        }
        let Some(model) = &self.model else { return };
        let seen = (model.generation, model.version, self.tree_revision());
        if self.details.link_targets.seen == Some(seen) {
            return;
        }
        let links = &mut self.details.link_targets;
        links.seen = Some(seen);
        if links.generation != Some(model.generation) {
            links.generation = Some(model.generation);
            links.targets.clear();
        }
        // The Details tree's nested rows too (named by relative path, so `dir.join` still works).
        let entries = self
            .tree_view()
            .unwrap_or_else(|| Arc::clone(&model.entries));
        let links = &mut self.details.link_targets;
        let missing: Vec<Arc<str>> = entries
            .iter()
            .filter(|e| e.is_link() && !links.targets.contains_key(&e.name))
            .map(|e| Arc::clone(&e.name))
            .collect();
        if missing.is_empty() {
            return;
        }
        for name in &missing {
            links.targets.insert(Arc::clone(name), LinkState::Reading);
        }
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        let dir = model.path.clone();
        let generation = model.generation;
        spawn_thread("link-targets", move || {
            let found = missing
                .into_iter()
                .map(|name| {
                    let target = fs.read_link(&dir.join(&*name)).ok();
                    (name, target)
                })
                .collect();
            let _ = tx.send(AppEvent::LinkTargets { generation, found });
        });
    }

    pub(super) fn handle_link_targets(
        &mut self,
        generation: Gen,
        found: Vec<(Arc<str>, Option<PathBuf>)>,
        cx: &mut Context<Self>,
    ) {
        if self.details.link_targets.generation != Some(generation) {
            return;
        }
        for (name, target) in found {
            let state = target.map_or(LinkState::Unreadable, |t| {
                LinkState::Known(t.display().to_string().into())
            });
            self.details.link_targets.targets.insert(name, state);
        }
        cx.notify();
    }

    /// The Link target column's text for `entry`, which a screen reader reads with its row as it
    /// reads the other columns: the target once read.
    pub(super) fn link_target_text(&self, entry: &Entry) -> Option<SharedString> {
        match self.details.link_targets.targets.get(&entry.name) {
            Some(LinkState::Known(target)) if entry.is_link() => Some(target.clone()),
            _ => None,
        }
    }

    /// Tests: each header column's left edge and width, in window coordinates.
    #[cfg(test)]
    pub(crate) fn header_columns_for_test(&self) -> Vec<(Col, Pixels, Pixels)> {
        self.header_cells()
    }

    /// The column of the Details header under window x `x`, the gap after it included; `None`
    /// past the last one (#1398: what "Size column to fit" sizes).
    pub(crate) fn header_column_at(&self, x: Pixels) -> Option<Col> {
        self.header_cells()
            .into_iter()
            .find(|&(_, left, width)| x >= left && x < left + width + layout::col_gap())
            .map(|(col, ..)| col)
    }

    /// Each header column with its left edge (window x, scrolled sideways as drawn) and width.
    fn header_cells(&self) -> Vec<(Col, Pixels, Pixels)> {
        let mut left = self.list_bounds.get().left()
            + theme::list_inset()
            + layout::row_pad_l()
            + self.measured.header_x.get().unwrap_or_default();
        std::iter::once(Col::Name)
            .chain(self.detail_columns())
            .map(|col| {
                let width = self.column_width(col);
                let at = left;
                left += width + layout::col_gap();
                (col, at, width)
            })
            .collect()
    }

    /// Tests: the Details row's width (`None` where rows span the list).
    #[cfg(test)]
    pub(crate) fn row_width_for_test(&self) -> Option<Pixels> {
        self.measured.cols.map(|c| c.row)
    }
}

/// Which edge of `target` the drop line goes on for `moved` in the columns' `order`: `Some(true)`
/// right, `Some(false)` left, `None` when dropping it on itself.
fn drop_side(moved: Col, target: Col, order: &[Col]) -> Option<bool> {
    if moved == target {
        return None;
    }
    if target == Col::Name {
        return Some(true);
    }
    let at = |c: Col| order.iter().position(|o| *o == c);
    // Not beside a column that isn't in the order: a zip's own stay last.
    Some(at(moved)? < at(target)?)
}

/// Date texts as the date columns show them, kept for the minute they were made in. Drawing a
/// frame used to format every date on screen again: a few Win32 time conversions per cell (one
/// of them for the current time) and a translation.
pub(super) struct DateTexts {
    /// The minute (UTC, since 1970) and the language the texts were made in. A short form
    /// ("Today 07:49") changes when the local day does, and local midnight always falls on a
    /// minute boundary (time zone offsets are whole minutes), so it can't change within one.
    made: Option<(u64, String)>,
    /// By time, and whether it is the full form.
    texts: Recent<(SystemTime, bool), SharedString>,
}

impl Default for DateTexts {
    /// Keeps many screens of texts: scrolling through a big folder goes past more in a minute.
    fn default() -> Self {
        Self {
            made: None,
            texts: Recent::new(2048),
        }
    }
}

impl DateTexts {
    pub(super) fn text(
        &mut self,
        time: SystemTime,
        full: bool,
        shell: &dyn crate::shell::Shell,
    ) -> SharedString {
        let minute = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() / 60);
        let fresh = {
            let locale = rust_i18n::locale();
            self.made
                .as_ref()
                .is_some_and(|(m, l)| *m == minute && **l == *locale)
        };
        if !fresh {
            self.texts.clear();
            self.made = Some((minute, rust_i18n::locale().to_string()));
        }
        if let Some(text) = self.texts.get(&(time, full)) {
            return text.clone();
        }
        let text = SharedString::from(if full {
            shell.format_time(time)
        } else {
            shell.format_time_short(time)
        });
        self.texts.insert((time, full), text.clone());
        text
    }
}

/// Small muted text in a column `width` wide.
fn text_cell(col: Col, width: Pixels, text: impl Into<SharedString>) -> AnyElement {
    text_div(col, width, text).into_any_element()
}

/// [`text_cell`] before it is drawn, for a cell styled further.
fn text_div(col: Col, width: Pixels, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .debug_selector(move || format!("cell-{}", col.key()))
        .w(width)
        .flex_none()
        .truncate()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .when(col.at_right(), gpui::Styled::text_right)
        .child(text.into())
}

/// Width of `text` drawn in the UI font at `size` and `weight`.
pub(crate) fn text_width(
    window: &Window,
    text: &str,
    size: Pixels,
    weight: gpui::FontWeight,
) -> Pixels {
    if text.is_empty() {
        return px(0.);
    }
    let run = gpui::TextRun {
        len: text.len(),
        font: theme::ui_font_at(weight),
        color: gpui::Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(SharedString::from(text.to_owned()), size, &[run], None)
        .width
}

/// The extension as written in the name, with its dot (".JPG"); empty for folders and names
/// without one.
fn shown_extension(entry: &Entry) -> SharedString {
    if entry.extension().is_empty() {
        return SharedString::default();
    }
    entry
        .name
        .rfind('.')
        .map_or_default(|dot| SharedString::from(entry.name[dot..].to_owned()))
}

/// The columns of the Details view and of the search results.
impl ColumnList for Explorer {
    const DIVIDER: Divider = Divider::Right;

    fn resizing(&self) -> &Resizing {
        &self.details.resizing
    }

    fn resizing_mut(&mut self) -> &mut Resizing {
        &mut self.details.resizing
    }

    fn column_label(&self, col: Col) -> Cow<'static, str> {
        col.label()
    }

    fn sized_columns(&self, _: &Window) -> Option<Vec<Col>> {
        let header = self.search.mode || self.view_mode == ViewMode::Details;
        (header && self.failed.is_none()).then(|| {
            std::iter::once(Col::Name)
                .chain(self.shown_columns())
                .collect()
        })
    }

    fn drawn_width(&self, col: Col, _: &Window) -> Pixels {
        self.column_width(col)
    }

    /// The folder's own column while it remembers its view (#732), otherwise the app-wide one
    /// every window draws.
    fn give_width(&mut self, col: Col, width: Option<Pixels>, cx: &mut Context<Self>) {
        if let Some(columns) = self.own_columns_mut() {
            columns.set_width(col, width);
            cx.notify();
        } else {
            crate::prefs::set_width(col, width, cx);
        }
    }

    /// For the folder shown while it remembers its view, or to settings (shared by all windows).
    fn save_widths(&mut self, cx: &mut Context<Self>) {
        // The folder has columns of its own only while it remembers its view (`give_width`).
        if self.folder_columns().is_some() {
            log::info!("column widths for the folder shown");
            self.remember_columns(cx);
            return;
        }
        log::info!(
            "column widths: {:?}",
            Col::ALL.map(crate::prefs::stored_width)
        );
        crate::prefs::save_widths(cx);
    }

    fn cell_widths(&self, col: Col, measure: Measure<'_>) -> Option<Vec<Pixels>> {
        if self.search.mode {
            self.search_cell_widths(col, measure)
        } else {
            self.detail_cell_widths(col, measure)
        }
    }

    fn before_label(&self, col: Col) -> Pixels {
        if col == Col::Name {
            self.name_lead(self.tree_active().then_some(0))
        } else {
            px(0.)
        }
    }

    fn divider_pressed(&mut self, cx: &mut Context<Self>) {
        self.activate_on_press(cx);
    }
}

/// The shortcut arrow where Arke draws it (symlinks, junctions, and a shortcut that shows its
/// target's thumbnail), over the icon's bottom-left corner, `icon` being the icon's size. It looks
/// like the shell's overlay, which the icons of `.lnk` files have in them: the same shape, colors,
/// corner and size, so the two don't differ side by side.
pub(crate) fn with_link_badge(visual: AnyElement, icon: Pixels) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .child(visual)
        .child(link_arrow(icon))
        .into_any_element()
}

/// [`with_link_badge`]'s arrow, in the bottom-left corner of what it is put in.
pub(super) fn link_arrow(icon: Pixels) -> gpui::Div {
    let overlay = arke_core::thumbs::link_overlay_side(f32::from(icon));
    // Two fifths, as Windows' arrow has of its overlay, and the blank edge of these drawings.
    let size = px(overlay * 0.41 * 16. / 14.).max(crate::theme::scaled_px(9.));
    let layer = |path: Icon, color: gpui::Rgba| {
        svg()
            .absolute()
            .top_0()
            .left_0()
            .size(size)
            .path(path.path())
            .text_color(color)
    };
    div()
        .absolute()
        // Out by the drawings' blank edge: the plate sits in the corner, as the overlay's does.
        .left(-(size / 16.))
        .bottom(-(size / 16.))
        .size(size)
        .child(layer(Icon::LinkBadgeFill, theme::link_plate()))
        .child(layer(Icon::LinkBadgeFrame, theme::link_edge()))
        .child(layer(Icon::LinkBadgeArrow, theme::link_arrow()))
}

/// Sideways scrolling of the Details header, in two parts that share the list's `ScrollHandle`.
///
/// With `content` set it wraps the whole header and, before anything is laid out under it,
/// clamps the handle's offset to the range the list will have this frame: `content` (the row plus
/// the inset before it and the blank strip after it) less the header's own width, which is the
/// list's width less its right padding. Without `content` it wraps the row and moves it by the handle's
/// offset, which is therefore already the one the list will use: header and rows can never differ,
/// whatever a wheel overshot or however the columns and the pane just changed, and the element
/// tree keeps its order (the header stays before the rows for screen readers and focus).
struct SideScroll {
    child: AnyElement,
    handle: gpui::ScrollHandle,
    /// Receives the offset the row was drawn at (tests read it).
    seen: Rc<std::cell::Cell<Option<Pixels>>>,
    content: Option<Pixels>,
}

impl gpui::Element for SideScroll {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if let Some(content) = self.content {
            // Rounded like GPUI rounds a scroll range, so both clamp to the same value.
            let range = ((content - bounds.size.width).max(px(0.)) * 100.).round() / 100.;
            let at = self.handle.offset();
            if at.x < -range || at.x > px(0.) {
                self.handle
                    .set_offset(gpui::point(at.x.clamp(-range, px(0.)), at.y));
            }
            self.child.prepaint(window, cx);
            return;
        }
        let x = self.handle.offset().x.min(px(0.));
        self.seen.set(Some(x));
        window.with_element_offset(gpui::point(x, px(0.)), |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.child.paint(window, cx);
    }
}
