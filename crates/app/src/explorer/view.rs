// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Rendering for `Explorer`.
//!
//! - **Top bar** is drawn on the frame (transparent): back/forward/up, path, filter box, drag area,
//!   window buttons.
//! - **Paper** (`surface` + `elev_2`): context bar, column headers, list; toasts sit in the paper's
//!   bottom-right.
//!
//! Only `theme` tokens are allowed (enforced by `tests::ui_code_uses_theme_tokens`).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use arke_core::SortColumn;
use gpui::{
    AnyElement, Context, MouseButton, MouseDownEvent, MouseUpEvent, NavigationDirection, Pixels,
    Window, div, prelude::*, px,
};

use super::drop_policy::Role;
use super::fold::RowLayout;
use super::layout;
use super::{ColumnList as _, DropPlace, HoverList as _, TakesDrops as _};
use super::{Explorer, ExplorerEvent, FocusOtherPane, GoBack, GoForward, ViewMode};
use crate::a11y::A11yExt as _;
use crate::theme::{self, UiFont as _};

pub(super) mod buttons;
pub(super) mod cells;
mod context_bar;
pub(super) mod decor;
mod flow;
pub(super) mod list;
mod name_text;
mod photo_scrubber;
mod photos;
pub(super) mod shells;
pub(super) mod tag_marks;
pub(super) mod toasts;

pub(crate) use photo_scrubber::ScrubberState;

// ───────────────────────── Shared components ─────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Normal,
    Danger,
}

/// Outlines the pane the search box is searching, while it's typed in. Drawn over the paper; it
/// takes no clicks.
/// Split view: the active pane's thin accent edge, drawn over the paper's border (a shadow would
/// show through the translucent paper and tint the whole pane).
fn active_outline() -> impl IntoElement {
    div()
        .debug_selector(|| "active-pane-outline".to_owned())
        .absolute()
        .inset_0()
        .rounded(theme::r_paper())
        .border_1()
        .border_color(theme::signal_line())
}

/// Split view: a faint wash of the accent over the active pane's paper, drawn under everything
/// on it (D779): the edge alone was easy to miss. Over the background image, if there is one.
/// It takes no clicks.
fn active_tint() -> impl IntoElement {
    div()
        .debug_selector(|| "active-pane-tint".to_owned())
        .absolute()
        .inset_0()
        .rounded(theme::r_paper())
        .bg(theme::active_paper_tint())
}

fn search_outline() -> impl IntoElement {
    div()
        .debug_selector(|| "search-target".to_owned())
        .absolute()
        .inset_0()
        .rounded(theme::r_paper())
        .border_2()
        .border_color(theme::signal_line())
}

/// What the last render worked out about the pane's size: the window, the paper, the pane row
/// and the list, whether the preview pane fits, and the Details columns. Set before each render
/// (`before_render`, the list and the grid as they are drawn); read by layout, drawing and
/// hit testing until the next.
pub(crate) struct Measured {
    /// Window size and scale factor (PDF pages render in device pixels).
    pub(super) screen: (gpui::Size<Pixels>, f32),
    /// The paper's box: [`Self::bar_width`] without a split tab's shared preview, which the
    /// rightmost pane's top bar spans but its paper doesn't.
    pub(super) paper_width: Pixels,
    /// Full pane width including the preview pane. The top bar and context bar span it, so it
    /// decides which buttons collapse.
    bar_width: Pixels,
    /// Whether and how wide the preview pane fits at this width.
    pub(super) fit: layout::Fit,
    /// The list's width; decides whether columns and the filter box collapse.
    pub(super) pane_width: Pixels,
    /// Details (or search results) column geometry; `None` in the grid and the column view.
    pub(super) cols: Option<layout::Columns>,
    /// Type is behind the other columns (`type_gives_way`).
    pub(super) type_last: bool,
    /// Sideways scroll the header was drawn at in this render (`None`: no header), to redraw it
    /// if the list clamps its own.
    pub(super) header_x: Rc<Cell<Option<Pixels>>>,
    /// Display scale, for thumbnail decode sizes.
    pub(super) ui_scale: f32,
    /// The grid's column count, from its width.
    pub(crate) grid_cols: usize,
    /// Space left of the grid's first column ([`list::grid_columns`], the same on the right,
    /// #854). Drawing, the marquee and tests all read this one value.
    pub(crate) grid_left: Pixels,
    /// Extra space between two of the grid's columns: what they leave over, spread between them.
    pub(crate) grid_gap: Pixels,
    /// How many items the list shown was given on its last render (rows, or the icon grid's rows
    /// or slots, plus the tail). Its laid-out height over it is the pitch it really draws at
    /// (`laid_out_item_height`, #1270, #1449).
    pub(crate) laid_items: usize,
}

