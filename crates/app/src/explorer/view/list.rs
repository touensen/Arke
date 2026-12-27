// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The file list: rows in Details, tiles in the icon views, search results, and what shows
//! instead of a list (empty folder, no match, a failed listing), with its scrollbars.

use rust_i18n::t;
use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use arke_core::archive_path::in_archive;
use arke_core::filetype::{FileKind, file_kind, maybe_transport_stream};
use arke_core::format::format_size;
use arke_core::path::NameError;
use arke_core::{Entry, NavKind, SearchHit};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FocusHandle, KeyBinding, MouseButton,
    MouseDownEvent, Overflow, Pixels, RenderImage, SharedString, Window, div, prelude::*, px, svg,
    uniform_list,
};

use super::super::details::shown_extension;
use super::super::drop_policy::Role;
use super::super::hover_info::Spot;
use super::super::layout;
use super::super::search_select::rel_entry;
use super::super::similar::hit_at_row;
use super::super::tagging::{TagDrag, carried, tag_over};
use super::super::{
    DragPreview, DraggedFiles, DropPlace, ErrorAction, Explorer, GoUp, Look, ViewMode,
};
use super::accept_drops_into;
use super::cells::{
    KnownHere, NamePress, RenamePlace, copy_flash, date_cell, hit_location, kind_icon,
    lists_shares, location_box, name_cell, names_in, rename_box_h, row_wash, size_cell,
    video_badge,
};
use super::decor::{Decoration, Marks};
use super::name_text::NameText;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::media::{ItemPicture, MediaKey};
use crate::prefs::Col;
use crate::press_guard::{is_double_click, once};
use crate::shell::KnownFolder;
use crate::text_input::TextInput;
use crate::theme;

/// Empty space after the last row (about three rows) so a long, fully scrolled list still has room
/// to right-click for the folder menu, click to deselect, or drop files into the folder.
///
/// It's added as blank trailing list items (see [`tail_items`]), not as bottom padding:
/// `uniform_list` only draws rows inside its padded area, so padding would leave a blank band at
/// the bottom of the list at every scroll position, not just after the last row.
pub(super) fn list_tail() -> gpui::Pixels {
    crate::theme::scaled_px(96.)
}

/// Number of blank trailing items of height `item` that make up [`list_tail()`]. The row callbacks
/// draw nothing for indexes past the real items, so these are just empty space.
fn tail_items(item: Pixels) -> usize {
    if item <= px(0.) {
        return 0;
    }
    // A handful at most (3 rows, or one tile row), so the cast can't truncate.
    (list_tail() / item).ceil() as usize
}

/// Scrollbar width (subtracted when computing grid columns, and kept under the List view's rows)
pub(in crate::explorer) fn scrollbar_gutter() -> gpui::Pixels {
    crate::theme::scaled_px(12.)
}

/// The icon grid across a list `width` wide, for tiles `tile` wide: how many columns, the space
/// left of the first one, and the extra space between two columns. The sides stay the same
/// (#854). As many columns fit as with a scrollbar's width each side (so the overlay scrollbar
/// never covers a tile); what they leave over first widens the sides to the list's inset, where
/// Details rows start (#448), then goes between the columns, up to a quarter tile each, rather
/// than to the sides, where it made the margins up to half a tile wider than File Explorer's.
/// Only what is left beyond that is shared by the sides.
pub(crate) fn grid_columns(
    width: gpui::Pixels,
    tile: gpui::Pixels,
) -> (usize, gpui::Pixels, gpui::Pixels) {
    let side = scrollbar_gutter();
    let room = (width - side * 2.).max(px(0.));
    let cols = ((room / tile).floor() as usize).max(1);
    let spare = (room - tile * cols as f32).max(px(0.));
    // Whole pixels throughout, so columns don't land between device pixels.
    let pad = (spare / 2.)
        .min((theme::list_inset() - side).max(px(0.)))
        .floor();
    let spare = spare - pad * 2.;
    let gap = if cols > 1 {
        (spare / (cols - 1) as f32).min(tile / 4.).floor()
    } else {
        px(0.)
    };
    let rest = spare - gap * (cols - 1) as f32;
    (cols, side + pad + (rest / 2.).floor(), gap)
}

gpui::actions!(
    explorer,
    [
        /// Tab or Right on the page of a folder that can't be opened: its next button.
        FailedNext,
        /// Shift+Tab or Left there: its previous button.
        FailedPrev,
        /// Enter or Space there: presses the button the keyboard is on (the list's own Enter
        /// would open its selection instead).
        FailedPress
    ]
);

/// The key context of that page's buttons while the keyboard is on them.
const FAILED_CONTEXT: &str = "FailedPage";

pub(in crate::explorer) fn bind_failed_keys(cx: &mut App) {
    let page = Some(FAILED_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("tab", FailedNext, page),
        KeyBinding::new("right", FailedNext, page),
        KeyBinding::new("shift-tab", FailedPrev, page),
        KeyBinding::new("left", FailedPrev, page),
        KeyBinding::new("enter", FailedPress, page),
        KeyBinding::new("space", FailedPress, page),
    ]);
}

impl Explorer {
    /// The buttons of the page of a folder that can't be opened, in the order drawn; none while
    /// it isn't shown.
    fn failed_buttons(&self) -> Vec<FocusHandle> {
        // A search across the PC shows over it.
        let Some(failed) = self.failed.as_ref().filter(|_| !self.search.mode) else {
            return Vec::new();
        };
        let [action, up, edit, retry] = &self.failed_keys;
        // Asking for access (#1085): Continue and Retry only.
        if matches!(self.error_action, Some(ErrorAction::GetAccess { .. })) {
            return vec![action.clone(), retry.clone()];
        }
        let mut out = vec![action.clone()];
        // Format, beside Try again (#1516).
        if matches!(self.error_action, Some(ErrorAction::BrokenDrive(_))) {
            out.push(retry.clone());
        }
        if arke_core::path::parent(&failed.path).is_some() {
            out.push(up.clone());
        }
        out.push(edit.clone());
        out
    }

    /// What that page's button `ix` does (0 Retry, Sign in or Get access, 1 Up, 2 Edit path, 3
    /// Retry beside Get access, or Format beside Try again), clicked or pressed from the keyboard.
    fn press_failed(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        match ix {
            0 if self.error_action.is_some() => self.run_error_action(window, cx),
            3 if matches!(self.error_action, Some(ErrorAction::BrokenDrive(_))) => {
                if let Some(ErrorAction::BrokenDrive(root)) = self.error_action.clone() {
                    // Windows' own dialog, as the drive's menu has it; the drive is tried again
                    // with Try again once it is done.
                    let owner = Self::owner_from(window);
                    self.ask_shell("format", move |shell| {
                        shell.format_drive(&root, owner).map_err(|e| e.to_string())
                    });
                }
            }
            0 | 3 => {
                if let Some(path) = self.failed.as_ref().map(|f| f.path.clone()) {
                    self.navigate(path, NavKind::New, cx);
                }
            }
            1 => self.go_up(&GoUp, window, cx),
            _ => self.start_edit_path(window, cx),
        }
    }

    /// Enter or Space on that page: the button the keyboard is on.
    fn press_focused_failed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.failed_keys.iter().position(|h| h.is_focused(window)) {
            self.press_failed(ix, window, cx);
        }
    }

    /// Tab, Shift+Tab and the arrows on that page: round its buttons.
    fn step_failed_page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let buttons = self.failed_buttons();
        let count = buttons.len();
        if count == 0 {
            return;
        }
        let next = match buttons.iter().position(|b| b.is_focused(window)) {
            Some(at) if forward => (at + 1) % count,
            Some(at) => (at + count - 1) % count,
            None => 0,
        };
        window.focus(&buttons[next], cx);
        cx.notify();
    }

    /// Each frame: the page of a folder that can't be opened takes the place of the list, so the
    /// keyboard on the list goes to its first button (Retry, or Sign in), where a screen reader
    /// reads it (#795); a button that is gone (the folder opened, another one is shown) gives the
    /// keyboard back to the list.
    pub(super) fn sync_failed_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let buttons = self.failed_buttons();
        let held = self
            .failed_keys
            .iter()
            .find(|h| h.is_focused(window))
            .cloned();
        if let Some(held) = held {
            if !buttons.contains(&held) {
                window.focus(&self.list_focus, cx);
            }
            return;
        }
        if let Some(first) = buttons.first()
            && self.list_focus.is_focused(window)
        {
            window.focus(first, cx);
            cx.notify();
        }
    }
}

impl Explorer {
    /// Screen reader name of an item of the folder shown.
    pub(super) fn item_a11y_label(&self, entry: &Entry, decor: &Decoration) -> String {
        // As it is shown: a folder's localized name (#370), no extension while they are hidden
        // (#880).
        self.row_a11y_label(&self.shown_name_of(entry), entry, decor, None)
    }

    /// What a screen reader reads of an item, in every view (#1687): its name as shown, what
    /// version control says of it, its tags, then the columns the view has, in their order. The
    /// views without columns show no more than that, so it is all they read. `hit`: the item is
    /// that search result, with the location shown.
    fn row_a11y_label(
        &self,
        name: &str,
        entry: &Entry,
        decor: &Decoration,
        hit: Option<(&SearchHit, &str)>,
    ) -> String {
        // The line a content search found is in the Name column, after the name.
        let found = hit
            .and_then(|(hit, _)| hit.snippet.as_deref())
            .map(|line| t!("search.content_match", line = line).into_owned());
        let cells = self
            .shown_columns()
            .into_iter()
            .map(|col| self.cell_a11y_text(col, entry, hit));
        // A hit is known by its path below the folder searched, which may be another one.
        let version = self
            .version_marks
            .of(&entry.name)
            .filter(|_| hit.is_none())
            .map(|status| super::decor::version_words(status).into_owned());
        let parts: Vec<String> = found
            .into_iter()
            .chain(version)
            .chain(decor.spoken_tags())
            .chain(cells)
            .collect();
        crate::a11y::item_label(name, &parts)
    }