impl Measured {
    pub(super) fn new() -> Self {
        Self {
            screen: (
                gpui::size(theme::scaled_px(1280.), theme::scaled_px(800.)),
                1.,
            ),
            paper_width: theme::scaled_px(1000.),
            bar_width: theme::scaled_px(1000.),
            fit: layout::Fit::default(),
            pane_width: theme::scaled_px(1000.),
            cols: None,
            type_last: false,
            header_x: Rc::default(),
            ui_scale: 1.,
            grid_cols: 1,
            grid_left: theme::s_8(),
            grid_gap: Pixels::ZERO,
            laid_items: 0,
        }
    }
}

/// Path slot, info and tools widths, the path bar's share, and the layout last logged for the
/// pane row.
type FoldLogged = (f32, f32, f32, f32, RowLayout);

/// What the pane row measured of itself on the last frame, for [`Explorer::row_layout`]: the
/// widths of its info, of its view tools and of what never folds, and the layout last logged.
/// Only this module reads or changes it.
pub(super) struct RowSlots {
    /// Width of the folder's or the selection's buttons. With the path bar's slot it is the room
    /// the path bar and the selection share (#388).
    info: super::path_bar::SlotWidth,
    /// Width of the view tools that fold ("⋯", Sort, the view switcher or button): part of the
    /// room the row shares out (#474).
    tools: super::path_bar::SlotWidth,
    /// Width of the folder's buttons, which never fold (paste, new folder, the comparison's
    /// chip, #474).
    rest: super::path_bar::SlotWidth,
    /// What the row's layout was last logged with (`arke::fold` at debug level, #528).
    logged: Cell<Option<FoldLogged>>,
    /// What the info and the tools were worked out to take in the frame the slots were last
    /// measured in (none when the row was squeezed): what the path bar's room is moved by.
    drawn: Cell<Option<f32>>,
}

impl RowSlots {
    pub(super) fn new() -> Self {
        Self {
            info: super::path_bar::SlotWidth::default(),
            tools: super::path_bar::SlotWidth::default(),
            rest: super::path_bar::SlotWidth::default(),
            logged: Cell::new(None),
            drawn: Cell::new(None),
        }
    }
}

/// List background and the preview pane: drops into the current folder (from the other pane or
/// from Explorer), as the drop policy says; not highlighted, the drag card names the folder.
fn accept_drops_into(
    d: gpui::Stateful<gpui::Div>,
    here: PathBuf,
    cx: &mut Context<Explorer>,
) -> gpui::Stateful<gpui::Div> {
    d.drop_target(
        DropPlace::folder(here, Role::ListBackground, Explorer::drop_tab(cx)).not_for_favorites(),
    )
}