    /// What a screen reader reads of `entry`'s cell in `col`: what the column shows, dates as
    /// the date setting writes them (#2413; search results always show them in full), and sizes.
    /// Nothing for an empty cell or one still being worked out.
    fn cell_a11y_text(&self, col: Col, entry: &Entry, hit: Option<(&SearchHit, &str)>) -> String {
        use super::super::sizes::FolderSize;
        let full = hit.is_some() || crate::prefs::full_dates();
        let date = |time: Option<SystemTime>| self.date_text(time, full).to_string();
        match col {
            // Read first, as the item's name.
            Col::Name => String::new(),
            Col::Location => hit.map_or_default(|(_, location)| location.to_owned()),
            Col::Modified => date(entry.modified),
            Col::Created => date(entry.created),
            Col::Type => arke_core::format::type_label(entry),
            Col::Extension => shown_extension(entry).to_string(),
            Col::Attributes => entry.attributes_shown().to_owned(),
            Col::LinkTarget => self
                .link_target_text(entry)
                .map_or_default(|target| target.to_string()),
            Col::Dimensions => self.dimensions_text(entry).to_string(),
            Col::Length => self.length_text(entry).to_string(),
            Col::Bitrate => self.bitrate_text(entry).to_string(),
            Col::Packed => self.packed_text(entry),
            Col::Ratio => self.ratio_text(entry),
            Col::Size if entry.is_dir_like() => {
                let size = match hit {
                    Some((hit, _)) => self.hit_size(hit),
                    None => self.folder_size(&entry.name),
                };
                match size {
                    FolderSize::Known { bytes, .. } => format_size(bytes),
                    FolderSize::Computing | FolderSize::Unknown => String::new(),
                }
            }
            Col::Size => format_size(entry.size),
        }
    }

    /// Screen reader name of the file list: the folder shown, or the search.
    fn list_a11y_label(&self) -> String {
        if self.shows_shelf() {
            return t!("shelf.title").into_owned();
        }
        if self.search.mode {
            return if self.scope() == super::super::scope::Scope::Computer {
                t!("filter.computer_placeholder").into_owned()
            } else {
                self.search_in_name().map_or_else(
                    || t!("filter.search_placeholder").into_owned(),
                    |name| t!("filter.search_in_placeholder", name = name).into_owned(),
                )
            };
        }
        self.display_path()
            .map_or_default(|path| self.path_label(path))
    }

    fn row_shell(
        &self,
        ix: usize,
        is_selected: bool,
        is_cursor: bool,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // A program opens files dropped on it, and a shortcut to a folder takes them into that; it
        // isn't a file inside an expanded folder then.
        let program = self.drop_program(ix, cx);
        let drop_dir = if program.is_some() {
            None
        } else {
            self.drop_dir(ix)
        };
        let height = self.row_height();
        // Details rows end with their last column, like the header above (the list is blank past
        // it); the column view's rows span the list.
        let width = self.measured.cols.map(|c| c.row);
        let group = Self::check_group(ix);
        // The row's answer to the drag over it, for its highlight (drawn as a drop target only
        // when the row takes the drop). The row paints before its highlight, so it asks first and
        // the highlight doesn't ask again.
        let drop_ok = (program.is_some() || drop_dir.as_ref().is_some_and(|(_, own)| *own))
            .then(|| Rc::new(Cell::new(false)));
        let wash = row_wash(
            ix,
            &group,
            is_selected,
            is_cursor,
            focused,
            drop_ok.as_ref().map(Rc::clone),
        )
        .group_drag_over::<TagDrag>(group.clone(), tag_over);
        // The row's wash draws the highlight of a folder or program row; a file inside an expanded
        // folder passes drops to that folder and isn't highlighted itself.
        let place = match program {
            Some(program) => Some(program.look(drop_ok.map_or(Look::Not, Look::Told))),
            None => drop_dir.map(|(dir, _)| {
                let look = drop_ok.map_or(Look::Not, Look::Told);
                DropPlace::folder(dir, Role::ListRow, Self::drop_tab(cx)).look(look)
            }),
        };

        self.item_events(ix, place, cx)
            .debug_selector(move || format!("row-{ix}"))
            .group(group)
            .relative()
            .map(|d| match width {
                Some(w) => d.w(w).flex_none(),
                None => d.w_full(),
            })
            .h(height)
            .flex()
            .items_center()
            .pl(layout::row_pad_l())
            .pr(layout::row_pad_r())
            .gap(layout::col_gap())
            .child(wash)
    }

    /// A tile: [`Self::item_events`], with the selection background, cursor ring and drop
    /// target drawn on the tile itself. `program`: it is a program or shortcut that takes the files
    /// dropped on it ([`Self::drop_program`]).
    fn item_shell(
        &self,
        ix: usize,
        is_selected: bool,
        is_cursor: bool,
        focused: bool,
        (drop_dir, program): (Option<(PathBuf, bool)>, Option<DropPlace>),
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // A folder or program tile is highlighted itself; a file inside an expanded folder isn't.
        let place = program.or_else(|| {
            drop_dir.map(|(dir, own)| {
                let look = if own { Look::Itself } else { Look::Not };
                DropPlace::folder(dir, Role::Tile, Self::drop_tab(cx)).look(look)
            })
        });
        self.item_events(ix, place, cx)
            .rounded(theme::r_8())
            .border_1()
            .border_color(if is_cursor && focused {
                theme::signal_line()
            } else {
                theme::clear()
            })
            .when(is_selected, |d| d.bg(theme::list_selection(focused)))
            .when(!is_selected, |d| d.hover(|s| s.bg(theme::wash())))
            .drag_over::<TagDrag>(|s, _, _, _| tag_over(s))
    }

    /// The tab whose list runs the drops on this list's places, and their countdowns.
    pub(in crate::explorer) fn drop_tab(cx: &Context<Self>) -> crate::spring::Target {
        crate::spring::Target::Explorer(cx.entity().downgrade())
    }