impl Explorer {
    /// Floating layers over the list: path bar menus, context menu, Quick Look.
    fn render_floating(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        [
            self.render_path_overlays(window, cx),
            self.render_context_menu(cx),
            self.preview
                .update(cx, |p, cx| p.render_quick_look(window, cx)),
            self.render_confirm(window, cx),
            self.render_conflicts(window, cx),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

impl Explorer {
    /// Split view: a press in this side makes it the active one. Dividers stop their presses,
    /// so they call this themselves.
    pub(super) fn activate_on_press(&self, cx: &mut Context<Self>) {
        if self.pane.split && !self.pane.active {
            cx.emit(ExplorerEvent::Activated);
        }
    }

    /// Before each render: measure widths, collect background results, start background work as
    /// needed (preview, parent, folder sizes).
    fn before_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_frame(window, cx);
        self.follow_tag_drag(cx);
        // Before the columns are laid out: a zip has two of its own.
        self.sync_archive_facts();
        self.follow_localized(cx);
        // Windows' type names arrive after the first sort: order by what the column shows.
        if self.sort.uses(SortColumn::Type)
            && self.resort.type_names != Some(arke_core::format::type_names_version())
        {
            self.ensure_sorted(cx);
        }
        self.track_notice_exit(cx);
        self.track_progress_toasts(cx);
        self.sync_error_keys(window, cx);
        self.sync_failed_keys(window, cx);
        self.measured.screen = (window.viewport_size(), window.scale_factor());
        let window_w = window.viewport_size().width;
        // A split tab's shared preview takes its room first; the panes share the rest.
        self.measured.paper_width =
            (window_w - theme::sidebar_width() - self.pane.reserve) * self.pane.share;
        self.measured.bar_width = self.measured.paper_width
            + if self.pane.trailing {
                self.pane.reserve
            } else {
                px(0.)
            };
        self.measured.fit = self.compute_fit(self.measured.paper_width, window_w);
        self.measured.pane_width = self.measured.paper_width
            - if self.display.preview_pane && self.measured.fit.preview {
                self.measured.fit.preview_w
            } else {
                px(0.)
            };
        // While a column divider is dragged, Name keeps its width: fitting it to the other
        // columns live would move the dragged column's left edge, which the drag measures from.
        // It fits again on release.
        let held_name = self
            .details
            .holds_name()
            .then(|| self.measured.cols.map(|c| c.name))
            .flatten();
        if held_name.is_none() {
            self.measured.type_last = self.type_gives_way();
        }
        self.measured.cols = self.compute_columns(held_name);
        self.measured.header_x.set(None);
        self.poll_pending_create(cx);
        self.poll_pending_rename(window, cx);
        self.poll_bin_ask(window, cx);
        self.poll_too_big_ask(window, cx);
        self.poll_redirect_ask(window, cx);
        self.poll_admin_ask(window, cx);
        self.poll_taken_name(window, cx);
        self.poll_properties_ask(window, cx);
        self.poll_conflict_ask(window, cx);
        self.schedule_notice_dismiss(cx);
        self.sync_preview(cx);
        self.sync_video(window, cx);
        self.sync_levels(window);
        self.sync_link_targets();
        self.sync_reads(cx);
        self.sync_folder_sizes(cx);
        self.sync_status_total();
        self.sync_asked_sizes();
        self.count_selection(cx);
        self.sync_cloud_states(window, cx);
        self.sync_version_marks(cx);
        self.sync_program_marks(cx);
        self.sync_tags(window, cx);
        self.sync_menu_tags(window, cx);
    }
}

impl Render for Explorer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        crate::a11y::sync(window);
        #[cfg(test)]
        {
            self.renders += 1;
        }
        // What the lists below ask of the media cache this frame replaces what they asked before.
        let (window_id, view) = (window.window_handle().window_id(), cx.entity_id());
        self.media
            .update(cx, |m, cx| m.drawing(window_id, view, cx));
        self.before_render(window, cx);
        let searching = self.search_box_state(window, cx) == layout::SearchBox::Typing;
        div()
            .id("explorer")
            .key_context("Explorer")
            .size_full()
            .flex()
            .flex_col()
            .text_color(theme::text())
            .ui_font()
            .text_size(theme::fs_14())
            .map(|d| Self::root_actions(d, cx))
            // Split view: clicking a side makes it active. A press anywhere but on the
            // preview's text drops what is selected of it, so Ctrl+C copies files again (#273).
            .on_any_mouse_down(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                this.activate_on_press(cx);
                this.preview.update(cx, |p, cx| p.pressed_at(e.position, cx));
            }))
            .map(|d| Self::mouse_navigation(d, cx))
            // The layout editor arranges the active pane's bar; the other side of a split tab
            // draws the same arrangement, faded (`workspace/edit_layout.rs`).
            .when(!self.marks_here() && crate::layout::marks::on(), |d| {
                d.opacity(0.45)
            })
            // Before what is on the items, whose own tooltips come first.
            .child(self.render_hover_tip(cx))
            .child(
                // The paper: the single sheet holding the list
                div()
                    .debug_selector(|| "paper".to_owned())
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .mr(self.paper_margin_right())
                    .mb(theme::paper_gap())
                    .rounded(theme::r_paper())
                    .bg(theme::paper())
                    .shadow(theme::elev_2())
                    .children(super::backdrop::layer(window, cx))
                    // Split view: the active side's paper is faintly tinted too, under its rows,
                    // beside its accent edge (D779).
                    .children((self.pane.split && self.pane.active).then(active_tint))
                    .child(self.render_pane_bar(window, cx))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .relative()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    // Grid view has no columns, so no header. Also none while "this
                                    // PC" has no results (off, no text, still building).
                                    .when(
                                        self.failed.is_none()
                                            && ((self.search.mode && !self.search_grid_active())
                                                || self.view_mode == ViewMode::Details)
                                            && !(self.search.global
                                                && self.search.results.is_none()),
                                        |d| d.child(self.render_header(cx)),
                                    )
                                    .child(self.render_list_appearing(window, cx))
                                    // The status row under the list (`status_chip.rs`, #528):
                                    // the preview pane beside it runs to the paper's bottom,
                                    // its divider and details with it.
                                    .children(self.render_status_row(window, cx)),
                            )
                            .children(self.render_preview_appearing(window, cx)),
                    )
                    .children((self.pane.split && self.pane.active).then(active_outline))
                    .children(searching.then(search_outline))
                    .children(self.render_carried_tag(window, cx))
                    .children(self.render_toast_stack(cx)),
            )
            .children(self.render_floating(window, cx))
            .children(self.render_right_drag_listener(cx))
    }
}