    /// Shared by rows and tiles: mouse events, dragging and drops. `place` is the folder the item
    /// takes drops into, if any.
    pub(super) fn item_events(
        &self,
        ix: usize,
        place: Option<DropPlace>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let source = cx.entity().downgrade();
        // While a marquee drawn from this item is under way, it drags nothing. While the pointer
        // carries a tag, a press held down sticks it on what it is drawn over.
        let drags = self.row_drags(ix) && carried(cx).is_none();
        div()
            .id(ix)
            // Drag: the selected items (or just this one)
            .when(drags, |d| {
                d.on_drag(
                    DraggedFiles::from_list(source, ix),
                    |dragged, grab, _, cx| {
                        let preview = DragPreview::start(dragged, grab, cx);
                        cx.new(|_| preview)
                    },
                )
            })
            // Click without drag: in a multi-selection, select only this item (with Ctrl, take it
            // out).
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // The release that ended a marquee drawn from this row (#917).
                if std::mem::take(&mut this.press.after_marquee) {
                    return;
                }
                // The press stuck a tag on it: it selects and opens nothing.
                if carried(cx).is_some() {
                    return;
                }
                if this.on_row_click(ix, event, cx) {
                    return;
                }
                this.on_row_released(ix, event, window, cx);
                if this.release_selection(ix, event.click_count()) {
                    cx.notify();
                }
            }))
            // Drop: folders, files inside an expanded folder (into that folder), and programs.
            .when_some(place, super::super::dnd::TakesDrops::drop_target)
            // A tag from the list of tags: onto it, or with it onto all that is selected. Each
            // view outlines the item itself (`tag_over`).
            .on_drop(cx.listener(move |this, tag: &TagDrag, _, cx| {
                this.drop_tag_on(tag.id, ix, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.on_row_mouse_down(ix, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.on_row_middle_down(ix, event.modifiers.control, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.on_row_right_down(ix, event, window, cx);
                }),
            )
            // The first moves of a right drag, before the window-wide listener exists.
            .on_mouse_move(cx.listener(move |this, event: &gpui::MouseMoveEvent, window, cx| {
                if this.right_press.is_some() {
                    this.right_press_moved(event, window, cx);
                }
                // Single-click mode: resting on the item selects it (#46).
                this.on_row_pointer_move(ix, event, window, cx);
                this.hover_info_moved(Spot::List(ix), event, window, cx);
                this.stick_stroke(ix, event, cx);
            }))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.on_row_pointer_left(ix);
                    this.hover_info_left(Spot::List(ix), cx);
                }
            }))
            // Released on the item before the window-wide listener exists (a quick tap).
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseUpEvent, window, cx| {
                    if !cx.has_global::<super::super::RightDrag>() {
                        this.right_press_released(event.position, window, cx);
                    }
                }),
            )
    }

    /// The name and badges in a Details row's Name column. The compare badge and the cloud glyph
    /// (OneDrive online-only, syncing) are part of this column so they don't push the later
    /// columns out of line.
    fn name_column(
        &self,
        ix: usize,
        entry: &Entry,
        rename_input: Option<(Entity<TextInput>, Option<NameError>)>,
        decor: &Decoration,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let press: NamePress =
            Box::new(cx.listener(move |this, _: &gpui::MouseDownEvent, _, _| {
                this.on_name_pressed(ix);
            }));
        // The Name column of a split pane, and of the views without columns, is a narrow one.
        let room = !self.pane.split && self.measured.cols.is_some();
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(states_gap())
            .child(name_cell(
                entry,
                rename_input,
                decor.name_text(),
                RenamePlace::Row,
                Some(press),
                rename_box_h(self.row_height()),
                Self::row_tags(decor, room, cx),
            ))
            .children(super::super::compare::compare_badge(
                self.compare_mark(&entry.name),
            ))
            .children(states_together(decor, ix))
    }

    /// A row's Name column: checkbox, tree lead, icon and name, as wide as the header's Name
    /// (filling the row in the column view).
    fn name_block(&self) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .gap(layout::col_gap())
            .map(|d| match self.measured.cols {
                Some(c) => d.w(c.name).flex_none(),
                None => d.flex_1().min_w_0(),
            })
    }

    pub(in crate::explorer) fn render_rows(
        &mut self,
        range: Range<usize>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let started = Instant::now();
        let Some(entries) = self.view() else {
            return Vec::new();
        };
        let cursor = self.cursor;
        // Skip the cursor ring when the only selected item is the cursor, to avoid doubling the
        // selection background.
        let single = self.selection.len() <= 1;
        let visible = names_in(&entries, range.clone());
        let flash = self.copy_flash_flags(&visible, cx);
        let images = self.media_for(&entries, range.clone(), false, cx);
        let marks = self.marks(&entries, &visible, range.clone(), images, theme::icon(), cx);
        let renaming = self
            .list_renaming()
            .map(|r| (Arc::clone(&r.name), (r.input.clone(), r.problem)));
        let columns = self.columns_active();
        // The List view's rows are the name alone.
        let cells = !columns && !self.flow_active();
        let rows = range
            .filter_map(|ix| entries.get(ix).map(|entry| (ix, entry)))
            .enumerate()
            .map(|(k, (ix, entry))| {
                let decor = self.decoration(k, entry, &marks);
                let decor = self.hover_info.watch(Spot::List(ix), decor);
                let copied = flash_at(flash.as_ref(), k);
                let rename_input = renaming
                    .as_ref()
                    .filter(|(name, _)| *name == entry.name)
                    .map(|(_, rename)| rename.clone());
                let is_selected = self.selection.contains(&entry.name);
                let is_cursor = cursor == Some(ix) && !(single && is_selected);
                let check = self
                    .display
                    .show_checkboxes
                    .then(|| self.item_checkbox(ix, is_selected, cx));
                // Where an input method's composition shows (`list_ime.rs`).
                let ime_anchor = (focused && cursor == Some(ix)).then(|| self.ime_anchor_probe());
                self.row_shell(ix, is_selected, is_cursor, focused, cx)
                    .a11y_item(ix, is_selected, cursor == Some(ix), || {
                        self.item_a11y_label(entry, &decor)
                    })
                    .map(|row| self.tree_a11y(ix, entry, row, cx))
                    .map(|row| decor.dress(row))
                    // Just copied: a flash over the row's wash, under its content.
                    .children(copied.map(|serial| copy_flash(serial, false)))
                    .child(
                        self.name_block()
                            .children(check)
                            .child(self.tree_lead(
                                ix,
                                entry,
                                decor.visual(
                                    entry,
                                    theme::icon(),
                                    theme::icon(),
                                    self.measured.ui_scale,
                                ),
                                cx,
                            ))
                            .child(self.name_column(ix, entry, rename_input, &decor, cx)),
                    )
                    .when(columns, |d| d.children(Self::column_row_tail(entry)))
                    .when(cells, |d| d.children(self.detail_cells(entry)))
                    .children(ime_anchor)
                    .into_any_element()
            })
            .collect();
        if let Some(bench) = self.bench.as_mut() {
            bench.record_rows(started.elapsed());
        }
        rows
    }

    /// Thumbnails or system icons for visible items (once loaded), and hand the visible range plus
    /// a page ahead and a page back to the media cache.
    pub(crate) fn media_for(
        &mut self,
        entries: &[Entry],
        range: Range<usize>,
        thumbnails: bool,
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        self.folder_sizes_shown(entries, range.clone(), cx);
        self.cloud_items_shown(entries, range.clone(), cx);
        self.marked_items_shown(entries, range.clone(), cx);
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return Vec::new();
        };
        // Elsewhere (network shares) only type icons: they read no file.
        let allowed = self.media_ok(&dir, cx);
        let thumb_px = (thumbnails && self.display.show_thumbnails).then(|| self.thumbnail_px());
        // A folder shows the pictures it holds (#324) in the icons view from medium icons up, with
        // thumbnails on, and only on local disks: it reads the folder, which a network share or a
        // cloud folder must not be made to do for every subfolder shown.
        let folder_px = thumb_px
            .filter(|_| self.icons.size >= crate::explorer::IconSize::MEDIUM)
            .filter(|_| self.media_is_local(&dir, cx));
        // Known folders (Desktop, Downloads...) show their own icon instead (#915). Those found by
        // their desktop.ini are marked folders, which show none anyway.
        let known = folder_px.map(|_| KnownHere::new(&dir, &self.known));
        // System icons come at the size they are drawn at, so they map 1:1 onto screen pixels: a
        // program's or a shortcut's own as big as a thumbnail (#2315).
        let (icon, own) = if thumbnails {
            let tile = self.tile();
            (tile.icon, tile.image)
        } else {
            (theme::icon(), theme::icon())
        };
        let source_px =
            |side| crate::media::icon_source_px(f32::from(side), self.measured.ui_scale);
        let (icon_px, own_px) = (source_px(icon), source_px(own));
        // A shortcut to a picture shows the picture's thumbnail (#1660): only the shortcuts among
        // the items wanted are looked at, and the files read only where thumbnails are.
        let wanted_span =
            range.start.saturating_sub(range.len())..(range.end + range.len()).min(entries.len());
        let shortcuts = if allowed {
            self.shortcut_keys(&dir, entries, wanted_span.map(|ix| (ix, thumb_px)), cx)
        } else {
            std::collections::HashMap::new()
        };
        let key = |ix: usize| {
            entries.get(ix).and_then(|e| {
                let key = if let Some(leads_to) = shortcuts.get(&ix) {
                    leads_to.clone()
                } else if allowed {
                    folder_px
                        .filter(|_| known.as_ref().is_none_or(|here| here.of(e).is_none()))
                        .and_then(|px| MediaKey::folder_pictures(&dir, e, px))
                        .or_else(|| MediaKey::sized(&dir, e, thumb_px))
                } else {
                    MediaKey::unread(&dir, e, thumb_px.is_some())
                };
                key.map(|k| k.with_icon_sizes(icon_px, own_px))
            })
        };
        let keys: Vec<Option<MediaKey>> = range.clone().map(key).collect();
        // A page ahead, then a page back (scrolling back finds them still decoded).
        let prefetch_end = (range.end + range.len()).min(entries.len());
        let prefetch_start = range.start.saturating_sub(range.len());
        let wanted: Vec<MediaKey> = keys
            .iter()
            .flatten()
            .cloned()
            .chain((range.end..prefetch_end).filter_map(key))
            .chain((prefetch_start..range.start).rev().filter_map(key))
            .collect();
        let view = cx.entity_id();
        self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = self.media.read(cx);
        // A thumbnail decoded for another icon size stands in until this size's arrives.
        keys.iter()
            .map(|k| k.as_ref().and_then(|k| media.picture(k)))
            .collect()
    }

    /// What the shortcuts and symbolic links among the `wanted` items of `entries` show for what
    /// they lead to, by item: a shortcut its target's thumbnail instead of its icon (#1660), a link
    /// to a file its target's thumbnail or icon (#1854), `None` for one that shows Arke's icon for
    /// its target's type. Each wanted is an item and the size of its thumbnail, if it shows one; for
    /// folders whose files may be read. The media cache reads each once, in the background, and has
    /// nothing until then. Only the wanted items' kinds and extensions are looked at.
    pub(super) fn shortcut_keys(
        &mut self,
        dir: &Path,
        entries: &[Entry],
        wanted: impl Iterator<Item = (usize, Option<u32>)>,
        cx: &mut Context<Self>,
    ) -> std::collections::HashMap<usize, Option<MediaKey>> {
        let mut keys = std::collections::HashMap::new();
        for (ix, px) in wanted {
            let Some(entry) = entries.get(ix) else {
                continue;
            };
            if crate::media::is_file_link(entry) {
                let path = dir.join(&*entry.name);
                let key = self
                    .media
                    .update(cx, |media, cx| media.shown_key(path, entry, px, cx));
                keys.insert(ix, key);
                continue;
            }
            let Some(px) = px else {
                continue;
            };
            if entry.extension() != "lnk" {
                continue;
            }
            let path = dir.join(&*entry.name);
            if let Some(key) = self
                .media
                .update(cx, |media, cx| media.shortcut_key(&path, entry, px, cx))
            {
                keys.insert(ix, Some(key));
            }
        }
        keys
    }

    /// What the symbolic links to files among the items `items` of `dir`'s `entries` lead to, for
    /// the icon of their type: as the media cache read it when it was asked for their pictures.
    /// Reads nothing itself; empty when there is no such link.
    pub(in crate::explorer) fn link_targets(
        &self,
        dir: Option<&Path>,
        entries: &[Entry],
        items: impl Iterator<Item = usize> + Clone,
        cx: &App,
    ) -> Vec<Option<Entry>> {
        let link = |ix: usize| entries.get(ix).filter(|e| crate::media::is_file_link(e));
        let Some(dir) = dir.filter(|_| items.clone().any(|ix| link(ix).is_some())) else {
            return Vec::new();
        };
        let media = self.media.read(cx);
        items
            .map(|ix| {
                let entry = link(ix)?;
                media.link_target(&dir.join(&*entry.name), entry).cloned()
            })
            .collect()
    }

    /// The default app's icon each of the items `items` of `entries` wears on Arke's own type icon
    /// (#280), once loaded: only for items drawn with that icon (`images`, the pictures of the
    /// same items, has none for them), `icon` wide.
    /// One badge per type and size is asked of the media cache, from Windows' associations alone,
    /// so network shares get them too.
    pub(crate) fn badges_for(
        &mut self,
        entries: &[Entry],
        items: impl Iterator<Item = usize>,
        images: &[Option<ItemPicture>],
        icon: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<Option<Arc<RenderImage>>> {
        let Some(side) = super::cells::app_badge_side(icon) else {
            return Vec::new();
        };
        let px = crate::media::icon_source_px(f32::from(side), self.measured.ui_scale);
        let keys: Vec<Option<MediaKey>> = items
            .enumerate()
            .map(|(k, ix)| {
                if images.get(k).is_some_and(Option::is_some) {
                    return None;
                }
                entries.get(ix).and_then(|e| MediaKey::app_badge(e, px))
            })
            .collect();
        // Most items on screen share a few types: each is asked once.
        let mut wanted: Vec<MediaKey> = Vec::new();
        for key in keys.iter().flatten() {
            if !wanted.contains(key) {
                wanted.push(key.clone());
            }
        }
        if wanted.is_empty() {
            return Vec::new();
        }
        let view = cx.entity_id();
        self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = self.media.read(cx);
        keys.iter()
            .map(|k| k.as_ref().and_then(|k| media.get(k)))
            .collect()
    }

    /// Which of the items `items` of `dir`'s listing are known folders (Desktop, Downloads...),
    /// drawn with Arke's icon for them (#915): the current user's, by path wherever they are
    /// ([`KnownHere`]), and others (another profile's, an old install's) by what their
    /// `desktop.ini` says, which the media cache read when it looked for their custom icon.
    /// Reads nothing itself; empty when none is known.
    pub(in crate::explorer) fn known_folders(
        &self,
        dir: Option<&Path>,
        entries: &[Entry],
        items: impl Iterator<Item = usize>,
        cx: &App,
    ) -> Vec<Option<KnownFolder>> {
        let Some(dir) = dir else {
            return Vec::new();
        };
        let here = KnownHere::new(dir, &self.known);
        let media = self.media.read(cx);
        let by_ini = media.knows_folders();
        if here.is_empty() && !by_ini {
            return Vec::new();
        }
        items
            .map(|ix| {
                let entry = entries.get(ix)?;
                if let Some(kind) = here.of(entry) {
                    return Some(kind);
                }
                // Only a folder Windows reads a desktop.ini for was looked at.
                let marked =
                    entry.is_dir_like() && crate::localized::may_have_name(entry.attributes);
                if !(by_ini && marked) {
                    return None;
                }
                let path = dir.join(&*entry.name);
                // The place a known folder left is an ordinary folder, whatever it says (#1820).
                if self.known.is_vacated(&path) {
                    return None;
                }
                media.known_folder(&path)
            })
            .collect()
    }

    /// Grid view: each uniform_list item is one row of tiles.
    fn render_grid_rows(
        &mut self,
        rows: Range<usize>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let len = self.view().map_or(0, |v| v.len());
        let cols = self.measured.grid_cols.max(1);
        let rows: Vec<Range<usize>> = rows
            .map(|r| (r * cols).min(len)..((r + 1) * cols).min(len))
            .collect();
        let row_h = self.tile().h;
        self.render_tile_rows(rows, row_h, focused, cx)
    }

    /// A tile's name (two lines at most) in the middle, `tag` before it, or its rename box: the
    /// whole name on as many lines as it takes, over the tiles below (#982).
    fn tile_label(
        ix: usize,
        entry: &Entry,
        rename_input: Option<(Entity<TextInput>, Option<NameError>)>,
        shown: NameText,
        tag: Option<Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(rename) = rename_input {
            return name_cell(
                entry,
                Some(rename),
                SharedString::default(),
                RenamePlace::Tile,
                None,
                theme::s_24(),
                None,
            );
        }
        let selector = |what: &'static str| {
            let name = Arc::clone(&entry.name);
            move || format!("{what}:{name}")
        };
        let tagged = tag.is_some();
        let shown = match tag {
            Some(tag) => shown
                .beside(tag.debug_selector(selector("tile-tag")))
                .into_any_element(),
            None => shown.into_any_element(),
        };
        div()
            .debug_selector(selector("name"))
            .w_full()
            .text_center()
            .line_clamp(2)
            // Two lines can't fit (long name with no break points): ellipsize the second line
            // rather than clipping the sides.
            .text_ellipsis()
            .text_size(theme::fs_12())
            .when(tagged, |mut name| {
                // The tag may stand out into the tile's margin.
                name.style().overflow.x = Some(Overflow::Visible);
                name.style().overflow.y = Some(Overflow::Visible);
                name
            })
            .child(shown)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &gpui::MouseDownEvent, _, _| {
                    this.on_name_pressed(ix);
                }),
            )
            .into_any_element()
    }

    /// The check box in a tile's top-left, when check boxes are on.
    pub(super) fn tile_check(
        &self,
        ix: usize,
        is_selected: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        self.display.show_checkboxes.then(|| {
            div()
                .absolute()
                .top(theme::s_6())
                .left(theme::s_6())
                .child(self.item_checkbox(ix, is_selected, cx))
        })
    }

    /// What a tile says in its top-right corner: how the item compares with the other folder's,
    /// what version control says of it, its cloud state or lock, and on a picture its `tag`.
    pub(super) fn corner_marks(
        &self,
        ix: usize,
        entry: &Entry,
        decor: &Decoration,
        tag: Option<Div>,
    ) -> Option<Div> {
        let compared = super::super::compare::compare_badge(self.compare_mark(&entry.name));
        let mut states = decor.states_on_tile(ix).peekable();
        (compared.is_some() || states.peek().is_some() || tag.is_some()).then(|| {
            div()
                .debug_selector(move || format!("corner-marks-{ix}"))
                .absolute()
                .top(theme::s_4())
                .right(theme::s_4())
                .flex()
                .items_center()
                .gap(theme::s_4())
                .children(compared)
                .children(states)
                .children(tag)
        })
    }

    /// The play mark on a video's frame, so it isn't taken for a photo (#481).
    fn play_mark(
        &self,
        entry: &Entry,
        picture: Option<&Arc<RenderImage>>,
        tile: theme::Tile,
    ) -> Option<AnyElement> {
        // A `.ts` file has a frame only if it is a recording (D703).
        let video = file_kind(entry) == FileKind::Video || maybe_transport_stream(entry);
        picture
            .filter(|_| video)
            .and_then(|frame| video_badge(frame, tile.image, tile.icon, self.measured.ui_scale))
    }

    /// Rows of grid tiles: each row is a contiguous run of items (when grouped, a group's last row
    /// may be partial). `row_h` is how tall each tile is drawn: the tile's height, or in the
    /// grouped grid what its row's whole-pixel slots add up to (up to a few pixels less), so no
    /// tile reaches into the row below, where a click would land on it and a marquee on the row
    /// below.
    pub(in crate::explorer) fn render_tile_rows(
        &mut self,
        rows: Vec<Range<usize>>,
        row_h: Pixels,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::with_capacity(rows.len());
        // A collapsed group between two rows leaves a gap: its items, maybe thousands, aren't
        // drawn and must not be looked up (#1420).
        for run in rows.chunk_by(|row, next| row.end == next.start) {
            out.extend(self.render_tile_run(run, row_h, focused, cx));
        }
        out
    }

    /// [`Self::render_tile_rows`] for rows that follow one another without a gap.
    fn render_tile_run(
        &mut self,
        rows: &[Range<usize>],
        row_h: Pixels,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(entries) = self.view() else {
            return Vec::new();
        };
        let start = rows.first().map_or(0, |r| r.start).min(entries.len());
        let end = rows
            .last()
            .map_or(0, |r| r.end)
            .min(entries.len())
            .max(start);
        let names = names_in(&entries, start..end);
        let flash = self.copy_flash_flags(&names, cx);
        let images = self.media_for(&entries, start..end, true, cx);
        let tile = self.tile();
        let marks = self.marks(&entries, &names, start..end, images, tile.icon, cx);
        let cursor = self.cursor;
        let single = self.selection.len() <= 1;
        let renaming = self
            .list_renaming()
            .map(|r| (Arc::clone(&r.name), (r.input.clone(), r.problem)));
        let (left, gap) = (self.measured.grid_left, self.measured.grid_gap);
        rows.iter()
            .map(|row| {
                let tiles: Vec<AnyElement> = (row.start..row.end.min(entries.len()))
                    .map(|ix| {
                        let entry = &entries[ix];
                        let k = ix - start;
                        let is_selected = self.selection.contains(&entry.name);
                        let is_cursor = cursor == Some(ix) && !(single && is_selected);
                        let rename_input = renaming
                            .as_ref()
                            .filter(|(name, _)| *name == entry.name)
                            .map(|(_, rename)| rename.clone());
                        let decor = self.decoration(k, entry, &marks);
                        let decor = self.hover_info.watch(Spot::List(ix), decor);
                        let play = self.play_mark(entry, decor.picture(), tile);
                        let shown = decor.name_text();
                        let tag = Self::tile_tag(&decor, tile.image);
                        let label = Self::tile_label(ix, entry, rename_input, shown, tag, cx);
                        let corner = self.corner_marks(ix, entry, &decor, None);
                        let check = self.tile_check(ix, is_selected, cx);
                        let drops = (self.drop_dir(ix), self.drop_program(ix, cx));
                        // Where an input method's composition shows (`list_ime.rs`).
                        let ime_anchor =
                            (focused && cursor == Some(ix)).then(|| self.ime_anchor_probe());

                        self.item_shell(ix, is_selected, is_cursor, focused, drops, cx)
                            .a11y_item(ix, is_selected, cursor == Some(ix), || {
                                self.item_a11y_label(entry, &decor)
                            })
                            .debug_selector(move || format!("tile-{ix}"))
                            .relative()
                            .group(Self::check_group(ix))
                            .w(tile.w)
                            .h(row_h)
                            .flex_none()
                            .flex()
                            .flex_col()
                            .items_center()
                            .pt(theme::s_4())
                            .px(theme::s_4())
                            .gap(theme::s_4())
                            .map(|tile| decor.dress(tile))
                            // Just copied: a flash under the tile's content.
                            .children(flash_at(flash.as_ref(), k).map(|s| copy_flash(s, true)))
                            .child(
                                div()
                                    .debug_selector(move || format!("tile-visual-{ix}"))
                                    .relative()
                                    .size(tile.image)
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(decor.visual(
                                        entry,
                                        tile.image,
                                        tile.icon,
                                        self.measured.ui_scale,
                                    ))
                                    .children(play)
                                    .children(Self::tile_holds(&decor)),
                            )
                            .child(label)
                            // Last: GPUI paints in order, so they cover the thumbnail (#746).
                            .children(check)
                            .children(corner)
                            .children(ime_anchor)
                            .into_any_element()
                    })
                    .collect();
                div()
                    .flex()
                    .pl(left)
                    .gap(gap)
                    .children(tiles)
                    .into_any_element()
            })
            .collect()
    }

    fn grid_list(&mut self, len: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        // The list's width as it was laid out last (the preview pane and the paper's margin left
        // out; the pane's width less the margin before the first layout).
        let laid_out = self.list_bounds.get().size.width;
        let width = if laid_out > px(0.) {
            laid_out
        } else {
            self.measured.pane_width - layout::paper_margin()
        };
        let tile = self.tile();
        let (cols, left, gap) = grid_columns(width - self.tag_corner_reserve(cx), tile.w);
        self.measured.grid_cols = cols;
        self.measured.grid_left = left;
        self.measured.grid_gap = gap;
        if std::mem::take(&mut self.icons.recenter)
            && let Some(ix) = self.cursor
        {
            self.scroll_to_index(ix, gpui::ScrollStrategy::Center);
        }
        // Grouped grid counts in cells (a header is one cell, a tile row several), see
        // explorer/groups.rs.
        let (count, item_h) = self.grid_groups().map_or_else(
            || (len.div_ceil(self.measured.grid_cols), tile.h),
            |g| (g.slots.len(), super::super::groups::slot_height(tile.h)),
        );
        let items = count + tail_items(item_h);
        self.measured.laid_items = items;
        let list = uniform_list(
            "grid",
            items,
            cx.processor(
                move |this, range: Range<usize>, _window, cx| match this.grid_groups() {
                    Some(groups) => this.render_grouped_grid(&groups, range, focused, cx),
                    None => this.render_grid_rows(range, focused, cx),
                },
            ),
        )
        .track_scroll(&self.scroll)
        // A sideways swipe is back or forward (#70), not a scroll down the list.
        .map(sideways_is_not_down)
        .pt(theme::s_4())
        .flex_1();
        self.with_scrollbar(list, &self.scroll)
    }

    /// Details list (also the last column of the column view); when grouped, headers and items are
    /// laid out together.
    fn details_list(&mut self, len: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let items = self.display_len(len) + tail_items(self.row_height());
        self.measured.laid_items = items;
        let list = uniform_list(
            "files",
            items,
            cx.processor(
                move |this, range: Range<usize>, _window, cx| {
                    let groups = this.groups();
                    if let Some(similar) = this.similar_row() {
                        let groups = groups.as_deref();
                        return this
                            .render_rows_around_similar(similar, groups, range, focused, cx);
                    }
                    if let Some(groups) = groups {
                        return this.render_grouped_rows(&groups, range, focused, cx);
                    }
                    this.render_rows(range, focused, cx)
                },
            ),
        )
        .track_scroll(&self.scroll)
        // A sideways swipe is back or forward (#70), not a scroll down the list.
        .map(sideways_is_not_down)
        // Rows start a little in from the sidebar, so a marquee started beside it starts in
        // empty space (#448).
        .pl(theme::list_inset())
        .pr(theme::s_8() + layout::list_gutter())
        .flex_1();
        self.with_scrollbars(list, &self.scroll)
    }

    /// [`Self::with_scrollbar`] for Details rows and search results: columns wider than the pane
    /// scroll sideways (the header along), like Explorer, with a scrollbar along the bottom. The
    /// list's right padding keeps [`layout::list_gutter()`] blank after the last column even then.
    fn with_scrollbars(
        &self,
        list: gpui::UniformList,
        handle: &gpui::UniformListScrollHandle,
    ) -> AnyElement {
        if self.measured.cols.is_none() {
            return self.with_scrollbar(list, handle);
        }
        let list =
            list.with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained);
        let base = handle.0.borrow().base_handle.clone();
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.with_scrollbar(list, handle))
            .child(crate::scrollbar::hscrollbar(
                base,
                Rc::clone(&self.hscrollbar_drag),
            ))
            .into_any_element()
    }

    /// List with an overlay scrollbar (drawn only when content exceeds one page).
    pub(super) fn with_scrollbar(
        &self,
        list: impl IntoElement,
        handle: &gpui::UniformListScrollHandle,
    ) -> AnyElement {
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(list)
            .child(crate::scrollbar::scrollbar(
                handle.0.borrow().base_handle.clone(),
                Rc::clone(&self.scrollbar_drag),
            ))
            // Where the items lit by a tag are (`tagging/places.rs`).
            .children(self.lit_marks().map(|marks| {
                crate::scrollbar::marks(handle.0.borrow().base_handle.clone(), marks)
            }))
            .into_any_element()
    }

    /// Empty state: large icon, one sentence, and what to do next. No match: also offers buttons to
    /// widen the scope (subfolders, this PC).
    pub(in crate::explorer) fn no_match_state(
        &self,
        title: String,
        hint: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon = svg()
            .path(Icon::Search.path())
            .size(theme::icon_empty())
            .text_color(theme::text_subtle())
            .into_any_element();
        let widen = if self.query.trim().is_empty() {
            None
        } else {
            self.widen_buttons(cx)
        };
        Self::empty_state_with(icon, title, hint, widen)
    }

    pub(in crate::explorer) fn empty_state(
        icon: AnyElement,
        title: String,
        hint: Option<String>,
    ) -> AnyElement {
        Self::empty_state_with(icon, title, hint, None)
    }

    fn empty_state_with(
        icon: AnyElement,
        title: String,
        hint: Option<String>,
        extra: Option<AnyElement>,
    ) -> AnyElement {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::s_8())
            .child(icon)
            .child(
                div()
                    .text_size(theme::fs_15())
                    .text_color(theme::text_muted())
                    .child(title),
            )
            .children(hint.map(|h| {
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(h)
            }))
            .children(extra)
            .into_any_element()
    }

    /// The shelf's list with nothing to list: what the shelf is for, unless it holds something the
    /// box's text leaves out or that is gone from its folder.
    fn empty_shelf_state(&self, cx: &mut Context<Self>) -> AnyElement {
        if crate::shelf::ShelfStore::global_ref(cx).is_some_and(|s| !s.shelf().is_empty()) {
            return self.no_match_state(t!("list.no_match").into_owned(), None, cx);
        }
        let icon = svg()
            .path(Icon::Shelf.path())
            .size(theme::icon_empty())
            .text_color(theme::text_subtle())
            .into_any_element();
        Self::empty_state(
            icon,
            t!("shelf.title").into_owned(),
            Some(t!("shelf.empty").into_owned()),
        )
    }

    /// A blank disc: nothing to list, and Arke doesn't burn (#470). File Explorer does.
    fn blank_disc_page(cx: &mut Context<Self>) -> AnyElement {
        Self::empty_state_with(
            kind_icon(FileKind::Folder, theme::icon_empty()),
            t!("list.blank_disc").into_owned(),
            Some(t!("list.blank_disc_hint").into_owned()),
            Some(
                div()
                    .mt(theme::s_8())
                    .child(outline_button(
                        "blank-disc-burn",
                        None,
                        t!("list.burn_in_explorer"),
                        cx.listener(|this, _: &ClickEvent, _, _| this.burn_in_file_explorer()),
                        cx,
                    ))
                    .into_any_element(),
            ),
        )
    }

    /// Location that failed to open: say where and why, with retry, go up and edit path.
    fn render_failed(
        &self,
        failed: &super::super::FailedNav,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = crate::place_names::folder_name(&failed.path);
        // A folder the user may get into (#1085) isn't a failure: a page of its own.
        if let Some(ErrorAction::GetAccess { asking, .. }) = &self.error_action {
            return self.render_access_page(&name, *asking, cx);
        }
        let has_parent = arke_core::path::parent(&failed.path).is_some();
        let login = matches!(self.error_action, Some(ErrorAction::Login(_)));
        let unlock = matches!(self.error_action, Some(ErrorAction::Unlock(_)));
        let first = outline_button(
            "failed-retry",
            Some(&self.failed_keys[0]),
            if login {
                t!("toast.login")
            } else if unlock {
                t!("toast.unlock")
            } else {
                t!("toast.retry")
            },
            cx.listener(|this, _: &ClickEvent, window, cx| {
                this.press_failed(0, window, cx);
            }),
            cx,
        )
        .into_any_element();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::s_8())
            .px(theme::s_32())
            .child(
                svg()
                    .path(Icon::Close.path())
                    .size(theme::s_24())
                    .text_color(theme::danger()),
            )
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .child(t!("list.failed_title", name = name).into_owned()),
            )
            .child(
                div()
                    .text_color(theme::text_muted())
                    .text_center()
                    .child(failed.reason.clone()),
            )
            .child(
                div()
                    .max_w_full()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .child(arke_core::path::shown_text(&failed.path)),
            )
            // The tab came back with a search, which waits for the folder (#1174).
            .children(self.search.kept.as_ref().map(|kept| {
                div()
                    .text_color(theme::text_muted())
                    .text_center()
                    .child(t!("list.search_waits", query = kept.text).into_owned())
            }))
            .child(self.failed_actions(first, has_parent, cx))
            .into_any_element()
    }

    /// The page of a folder the user may get into (#1085), as File Explorer asks: not an error
    /// but a permission to ask for. A lock on a tile, what is needed, what Continue does, and
    /// two buttons: Continue (with the UAC shield; greyed out while the system's prompt is up)
    /// and Retry. Up and Edit path are on the bar above already.
    fn render_access_page(&self, name: &str, asking: bool, cx: &mut Context<Self>) -> AnyElement {
        let tile = div()
            .size(theme::scaled_px(56.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_12())
            .bg(theme::card())
            .border_1()
            .border_color(theme::line())
            .shadow(theme::elev_1())
            .child(
                svg()
                    .path(Icon::Lock.path())
                    .size(theme::s_24())
                    .text_color(theme::text_muted()),
            );
        let continue_button =
            crate::components::Button::new("failed-retry", t!("list.access_continue").into_owned())
                .variant(crate::components::ButtonVariant::Primary)
                .uac_shield()
                .disabled(asking)
                .track_focus(&self.failed_keys[0])
                .key_stop()
                .selector("failed-get-access")
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.press_failed(0, window, cx);
                }))
                .into_div();
        let continue_button = Self::own_press(continue_button, cx);
        // Retry: the folder may open without it (its permissions changed elsewhere).
        let retry = div()
            .debug_selector(|| "failed-reload".to_owned())
            .child(outline_button(
                "failed-reload",
                Some(&self.failed_keys[3]),
                t!("toast.retry"),
                cx.listener(|this, _: &ClickEvent, w, cx| this.press_failed(3, w, cx)),
                cx,
            ));
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(theme::s_32())
            .child(tile)
            .child(
                div()
                    .mt(theme::s_16())
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .text_center()
                    .child(t!("list.access_title", name = name).into_owned()),
            )
            .child(
                div()
                    .debug_selector(|| "failed-access-note".to_owned())
                    .mt(theme::s_8())
                    .max_w(theme::scaled_px(400.))
                    .text_center()
                    .text_color(theme::text_muted())
                    .child(t!("list.access_body").into_owned()),
            )
            .child(
                div()
                    .mt(theme::s_20())
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(theme::s_8())
                    .key_context(FAILED_CONTEXT)
                    .on_action(cx.listener(|this, _: &FailedNext, window, cx| {
                        this.step_failed_page(true, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &FailedPrev, window, cx| {
                        this.step_failed_page(false, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &FailedPress, window, cx| {
                        this.press_focused_failed(window, cx);
                    }))
                    .child(continue_button)
                    .child(retry),
            )
            .into_any_element()
    }

    /// The buttons of the page of a folder that can't be opened, in one row: Retry (or Sign in,
    /// Unlock), Up, Edit path.
    fn failed_actions(
        &self,
        first: AnyElement,
        has_parent: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut others: Vec<AnyElement> = Vec::new();
        if matches!(self.error_action, Some(ErrorAction::BrokenDrive(_))) {
            // Format, beside Try again, on the page of a drive that can't be read (#1516).
            others.push(
                outline_button(
                    "failed-format",
                    Some(&self.failed_keys[3]),
                    t!("menu.format_drive"),
                    cx.listener(|this, _: &ClickEvent, w, cx| this.press_failed(3, w, cx)),
                    cx,
                )
                .into_any_element(),
            );
        }
        if has_parent {
            others.push(
                outline_button(
                    "failed-up",
                    Some(&self.failed_keys[1]),
                    crate::commands::with_key(t!("nav.up"), "go_up", cx),
                    cx.listener(|this, _: &ClickEvent, w, cx| this.press_failed(1, w, cx)),
                    cx,
                )
                .into_any_element(),
            );
        }
        others.push(
            outline_button(
                "failed-edit",
                Some(&self.failed_keys[2]),
                crate::commands::with_key(t!("list.failed_edit"), "focus_path_bar", cx),
                cx.listener(|this, _: &ClickEvent, w, cx| this.press_failed(2, w, cx)),
                cx,
            )
            .into_any_element(),
        );
        div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(theme::s_8())
            .mt(theme::s_8())
            .key_context(FAILED_CONTEXT)
            .on_action(cx.listener(|this, _: &FailedNext, window, cx| {
                this.step_failed_page(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FailedPrev, window, cx| {
                this.step_failed_page(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FailedPress, window, cx| {
                this.press_focused_failed(window, cx);
            }))
            .child(first)
            .children(others)
            .into_any_element()
    }

    /// Empty subfolder search: what typing will search.
    fn search_prompt(&self) -> String {
        self.search_in_name().map_or_else(
            || t!("list.search_prompt").into_owned(),
            |name| t!("list.search_in_prompt", name = name).into_owned(),
        )
    }

    /// Thumbnails or system icons for visible search hits, each loaded from its own parent folder.
    fn search_media_for(
        &mut self,
        results: &arke_core::SearchResults,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        let thumb_px = self.display.show_thumbnails.then(|| self.thumbnail_px());
        let icon_px =
            crate::media::icon_source_px(f32::from(self.tile().icon), self.measured.ui_scale);
        let key = |ix: usize, cx: &mut Context<Self>| {
            let hit = results.hits.get(ix)?;
            let full = results.root.join(&*hit.rel);
            let dir = full.parent().unwrap_or(&results.root);
            let allowed = self.media_ok(dir, cx);
            if allowed {
                MediaKey::sized(dir, &hit.entry, thumb_px)
            } else {
                MediaKey::unread(dir, &hit.entry, thumb_px.is_some())
            }
            .map(|k| k.with_icon_px(icon_px))
        };
        let mut keys: Vec<Option<MediaKey>> = Vec::with_capacity(range.len());
        for ix in range.clone() {
            keys.push(key(ix, cx));
        }
        let prefetch_end = (range.end + range.len()).min(results.hits.len());
        let prefetch_start = range.start.saturating_sub(range.len());
        let mut wanted: Vec<MediaKey> = keys.iter().flatten().cloned().collect();
        for ix in range.end..prefetch_end {
            if let Some(k) = key(ix, cx) {
                wanted.push(k);
            }
        }
        for ix in (prefetch_start..range.start).rev() {
            if let Some(k) = key(ix, cx) {
                wanted.push(k);
            }
        }
        let view = cx.entity_id();
        self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = self.media.read(cx);
        keys.iter()
            .map(|k| k.as_ref().and_then(|k| media.picture(k)))
            .collect()
    }

    /// Grid view for search results (when Icons or Photos layout is selected).
    fn search_grid_list(&mut self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let len = self.search.results.as_ref().map_or(0, |r| r.hits.len());
        let laid_out = self.list_bounds.get().size.width;
        let width = if laid_out > px(0.) {
            laid_out
        } else {
            self.measured.pane_width - layout::paper_margin()
        };
        let tile = self.tile();
        let (cols, left, gap) = grid_columns(width, tile.w);
        self.measured.grid_cols = cols;
        self.measured.grid_left = left;
        self.measured.grid_gap = gap;
        let count = len.div_ceil(cols);
        let items = count + tail_items(tile.h);
        self.measured.laid_items = items;
        let list = uniform_list(
            "search-grid",
            items,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                this.render_search_grid_rows(range, focused, cx)
            }),
        )
        .track_scroll(&self.search.scroll)
        .map(sideways_is_not_down)
        .pt(theme::s_4())
        .flex_1();
        self.with_scrollbar(list, &self.search.scroll)
    }

    fn render_search_grid_rows(
        &mut self,
        rows: Range<usize>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(results) = self.search.results.clone() else {
            return Vec::new();
        };
        let len = results.hits.len();
        let cols = self.measured.grid_cols.max(1);
        let row_ranges: Vec<Range<usize>> = rows
            .map(|r| (r * cols).min(len)..((r + 1) * cols).min(len))
            .collect();
        let start = row_ranges.first().map_or(0, |r| r.start).min(len);
        let end = row_ranges.last().map_or(0, |r| r.end).min(len).max(start);
        let images = self.search_media_for(&results, start..end, cx);
        let marks = Marks {
            images,
            ..Marks::default()
        };
        let cursor = self.search.cursor;
        let single = self.search_selected_count() <= 1;
        let tile = self.tile();
        let (left, gap) = (self.measured.grid_left, self.measured.grid_gap);
        let shell = Arc::clone(&self.services.shell);
        let base = self.search_in_name().map(PathBuf::from);
        row_ranges
            .into_iter()
            .map(|row| {
                let tiles: Vec<AnyElement> = (row.start..row.end.min(len))
                    .map(|ix| {
                        let hit = &results.hits[ix];
                        let entry = &hit.entry;
                        let k = ix - start;
                        let is_selected = self.hit_selected(ix, hit);
                        let is_cursor = cursor == Some(ix) && !(single && is_selected);
                        let decor = self.decoration(k, entry, &marks);
                        let play = self.play_mark(entry, decor.picture(), tile);
                        let drops = (self.drop_dir(ix), self.drop_program(ix, cx));
                        let location = hit_location(base.as_deref(), hit);
                        let label = div()
                            .debug_selector({
                                let name = Arc::clone(&entry.name);
                                move || format!("name:{name}")
                            })
                            .w_full()
                            .text_center()
                            .line_clamp(2)
                            .text_ellipsis()
                            .text_size(theme::fs_12())
                            .child(decor.name());
                        self.item_shell(ix, is_selected, is_cursor, focused, drops, cx)
                            .a11y_item(ix, is_selected, cursor == Some(ix), || {
                                let modified = entry.modified.map(|t| shell.format_time(t));
                                let content = hit.snippet.as_deref().map(|line| {
                                    t!("search.content_match", line = line).into_owned()
                                });
                                crate::a11y::item_label(
                                    &entry.name,
                                    &[
                                        content.as_deref().unwrap_or_default(),
                                        location.as_str(),
                                        modified.as_deref().unwrap_or_default(),
                                    ],
                                )
                            })
                            .relative()
                            .group(Self::check_group(ix))
                            .w(tile.w)
                            .h(tile.h)
                            .flex_none()
                            .flex()
                            .flex_col()
                            .items_center()
                            .pt(theme::s_4())
                            .px(theme::s_4())
                            .gap(theme::s_4())
                            .map(|d| decor.dress(d))
                            .child(
                                div()
                                    .debug_selector(move || format!("search-tile-visual-{ix}"))
                                    .relative()
                                    .size(tile.image)
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(decor.visual(
                                        entry,
                                        tile.image,
                                        tile.icon,
                                        self.measured.ui_scale,
                                    ))
                                    .children(play),
                            )
                            .child(label)
                            .into_any_element()
                    })
                    .collect();
                div()
                    .flex()
                    .pl(left)
                    .gap(gap)
                    .children(tiles)
                    .into_any_element()
            })
            .collect()
    }

    fn render_search_rows(
        &mut self,
        range: Range<usize>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(results) = self.search.results.clone() else {
            return Vec::new();
        };
        // "Search in this folder": locations start at that folder, below the folder shown.
        let base = self.search_in_name().map(PathBuf::from);
        // "Similar results" (#396) is a row between hits, not a hit.
        let similar = self.similar_row();
        let at = similar.map(|(at, _)| at);
        // The hits on screen, as entries named by their path as the rows of expanded folders are:
        // they are looked up and drawn like those.
        let entries: Vec<Entry> = range
            .clone()
            .filter_map(|row| results.hits.get(hit_at_row(row, at)?))
            .map(|hit| rel_entry(hit))
            .collect();
        let marks = self.hit_marks(&results.root, &entries, cx);
        let mut drawn = entries.iter().enumerate();
        let mut rows = Vec::with_capacity(range.len());
        for row in range {
            match hit_at_row(row, at) {
                None => {
                    if let Some((_, kind)) = similar {
                        rows.push(self.similar_row_element(row, kind, None, focused, cx));
                    }
                }
                Some(ix) => {
                    if let Some((hit, (k, entry))) = results.hits.get(ix).zip(drawn.next()) {
                        let decor = self.decoration(k, entry, &marks);
                        let decor = self.hover_info.watch(Spot::List(ix), decor);
                        rows.push(self.search_row(ix, hit, &decor, base.as_deref(), focused, cx));
                    }
                }
            }
        }
        rows
    }

    /// One search hit's row (`ix` in the hits).
    fn search_row(
        &self,
        ix: usize,
        hit: &SearchHit,
        decor: &Decoration,
        base: Option<&Path>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &hit.entry;
        let cursor = self.search.cursor;
        let name = decor.name();
        let location = hit_location(base, hit);
        let rename = self
            .renaming
            .as_ref()
            .filter(|renaming| renaming.name == hit.rel)
            .map(|renaming| (renaming.input.clone(), renaming.problem));
        let snippet = hit.snippet.clone().filter(|_| rename.is_none());
        let is_selected = self.hit_selected(ix, hit);
        // As in a folder's rows: no ring when the cursor is the only selected item.
        let is_cursor = cursor == Some(ix) && !(is_selected && self.search_selected_count() <= 1);
        let check = self
            .display
            .show_checkboxes
            .then(|| self.item_checkbox(ix, is_selected, cx));
        self.row_shell(ix, is_selected, is_cursor, focused, cx)
            .a11y_item(ix, is_selected, cursor == Some(ix), || {
                self.row_a11y_label(&name, entry, decor, Some((hit, location.as_str())))
            })
            .map(|row| decor.dress(row))
            // The Name column, as wide as the header's. A content match shows its line
            // after the name.
            .child(
                self.name_block()
                    .children(check)
                    .child(decor.visual(
                        entry,
                        theme::icon(),
                        theme::icon(),
                        self.measured.ui_scale,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(theme::s_12())
                            .map(|d| match rename {
                                // Over the content match too, which comes back with the name.
                                Some(rename) => d.child(name_cell(
                                    entry,
                                    Some(rename),
                                    SharedString::default(),
                                    RenamePlace::Row,
                                    None,
                                    rename_box_h(self.row_height()),
                                    None,
                                )),
                                None => d
                                    .child(
                                        div()
                                            .debug_selector({
                                                let name = Arc::clone(&entry.name);
                                                move || format!("name:{name}")
                                            })
                                            .when(hit.snippet.is_some(), |d| {
                                                d.flex_none()
                                                    .max_w(crate::theme::width_for_text(240.))
                                            })
                                            .min_w_0()
                                            .truncate()
                                            .child(decor.name_text())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _: &MouseDownEvent, _, _| {
                                                    this.on_name_pressed(ix);
                                                }),
                                            ),
                                    )
                                    .children(Self::row_tags(decor, false, cx)),
                            })
                            .children(snippet.map(|line| {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(theme::fs_12())
                                    .text_color(theme::text_muted())
                                    .child(SharedString::from(line))
                            }))
                            // At the end of the column, where Details has it.
                            .children(states_together(decor, ix).map(gpui::Styled::ml_auto)),
                    ),
            )
            .child(Self::location_cell(ix, &hit.rel, location, cx))
            .child(
                date_cell(
                    self.date_text(entry.modified, true),
                    crate::prefs::modified_width(),
                )
                .debug_selector({
                    let rel = Arc::clone(&hit.rel);
                    move || format!("date:{rel}")
                }),
            )
            .child(size_cell(entry, self.hit_size(hit), crate::prefs::size_width()))
            .into_any_element()
    }

    /// A search hit's Location. A double-click on it opens the folder with the hit selected
    /// (#398), so it looks like a link under the pointer, as the preview pane's Location does.
    fn location_cell(
        ix: usize,
        rel: &Arc<str>,
        location: String,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let rel = Arc::clone(rel);
        location_box(crate::prefs::width(crate::prefs::Col::Location))
            .debug_selector(move || format!("location:{rel}"))
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()).underline())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, _| this.on_location_pressed(ix)),
            )
            .child(location)
    }

    /// List content: rows, tiles, search results, or the empty/loading state.
    #[expect(clippy::too_many_lines, reason = "one match over every list state")]
    fn list_body(&mut self, focused: bool, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let message = |text: SharedString| {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_subtle())
                .child(text)
                .into_any_element()
        };
        if self.search.global
            && let Some(placeholder) = self.computer_placeholder(cx)
        {
            return placeholder;
        }
        if self.search.mode {
            match &self.search.results {
                Some(r) if self.shows_shelf() && r.hits.is_empty() && !r.searching => {
                    self.empty_shelf_state(cx)
                }
                _ if self.nothing_to_search() && !self.shows_shelf() => {
                    message(self.search_prompt().into())
                }
                // Not even the folder searched could be listed: that nothing matches would be
                // wrong (#1174).
                Some(r) if r.hits.is_empty() && !r.searching && r.errors > 0 && r.scanned == 0 => {
                    let name = self
                        .search_in_name()
                        .unwrap_or_else(|| self.folder_title().to_string());
                    self.no_match_state(
                        t!("list.search_failed", name = name).into_owned(),
                        Some(t!("list.search_failed_hint").into_owned()),
                        cx,
                    )
                }
                Some(r) if r.hits.is_empty() && !r.searching => {
                    self.no_match_state(t!("list.no_match").into_owned(), None, cx)
                }
                Some(_) if self.search_grid_active() => self.search_grid_list(focused, cx),
                Some(_) => {
                    let items = self.search_row_count();
                    self.measured.laid_items = items;
                    let list = uniform_list(
                        "search-results",
                        items,
                        cx.processor(move |this, range: Range<usize>, _window, cx| {
                            this.render_search_rows(range, focused, cx)
                        }),
                    )
                    .track_scroll(&self.search.scroll)
                    // A sideways swipe is back or forward (#70), not a scroll down the list.
                    .map(sideways_is_not_down)
                    .pl(theme::list_inset())
                    .pr(theme::s_8() + layout::list_gutter())
                    .flex_1();
                    self.with_scrollbars(list, &self.search.scroll)
                }
                None => message(t!("list.searching").to_string().into()),
            }
        } else {
            let view_len = self.view().map(|v| v.len());
            let body = match &self.model {
                _ if self.blank_disc.is_some() && view_len.unwrap_or(0) == 0 => {
                    Self::blank_disc_page(cx)
                }
                _ if self.show_loading => message(t!("info.loading").to_string().into()),
                Some(_) if view_len == Some(0) && self.content_searching() => {
                    message(t!("list.searching_contents").to_string().into())
                }
                Some(_) if view_len == Some(0) && self.is_filtering() => self.no_match_state(
                    t!("list.no_filter_match").into_owned(),
                    Some(t!("list.no_filter_hint").into_owned()),
                    cx,
                ),
                // A server without (visible) shares takes no new folders.
                Some(model)
                    if view_len == Some(0) && model.complete && lists_shares(Some(&model.path)) =>
                {
                    Self::empty_state(
                        crate::assets::tinted(
                            Icon::NetDrive,
                            theme::icon_empty(),
                            theme::text_subtle(),
                        ),
                        t!("list.no_shares").into_owned(),
                        None,
                    )
                }
                Some(model) if view_len == Some(0) && model.complete && in_archive(&model.path) => {
                    let (title, hint) = self.empty_archive_texts(cx);
                    let glyph = crate::assets::folder_glyph(&model.path);
                    let size = theme::icon_empty();
                    let icon =
                        crate::assets::place_visual(&model.path, glyph, size, theme::text_subtle());
                    Self::empty_state(icon, title, hint)
                }
                Some(model) if view_len == Some(0) && model.complete => Self::empty_state(
                    kind_icon(FileKind::Folder, theme::icon_empty()),
                    t!("list.empty").into_owned(),
                    Some(super::super::facts::empty_hint(cx)),
                ),
                Some(_) if view_len == Some(0) => message(t!("info.loading").to_string().into()),
                Some(_) if self.view_mode == ViewMode::Photos => {
                    let wall = self.photos_list(focused, cx);
                    self.with_similar_below(wall, focused, cx)
                }
                Some(_) if self.view_mode == ViewMode::Icons => {
                    self.grid_list(view_len.unwrap_or(0), focused, cx)
                }
                Some(_) if self.view_mode == ViewMode::List => {
                    let list = self.flow_list(view_len.unwrap_or(0), focused, window, cx);
                    self.with_similar_below(list, focused, cx)
                }
                Some(_) => self.details_list(view_len.unwrap_or(0), focused, cx),
                None if self.failed.is_some() => match &self.failed {
                    Some(failed) => self.render_failed(failed, cx),
                    None => message(t!("list.cannot_show").to_string().into()),
                },
                None if self.error.is_some() => message(t!("list.cannot_show").to_string().into()),
                None => message(t!("info.loading").to_string().into()),
            };
            // The levels above stay beside whatever the folder has to say, too: that it is empty,
            // or that nothing matches.
            if self.model.is_some() && self.columns_active() {
                self.render_strip(body, cx)
            } else {
                body
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the list's key actions, one line each, then its parts"
    )]
    pub(super) fn render_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = self.list_focus.is_focused(window);
        self.measured.ui_scale = window.scale_factor();
        let body = self.list_body(focused, window, cx);
        let count = if self.search.mode {
            self.search.results.as_ref().map_or(0, |r| r.hits.len())
        } else {
            self.view().map_or(0, |v| v.len())
        };
        // A refresh just landed: the list fades back in from blank (#612), styled in place.
        self.refresh_flash
            .list(div(), window)
            .id("file-list")
            .debug_selector(|| "file-list".to_owned())
            .a11y_list(|| self.list_a11y_label(), count)
            .key_context("FileList")
            .track_focus(&self.list_focus)
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pb(theme::s_8())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.list_focus, cx);
                    // Double click on empty space goes up (setting, off by default); presses on
                    // items are handled by the row.
                    let up = this.press.twice_on_empty(is_double_click(e.click_count))
                        && crate::settings::SettingsStore::global(cx)
                            .read(cx)
                            .settings
                            .double_click_up;
                    if up {
                        this.marquee = None;
                        this.go_up(&GoUp, window, cx);
                        return;
                    }
                    this.on_list_left_down(e, cx);
                }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_list_right_down))
            // Not among search results, as in File Explorer: they come from many folders, and a
            // drop on one went to the folder that was searched.
            .when_some(
                self.current_path()
                    .filter(|_| !self.search.mode)
                    .map(Path::to_path_buf),
                |d, here| accept_drops_into(d, here, cx),
            )
            .on_action(cx.listener(Self::open_context_menu_action))
            .on_action(cx.listener(Self::open_extended_context_menu_action))
            .on_key_down(cx.listener(Self::on_list_key_down))
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_page_up))
            .on_action(cx.listener(Self::select_page_down))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::extend_prev))
            .on_action(cx.listener(Self::extend_next))
            .on_action(cx.listener(Self::extend_left))
            .on_action(cx.listener(Self::extend_right))
            .on_action(cx.listener(Self::extend_page_up))
            .on_action(cx.listener(Self::extend_page_down))
            .on_action(cx.listener(Self::extend_first))
            .on_action(cx.listener(Self::extend_last))
            .on_action(cx.listener(Self::cursor_prev))
            .on_action(cx.listener(Self::cursor_next))
            .on_action(cx.listener(Self::cursor_left))
            .on_action(cx.listener(Self::cursor_right))
            .on_action(cx.listener(Self::cursor_first))
            .on_action(cx.listener(Self::cursor_last))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::invert_selection))
            .on_action(cx.listener(Self::toggle_cursor))
            .on_action(cx.listener(Self::space_preview_action))
            .on_action(cx.listener(Self::escape))
            .on_action(once(cx.listener(Self::open_selected)))
            .on_action(once(cx.listener(Self::open_in_new_tab)))
            .on_action(once(cx.listener(Self::open_in_split)))
            .on_action(once(cx.listener(Self::show_properties)))
            .on_action(once(cx.listener(Self::open_location)))
            .on_action(cx.listener(Self::move_left))
            .on_action(cx.listener(Self::move_right))
            .on_action(cx.listener(|this, _: &super::super::LookZoomIn, window, cx| {
                this.look_zoom_key(Some(1), window, cx);
            }))
            .on_action(cx.listener(|this, _: &super::super::LookZoomOut, window, cx| {
                this.look_zoom_key(Some(-1), window, cx);
            }))
            .on_action(cx.listener(|this, _: &super::super::LookZoomReset, window, cx| {
                this.look_zoom_key(None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &super::super::LookOpenWith, _, cx| {
                this.look_open_with_key(cx);
            }))
            .child(body)
            .children(self.render_marquee(cx))
            // A drag resting near the top or bottom scrolls the list; near either side in the
            // List view, which scrolls sideways.
            .children(super::super::dnd::edge_scroller(
                self.marquee_list().0.borrow().base_handle.clone(),
                if self.flow_active() {
                    super::super::dnd::ScrollAxis::Horizontal
                } else {
                    super::super::dnd::ScrollAxis::Vertical
                },
                cx,
            ))
            .child(Self::render_zoom_capture(cx))
            // Input method text for the type-ahead, and what is being composed.
            .children(self.render_list_ime(focused, cx))
    }
}

/// The marks of an item's states, side by side at the end of its name ([`Decoration::state_badges`]).
fn states_together(decor: &Decoration, ix: usize) -> Option<gpui::Div> {
    let mut states = decor.state_badges(ix).peekable();
    states.peek().is_some().then(|| {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .children(states)
    })
}

/// Blank between a row's name and what comes after it in the Name column.
fn states_gap() -> Pixels {
    theme::s_12()
}

/// What `count` states ([`states_together`]) take after a name in the Name column, with the
/// blank before them.
pub(super) fn states_width(count: usize) -> Pixels {
    if count == 0 {
        return Pixels::ZERO;
    }
    states_gap() + theme::icon() * count as f32 + theme::s_4() * (count - 1) as f32
}

/// Outlined button ("Retry", "Up" on the error screen). With `focus` the keyboard can be put on
/// it; Space and Enter press it.
fn outline_button(
    id: &'static str,
    focus: Option<&FocusHandle>,
    label: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &mut Context<Explorer>,
) -> impl IntoElement {
    let button = crate::components::Button::new(id, label.to_string());
    let button = match focus {
        Some(focus) => button.track_focus(focus).key_stop(),
        None => button,
    }
    .into_div()
    .on_click(on_click);
    Explorer::own_press(button, cx)
}

/// Scrolls the list only along the axis of the gesture: a sideways swipe on a touchpad is back
/// or forward (#70), and without this GPUI turns it into a scroll down a list that only scrolls
/// vertically.
pub(in crate::explorer) fn sideways_is_not_down(mut list: gpui::UniformList) -> gpui::UniformList {
    list.style().restrict_scroll_to_axis = Some(true);
    list
}

/// The copy flash's serial for the `k`th item drawn, if it is one of the items just copied
/// ([`Explorer::copy_flash_flags`]).
pub(super) fn flash_at(flash: Option<&(u64, Vec<bool>)>, k: usize) -> Option<u64> {
    let (serial, flags) = flash?;
    flags.get(k).copied().unwrap_or(false).then_some(*serial)
}