impl Explorer {
    /// `run` as a command of the pane that does nothing while a dialog of this pane is open (a
    /// confirmation, the name conflicts, what to do with items the Recycle Bin can't hold): the
    /// dialog owns the keyboard, and its veil must not let Ctrl+L, F5, Ctrl+V and the rest reach
    /// the pane behind it. What belongs to the window (tabs, new window) isn't a command of the
    /// pane and goes on working.
    pub(super) fn unless_asking<A: gpui::Action>(
        run: fn(&mut Self, &A, &mut Window, &mut Context<Self>),
    ) -> impl Fn(&mut Self, &A, &mut Window, &mut Context<Self>) + 'static {
        move |this, action, window, cx| {
            if !this.confirm_dialog.is_open() {
                run(this, action, window, cx);
            }
        }
    }

    /// The pane's commands, reachable from anywhere in the pane and from its search box (which
    /// is drawn in the title row, outside the pane).
    pub(super) fn root_actions(
        el: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // Every one goes through `unless_asking`: the keys of the pane do nothing while one of
        // its dialogs is open over it.
        el.on_action(cx.listener(Self::unless_asking(Self::go_back)))
            .on_action(cx.listener(Self::unless_asking(Self::go_forward)))
            .on_action(cx.listener(Self::unless_asking(Self::go_up)))
            .on_action(cx.listener(Self::unless_asking(Self::refresh)))
            .on_action(cx.listener(Self::unless_asking(Self::focus_path_bar)))
            .on_action(cx.listener(Self::unless_asking(Self::focus_filter)))
            .on_action(cx.listener(Self::unless_asking(Self::focus_search)))
            .on_action(cx.listener(Self::unless_asking(Self::focus_computer_search)))
            .on_action(cx.listener(Self::unless_asking(Self::toggle_search_mode)))
            .on_action(cx.listener(Self::unless_asking(Self::on_run_custom)))
            .on_action(cx.listener(Self::unless_asking(Self::copy_as_path)))
            .on_action(cx.listener(Self::unless_asking(Self::add_to_shelf)))
            .on_action(cx.listener(Self::unless_asking(Self::toggle_hidden)))
            .on_action(cx.listener(Self::unless_asking(Self::toggle_extensions)))
            .on_action(cx.listener(Self::unless_asking(Self::toggle_preview_details)))
            .on_action(cx.listener(Self::unless_asking(Self::collapse_all_groups_action)))
            .on_action(cx.listener(Self::unless_asking(Self::expand_all_groups_action)))
            .on_action(cx.listener(Self::unless_asking(Self::fit_columns)))
            .on_action(cx.listener(Self::unless_asking(Self::copy_files)))
            .on_action(cx.listener(Self::unless_asking(Self::cut_files)))
            .on_action(cx.listener(Self::unless_asking(Self::paste_files)))
            .on_action(cx.listener(Self::unless_asking(Self::paste_shortcut)))
            .on_action(cx.listener(Self::unless_asking(Self::delete_files)))
            .on_action(cx.listener(Self::unless_asking(Self::delete_permanently)))
            .on_action(cx.listener(Self::unless_asking(Self::undo_file_op)))
            .on_action(cx.listener(Self::unless_asking(Self::redo_file_op)))
            .on_action(cx.listener(Self::unless_asking(Self::rename_file)))
            .on_action(cx.listener(Self::unless_asking(Self::rename_next)))
            .on_action(cx.listener(Self::unless_asking(Self::rename_prev)))
            .on_action(cx.listener(Self::unless_asking(Self::new_folder)))
            .map(|d| Self::view_actions(d, cx))
            .on_action(cx.listener(Self::unless_asking(Self::copy_to_peer)))
            .on_action(cx.listener(Self::unless_asking(Self::move_to_peer)))
            .on_action(cx.listener(|this, _: &FocusOtherPane, _, cx| {
                if this.confirm_dialog.is_open() {
                    return;
                }
                if this.pane.beside {
                    cx.emit(ExplorerEvent::FocusOtherPane);
                } else {
                    cx.propagate();
                }
            }))
    }

    /// Tests: whether the preview pane fit at the last render, and its width.
    #[cfg(test)]
    pub(crate) fn fit_for_test(&self) -> (bool, f32) {
        (
            self.measured.fit.preview,
            f32::from(self.measured.fit.preview_w),
        )
    }

    /// Space right of the paper: the window margin, and in a split tab's rightmost pane the
    /// shared preview too (the pane's box runs on under it).
    fn paper_margin_right(&self) -> Pixels {
        if self.pane.trailing {
            layout::paper_margin() + self.pane.reserve
        } else {
            layout::paper_margin()
        }
    }

    /// Tests: the paper's box and the top bar's width at the last render.
    #[cfg(test)]
    pub(crate) const fn widths_for_test(&self) -> (Pixels, Pixels) {
        (self.measured.paper_width, self.measured.bar_width)
    }

    /// Tests: how wide the preview pane may be dragged at the last render.
    #[cfg(test)]
    pub(crate) fn preview_room_for_test(&self) -> f32 {
        f32::from(layout::preview_room(&self.fit_input(
            self.measured.paper_width,
            self.measured.screen.0.width,
        )))
    }

    /// Decides whether the preview pane fits in `bar` (the pane's full width) in a window `window`
    /// wide. See [`layout::fit`].
    fn compute_fit(&self, bar: Pixels, window: Pixels) -> layout::Fit {
        layout::fit(&self.fit_input(bar, window))
    }

    /// This pane's narrowest list: a split tab's shared preview narrows before a side gets
    /// narrower than this.
    pub(crate) fn bare_list_width(&self) -> Pixels {
        layout::bare_list(&self.fit_input(self.measured.paper_width, self.measured.screen.0.width))
    }

    /// This pane's list at the width that shows all its columns: a split tab's shared preview
    /// narrows to its minimum to leave the panes this much before they shrink (#1006).
    pub(crate) fn comfy_list_width(&self) -> Pixels {
        layout::comfy_list(&self.fit_input(self.measured.paper_width, self.measured.screen.0.width))
    }

    /// What [`layout::fit`] needs to know about this pane.
    pub(super) fn fit_input(&self, bar: Pixels, window: Pixels) -> layout::FitInput {
        let mut input = layout::FitInput {
            bar,
            window,
            details: self.view_mode == ViewMode::Details && !self.search.mode,
            checkboxes: self.display.show_checkboxes,
            columns_view: self.columns_active(),
            search: self.search.mode,
            // A split tab's preview pane is drawn once for the tab, not by each side.
            wants_preview: self.display.preview_pane && (!self.pane.split || self.columns_active()),
            preview_user: crate::prefs::preview_width(),
            preview_room: crate::prefs::preview_room(),
            parent_w: Self::parent_column_width(),
            current_w: crate::prefs::view_column_width(crate::prefs::ViewColumn::Current),
            location_w: crate::prefs::width(crate::prefs::Col::Location),
            col_w: crate::prefs::Col::ALL.map(|col| {
                // Search results always show modified and size.
                let on = match col {
                    crate::prefs::Col::Modified | crate::prefs::Col::Size => {
                        self.col_shown(col) || self.search.mode
                    }
                    crate::prefs::Col::Created => self.col_shown(col) && !self.search.mode,
                    _ => self.col_shown(col),
                };
                on.then(|| self.col_width(col))
            }),
            name_w: self.col_user_width(crate::prefs::Col::Name),
        };
        // The parent column's width is shared by all panes: never more than this one leaves it.
        input.parent_w = input.parent_w.min(layout::parent_room(&input));
        input
    }

    /// Preview pane slides in from the right when it is turned on (not when a tab showing it is
    /// drawn again). Turning it off is instant: the list takes the room back at once, and animating
    /// the width would relayout every row on every frame.
    fn render_preview_appearing(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.render_preview_pane()?;
        let description = crate::a11y::active()
            .then(|| self.preview_a11y_description(cx))
            .flatten();
        Some(
            self.preview_cue
                .slide(
                    div()
                .id("preview-pane")
                .debug_selector(|| "preview-pane".to_owned())
                // A click here leaves the search box (and the path being edited), as one on the
                // list does; the preview itself takes no focus.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.cancel_path_edit(window, cx);
                    }),
                )
                .a11y(gpui::Role::Region, t!("settings.preview"))
                .when_some(
                    description,
                    gpui::StatefulInteractiveElement::aria_description,
                )
                .relative()
                .flex()
                .flex_none()
                .h_full()
                .child(pane)
                .child(self.preview_resize_handle(false, cx))
                // Drops land in this pane's folder here too, not only over the list: dragging
                // to the other side of a split shouldn't depend on missing its preview pane.
                .when_some(self.current_path().map(Path::to_path_buf), |d, here| {
                    accept_drops_into(d, here, cx)
                }),
                    window,
                    crate::motion::ease_out,
                    crate::motion::SLIDE_LG,
                    0.,
                )
                .into_any_element(),
        )
    }

    /// Split tab: the tab's one preview, drawn by the workspace at the tab's right end, showing
    /// this pane's item (the active side). `None` when this pane isn't the one it follows.
    pub(crate) fn render_shared_preview(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shared = self.pane.preview_host?;
        // The workspace draws this before the pane renders: catch up with the cursor now, so
        // switching sides never shows the other side's item for a frame.
        self.sync_preview(cx);
        // This pane's preview draws itself here (`PreviewProps::width` is the shared one's then):
        // one preview per pane, so switching sides shows the other side's own.
        let frame = || super::preview::preview_frame(shared.width);
        let contents = if self.quick_look.open {
            // Quick Look shows the item; the paper stays so neither side moves meanwhile.
            None
        } else if self.preview_shown() {
            // The column view previews in its own last column (when it has room for one).
            Some(
                frame()
                    .items_center()
                    .justify_center()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("preview.in_last_column").to_string())
                    .into_any_element(),
            )
        } else {
            Some(self.side_preview(frame))
        };
        let description = crate::a11y::active()
            .then(|| self.preview_a11y_description(cx))
            .flatten();
        Some(
            self.preview_cue
                .slide(
                    div()
                .id("shared-preview")
                .debug_selector(|| "shared-preview".to_owned())
                // A click here leaves the search box, as one in the single-pane preview does.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.cancel_path_edit(window, cx);
                    }),
                )
                .a11y(gpui::Role::Region, t!("settings.preview"))
                .when_some(
                    description,
                    gpui::StatefulInteractiveElement::aria_description,
                )
                // It covers the end of the right pane's box: no hover or clicks reach the pane.
                .occlude()
                .relative()
                .size_full()
                .flex()
                .rounded(theme::r_paper())
                .bg(theme::paper())
                .shadow(theme::elev_2())
                .children(contents)
                .child(self.preview_resize_handle(true, cx))
                // Drops land in the folder of the side it shows.
                .when_some(self.current_path().map(Path::to_path_buf), |d, here| {
                    accept_drops_into(d, here, cx)
                }),
                    window,
                    crate::motion::ease_out,
                    crate::motion::SLIDE_LG,
                    0.,
                )
                .into_any_element(),
        )
    }

    /// The list. Choosing another layout brightens it in quickly from a dim start (never from
    /// blank, so no frame shows an empty pane). Folder and tab switches, search and refresh draw it
    /// at once: they must never wait on an animation.
    fn render_list_appearing(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        const FLOOR: f32 = 0.4;
        let list = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.render_list(window, cx));
        // Styled in place from the cue's clock: the list is never wrapped, so a click made while
        // it brightens still lands.
        let Some(t) = self.view_cue.progress() else {
            return list.into_any_element();
        };
        window.request_animation_frame();
        list.opacity(FLOOR + (1. - FLOOR) * crate::motion::ease_out(t))
            .into_any_element()
    }
}

impl Explorer {
    /// Mouse back/forward over this pane go back in this pane; the window handles them everywhere
    /// else (sidebar, tab list, pages), so they stop here to move only once (#8). They act on release, like File Explorer
    /// and browsers (#497); a release that went to another window never reaches here.
    fn mouse_navigation(
        d: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        d.on_mouse_up(
            MouseButton::Navigate(NavigationDirection::Back),
            cx.listener(|this, _: &MouseUpEvent, w, cx| {
                cx.stop_propagation();
                this.go_back(&GoBack, w, cx);
            }),
        )
        .on_mouse_up(
            MouseButton::Navigate(NavigationDirection::Forward),
            cx.listener(|this, _: &MouseUpEvent, w, cx| {
                cx.stop_propagation();
                this.go_forward(&GoForward, w, cx);
            }),
        )
    }
}
