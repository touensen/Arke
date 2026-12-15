//! The file list: rows in Details, tiles in the icon views, search results, and what shows
//! instead of a list (empty folder, no match, a failed listing), with its scrollbars.

use rust_i18n::t;
use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use arke_core::filetype::{FileKind, file_kind, maybe_transport_stream};
use arke_core::format::format_size;
use arke_core::path::NameError;
use arke_core::{Entry, NavKind};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FocusHandle, KeyBinding, MouseButton,
    MouseDownEvent, Pixels, RenderImage, SharedString, Window, div, prelude::*, px, svg,
    uniform_list,
};

use super::super::drop_policy::Role;
use super::super::layout;
use super::super::{
    DragPreview, DraggedFiles, DropPlace, ErrorAction, Explorer, GoUp, Look, ViewMode,
};
use super::accept_drops_into;
use super::cells::{
    KnownHere, NamePress, cloud_badge, copy_flash, date_cell, entry_visual, folder_with_pictures,
    hit_location, kind_icon, listed_visual, lists_shares, location_box, name_cell, names_in,
    rename_box_h, row_wash, size_cell, video_badge,
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::media::MediaKey;
use crate::press_guard::is_double_click;
use crate::shell::KnownFolder;
use crate::text_input::TextInput;
use crate::theme;

/// Empty space after the last row (about three rows) so a long, fully scrolled list still has room
/// to right-click for the folder menu, click to deselect, or drop files into the folder.
///
/// It's added as blank trailing list items (see [`tail_items`]), not as bottom padding:
/// `uniform_list` only draws rows inside its padded area, so padding would leave a blank band at
/// the bottom of the list at every scroll position, not just after the last row.
fn list_tail() -> gpui::Pixels {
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

/// Scrollbar width (subtracted when computing grid columns)
fn scrollbar_gutter() -> gpui::Pixels {
    crate::theme::scaled_px(12.)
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
        let Some(failed) = &self.failed else {
            return Vec::new();
        };
        let [action, up, edit] = &self.failed_keys;
        let mut out = vec![action.clone()];
        if arke_core::path::parent(&failed.path).is_some() {
            out.push(up.clone());
        }
        out.push(edit.clone());
        out
    }

    /// What that page's button `ix` does (0 Retry or Sign in, 1 Up, 2 Edit path), clicked or
    /// pressed from the keyboard.
    fn press_failed(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        match ix {
            0 if self.error_action.is_some() => self.run_error_action(window, cx),
            0 => {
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
    /// Screen reader name of an item: name, type, size and date modified, and where a link
    /// points while the Link target column shows it.
    pub(super) fn item_a11y_label(&self, entry: &Entry) -> String {
        use super::super::sizes::FolderSize;
        let size = if entry.is_dir_like() {
            match self.folder_size(&entry.name) {
                FolderSize::Known { bytes, .. } => format_size(bytes),
                FolderSize::Computing | FolderSize::Unknown => String::new(),
            }
        } else {
            format_size(entry.size)
        };
        let modified = entry
            .modified
            .map_or_default(|t| self.services.shell.format_time(t));
        // As it is shown: a folder's localized name (#370), no extension while they are hidden
        // (#880).
        let name = self.shown_name_of(entry);
        let target = self
            .link_target_text(entry)
            .map_or_default(|target| target.to_string());
        let dimensions = self
            .dimensions_read(entry)
            .map_or_default(|text| text.to_string());
        crate::a11y::item_label(
            &name,
            &[
                &arke_core::format::type_label(entry),
                &size,
                &modified,
                &target,
                &dimensions,
            ],
        )
    }

    /// Screen reader name of the file list: the folder shown, or the search.
    fn list_a11y_label(&self) -> String {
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
        self.display_path().map_or_default(|p| {
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
    }

    fn row_shell(
        &self,
        ix: usize,
        is_selected: bool,
        is_cursor: bool,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // A program opens files dropped on it; it isn't a file inside an expanded folder then.
        let program = self.drop_program(ix);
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
        );
        // The row's wash draws the highlight of a folder or program row; a file inside an expanded
        // folder passes drops to that folder and isn't highlighted itself.
        let place = match program {
            Some(program) => {
                let look = drop_ok.map_or(Look::Not, Look::Told);
                Some(DropPlace::program(program, Self::drop_tab(cx)).look(look))
            }
            None => drop_dir.map(|(dir, _)| {
                let look = drop_ok.map_or(Look::Not, Look::Told);
                DropPlace::folder(dir, Role::ListRow, Self::drop_tab(cx)).look(look)
            }),
        };
        // While a marquee drawn from this row's blank space is under way, the row drags nothing.
        Self::item_events_dragging(ix, place, self.row_drags(ix), cx)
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
    /// target drawn on the tile itself. `program`: it is a program that opens files dropped on it
    /// ([`Self::drop_program`]).
    fn item_shell(
        ix: usize,
        is_selected: bool,
        is_cursor: bool,
        focused: bool,
        (drop_dir, program): (Option<(PathBuf, bool)>, Option<PathBuf>),
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // A folder or program tile is highlighted itself; a file inside an expanded folder isn't.
        let place = match program {
            Some(program) => Some(DropPlace::program(program, Self::drop_tab(cx))),
            None => drop_dir.map(|(dir, own)| {
                let look = if own { Look::Itself } else { Look::Not };
                DropPlace::folder(dir, Role::Tile, Self::drop_tab(cx)).look(look)
            }),
        };
        Self::item_events(ix, place, cx)
            .rounded(theme::r_8())
            .border_1()
            .border_color(if is_cursor && focused {
                theme::signal_line()
            } else {
                theme::clear()
            })
            .when(is_selected, |d| d.bg(theme::list_selection(focused)))
            .when(!is_selected, |d| d.hover(|s| s.bg(theme::wash())))
    }

    /// The tab whose list runs the drops on this list's places, and their countdowns.
    pub(in crate::explorer) fn drop_tab(cx: &Context<Self>) -> crate::spring::Target {
        crate::spring::Target::Explorer(cx.entity().downgrade())
    }

    /// Shared by rows and tiles: mouse events, dragging and drops. `place` is the folder the item
    /// takes drops into, if any.
    pub(super) fn item_events(
        ix: usize,
        place: Option<DropPlace>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        Self::item_events_dragging(ix, place, true, cx)
    }

    /// [`Self::item_events`], dragging the item on a press and move only if `drags`.
    fn item_events_dragging(
        ix: usize,
        place: Option<DropPlace>,
        drags: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let source = cx.entity().downgrade();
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
            }))
            .on_hover(cx.listener(move |this, hovered: &bool, _, _| {
                if !*hovered {
                    this.on_row_pointer_left(ix);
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
    /// columns out of line. `cloud`: whether the folder is in a sync root, and the item's state.
    fn name_column(
        &self,
        ix: usize,
        entry: &Entry,
        rename_input: Option<(Entity<TextInput>, Option<NameError>)>,
        (in_cloud, sync): (bool, Option<arke_core::entry::CloudSync>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let press: NamePress =
            Box::new(cx.listener(move |this, _: &gpui::MouseDownEvent, _, _| {
                this.on_name_pressed(ix);
            }));
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .child(name_cell(
                entry,
                rename_input,
                self.shown_name_of(entry),
                true,
                Some(press),
                rename_box_h(self.row_height()),
            ))
            .children(super::super::compare::compare_badge(
                self.compare_mark(&entry.name),
            ))
            .children(cloud_badge(ix, entry, in_cloud, sync))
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

    /// `tips`: which of the rows get a tooltip with their whole name (column view names cut off).
    pub(in crate::explorer) fn render_rows(
        &mut self,
        range: Range<usize>,
        focused: bool,
        tips: &[bool],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let started = Instant::now();
        let Some(entries) = self.view() else {
            return Vec::new();
        };
        let cursor = self.cursor;
        let in_cloud = self.current_path().is_some_and(|p| self.in_cloud(p));
        let sync = self.cloud.snapshot();
        let shares = lists_shares(self.current_path());
        // Skip the cursor ring when the only selected item is the cursor, to avoid doubling the
        // selection background.
        let single = self.selection.len() <= 1;
        let visible = names_in(&entries, range.clone());
        let cut = self.cut_flags(&visible, cx);
        let flash = self.copy_flash_flags(&visible, cx);
        let images = self.media_for(&entries, range.clone(), false, cx);
        let known = self.known_folders(self.current_path(), &entries, range.clone(), cx);
        let renaming = self
            .renaming
            .as_ref()
            .map(|r| (Arc::clone(&r.name), (r.input.clone(), r.problem)));
        let columns = self.columns_active();
        let rows = range
            .filter_map(|ix| entries.get(ix).map(|entry| (ix, entry)))
            .enumerate()
            .map(|(k, (ix, entry))| {
                let image = images.get(k).cloned().flatten();
                let is_cut = cut.get(k).copied().unwrap_or(false);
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
                    .when(tips.get(k).copied().unwrap_or(false), |d| {
                        d.tooltip(crate::workspace::tooltip(SharedString::from(&*entry.name)))
                    })
                    .a11y_item(ix, is_selected, cursor == Some(ix), || {
                        self.item_a11y_label(entry)
                    })
                    .map(|row| self.tree_a11y(ix, entry, row, cx))
                    .text_color(if entry.is_hidden() {
                        theme::text_subtle()
                    } else {
                        theme::text()
                    })
                    // Cut items pending paste are drawn semi-transparent, like Explorer.
                    .when(is_cut, |d| d.opacity(0.5))
                    // Just copied: a flash over the row's wash, under its content.
                    .children(copied.map(|serial| copy_flash(serial, false)))
                    .child(
                        self.name_block()
                            .children(check)
                            .child(self.tree_lead(
                                ix,
                                entry,
                                listed_visual(
                                    shares,
                                    entry,
                                    known.get(k).copied().flatten(),
                                    image,
                                    theme::icon(),
                                    theme::icon(),
                                    self.measured.ui_scale,
                                ),
                                cx,
                            ))
                            .child(self.name_column(
                                ix,
                                entry,
                                rename_input,
                                (in_cloud, sync.get(&entry.name).copied()),
                                cx,
                            )),
                    )
                    .when(columns, |d| d.children(Self::column_row_tail(entry)))
                    .when(!columns, |d| {
                        d.children(self.detail_cells(entry))
                    })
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
    ) -> Vec<Option<Arc<RenderImage>>> {
        self.folder_sizes_shown(entries, range.clone(), cx);
        self.cloud_items_shown(entries, range.clone(), cx);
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
        let known = folder_px.map(|_| KnownHere::new(&dir, &self.places));
        // System icons come at the size they are drawn at, so they map 1:1 onto screen pixels.
        let icon_px = crate::media::icon_source_px(
            f32::from(if thumbnails {
                self.tile().icon
            } else {
                theme::icon()
            }),
            self.measured.ui_scale,
        );
        let key = |ix: usize| {
            entries.get(ix).and_then(|e| {
                if allowed {
                    folder_px
                        .filter(|_| known.as_ref().is_none_or(|here| here.of(e).is_none()))
                        .and_then(|px| MediaKey::folder_pictures(&dir, e, px))
                        .or_else(|| MediaKey::sized(&dir, e, thumb_px))
                } else {
                    MediaKey::unread(&dir, e, thumb_px.is_some())
                }
                .map(|k| k.with_icon_px(icon_px))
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
            .map(|k| k.as_ref().and_then(|k| media.get_or_nearby(k)))
            .collect()
    }

    /// Which of the items in `range` of `dir`'s listing are known folders (Desktop, Downloads...),
    /// drawn with Arke's icon for them (#915): the current user's, by path wherever they are
    /// ([`KnownHere`]), and others (another profile's, an old install's) by what their
    /// `desktop.ini` says, which the media cache read when it looked for their custom icon.
    /// Reads nothing itself; empty when none is known.
    pub(in crate::explorer) fn known_folders(
        &self,
        dir: Option<&Path>,
        entries: &[Entry],
        range: Range<usize>,
        cx: &App,
    ) -> Vec<Option<KnownFolder>> {
        let Some(dir) = dir else {
            return Vec::new();
        };
        let here = KnownHere::new(dir, &self.places);
        let media = self.media.read(cx);
        let by_ini = media.knows_folders();
        if here.is_empty() && !by_ini {
            return Vec::new();
        }
        range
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
                media.known_folder(&dir.join(&*entry.name))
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
        self.render_tile_rows(rows, focused, cx)
    }

    /// Rows of grid tiles: each row is a contiguous run of items (when grouped, a group's last row
    /// may be partial).
    /// A tile's name (two lines at most), or its rename box.
    fn tile_label(
        &self,
        ix: usize,
        entry: &Entry,
        rename_input: Option<(Entity<TextInput>, Option<NameError>)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match rename_input {
            Some(rename) => name_cell(
                entry,
                Some(rename),
                SharedString::default(),
                false,
                None,
                theme::s_24(),
            ),
            None => div()
                .debug_selector({
                    let name = Arc::clone(&entry.name);
                    move || format!("name:{name}")
                })
                .w_full()
                .text_center()
                .line_clamp(2)
                // Two lines can't fit (long name with no break points): ellipsize the second line
                // rather than clipping the sides.
                .text_ellipsis()
                .text_size(theme::fs_12())
                .child(self.shown_name_of(entry))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &gpui::MouseDownEvent, _, _| {
                        this.on_name_pressed(ix);
                    }),
                )
                .into_any_element(),
        }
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

    /// The play mark on a video's frame, so it isn't taken for a photo (#481).
    fn play_mark(
        &self,
        entry: &Entry,
        image: Option<&RenderImage>,
        shares: bool,
        tile: theme::Tile,
    ) -> Option<AnyElement> {
        // A `.ts` file has a frame only if it is a recording (D703).
        let video = file_kind(entry) == FileKind::Video || maybe_transport_stream(entry);
        image
            .filter(|_| !shares && video)
            .and_then(|frame| video_badge(frame, tile.image, tile.icon, self.measured.ui_scale))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one tile's parts in order: picture, check box, badges, name, rename box"
    )]
    pub(in crate::explorer) fn render_tile_rows(
        &mut self,
        rows: Vec<Range<usize>>,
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
        let cut = self.cut_flags(&names, cx);
        let flash = self.copy_flash_flags(&names, cx);
        let images = self.media_for(&entries, start..end, true, cx);
        let known_folders = self.known_folders(self.current_path(), &entries, start..end, cx);
        let cursor = self.cursor;
        let shares = lists_shares(self.current_path());
        let single = self.selection.len() <= 1;
        let renaming = self
            .renaming
            .as_ref()
            .map(|r| (Arc::clone(&r.name), (r.input.clone(), r.problem)));
        let tile = self.tile();
        let left = self.measured.grid_left;
        rows.into_iter()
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
                        let image = images.get(k).cloned().flatten();
                        let known = known_folders.get(k).copied().flatten();
                        let play = self.play_mark(entry, image.as_deref(), shares, tile);
                        let label = self.tile_label(ix, entry, rename_input, cx);
                        // Folder compare badge (top-right) and check box (top-left)
                        let badge =
                            super::super::compare::compare_badge(self.compare_mark(&entry.name))
                                .map(|badge| {
                                    div()
                                        .absolute()
                                        .top(theme::s_4())
                                        .right(theme::s_4())
                                        .child(badge)
                                });
                        let check = self.tile_check(ix, is_selected, cx);
                        let drops = (self.drop_dir(ix), self.drop_program(ix));
                        // Where an input method's composition shows (`list_ime.rs`).
                        let ime_anchor =
                            (focused && cursor == Some(ix)).then(|| self.ime_anchor_probe());
                        Self::item_shell(ix, is_selected, is_cursor, focused, drops, cx)
                            .a11y_item(ix, is_selected, cursor == Some(ix), || {
                                self.item_a11y_label(entry)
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
                            .when(entry.is_hidden(), |d| d.text_color(theme::text_subtle()))
                            .when(cut.get(k).copied().unwrap_or(false), |d| d.opacity(0.5))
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
                                    .child(match image {
                                        // A plain folder only gets an image for its pictures
                                        // (a custom icon makes it another kind of folder, and a
                                        // known folder shows its own icon, #915).
                                        Some(pictures)
                                            if !shares
                                                && known.is_none()
                                                && MediaKey::shows_pictures(entry) =>
                                        {
                                            folder_with_pictures(pictures, tile.icon)
                                        }
                                        image => listed_visual(
                                            shares,
                                            entry,
                                            known,
                                            image,
                                            tile.image,
                                            tile.icon,
                                            self.measured.ui_scale,
                                        ),
                                    })
                                    .children(play),
                            )
                            .child(label)
                            // Last: GPUI paints in order, so they cover the thumbnail (#746).
                            .children(check)
                            .children(badge)
                            .children(ime_anchor)
                            .into_any_element()
                    })
                    .collect();
                div().flex().pl(left).children(tiles).into_any_element()
            })
            .collect()
    }

    fn grid_list(&mut self, len: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        // The list's width as it was laid out last (the preview pane and the paper's margin left
        // out; the pane's width less the margin before the first layout). The columns get what is
        // left after a scrollbar's width on each side, so the overlay scrollbar never covers a
        // tile; what they leave over is shared by both sides, centering the grid (#854).
        let laid_out = self.list_bounds.get().size.width;
        let width = if laid_out > px(0.) {
            laid_out
        } else {
            self.measured.pane_width - layout::paper_margin()
        };
        let tile = self.tile();
        let side = scrollbar_gutter();
        let cols = (((width - side * 2.) / tile.w).floor() as usize).max(1);
        self.measured.grid_cols = cols;
        self.measured.grid_left = ((width - tile.w * cols as f32) / 2.).max(px(0.));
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
        let list = uniform_list(
            "grid",
            count + tail_items(item_h),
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
        let list = uniform_list(
            "files",
            self.display_len(len) + tail_items(self.row_height()),
            cx.processor(
                move |this, range: Range<usize>, window, cx| {
                    if let Some(groups) = this.groups() {
                        return this.render_grouped_rows(&groups, range, focused, cx);
                    }
                    let tips = this.column_name_tips(range.clone(), window);
                    this.render_rows(range, focused, &tips, cx)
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
        let name = failed.path.file_name().map_or_else(
            || failed.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let has_parent = arke_core::path::parent(&failed.path).is_some();
        let login = matches!(self.error_action, Some(ErrorAction::Login(_)));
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
                    .child(failed.path.display().to_string()),
            )
            .child(
                div()
                    .flex()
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
                    .child(outline_button(
                        "failed-retry",
                        Some(&self.failed_keys[0]),
                        if login {
                            t!("toast.login")
                        } else {
                            t!("toast.retry")
                        },
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.press_failed(0, window, cx);
                        }),
                    ))
                    .when(has_parent, |d| {
                        d.child(outline_button(
                            "failed-up",
                            Some(&self.failed_keys[1]),
                            t!("nav.up"),
                            cx.listener(|this, _: &ClickEvent, w, cx| this.press_failed(1, w, cx)),
                        ))
                    })
                    .child(outline_button(
                        "failed-edit",
                        Some(&self.failed_keys[2]),
                        t!("list.failed_edit"),
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.press_failed(2, window, cx);
                        }),
                    )),
            )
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
    ) -> Vec<Option<Arc<RenderImage>>> {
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
            .map(|k| k.as_ref().and_then(|k| media.get_or_nearby(k)))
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
        let side = scrollbar_gutter();
        let cols = (((width - side * 2.) / tile.w).floor() as usize).max(1);
        self.measured.grid_cols = cols;
        self.measured.grid_left = ((width - tile.w * cols as f32) / 2.).max(px(0.));
        let count = len.div_ceil(cols);
        let list = uniform_list(
            "search-grid",
            count + tail_items(tile.h),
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
        let cursor = self.search.cursor;
        let single = self.search_selected_count() <= 1;
        let tile = self.tile();
        let left = self.measured.grid_left;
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
                        let image = images.get(k).cloned().flatten();
                        let play = self.play_mark(entry, image.as_deref(), false, tile);
                        let drops = (self.drop_dir(ix), self.drop_program(ix));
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
                            .child(self.shown_name_of(entry));
                        Self::item_shell(ix, is_selected, is_cursor, focused, drops, cx)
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
                            .when(entry.is_hidden(), |d| d.text_color(theme::text_subtle()))
                            .child(
                                div()
                                    .debug_selector(move || format!("search-tile-visual-{ix}"))
                                    .relative()
                                    .size(tile.image)
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(listed_visual(
                                        false,
                                        entry,
                                        None,
                                        image,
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
                div().flex().pl(left).children(tiles).into_any_element()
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
        let shell = Arc::clone(&self.services.shell);
        let cursor = self.search.cursor;
        // "Search in this folder": locations start at that folder, below the folder shown.
        let base = self.search_in_name().map(PathBuf::from);
        // "Similar results" (#396) is a row between hits, not a hit.
        let similar = self.similar_row();
        let at = similar.map(|(at, _)| at);
        let mut rows = Vec::with_capacity(range.len());
        for row in range {
            match super::super::similar::hit_at_row(row, at) {
                None => {
                    if let Some((_, kind)) = similar {
                        rows.push(self.similar_row_element(row, kind, focused, cx));
                    }
                }
                Some(ix) => {
                    if let Some(hit) = results.hits.get(ix) {
                        rows.push(self.search_row(
                            ix,
                            hit,
                            cursor,
                            base.as_deref(),
                            &shell,
                            focused,
                            cx,
                        ));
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
        hit: &Arc<arke_core::SearchHit>,
        cursor: Option<usize>,
        base: Option<&Path>,
        shell: &Arc<dyn crate::shell::Shell>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &hit.entry;
        let location = hit_location(base, hit);
        let is_selected = self.hit_selected(ix, hit);
        // As in a folder's rows: no ring when the cursor is the only selected item.
        let is_cursor = cursor == Some(ix) && !(is_selected && self.search_selected_count() <= 1);
        self.row_shell(ix, is_selected, is_cursor, focused, cx)
            .a11y_item(ix, is_selected, cursor == Some(ix), || {
                let modified = entry.modified.map(|t| shell.format_time(t));
                let content = hit
                    .snippet
                    .as_deref()
                    .map(|line| t!("search.content_match", line = line).into_owned());
                crate::a11y::item_label(
                    &entry.name,
                    &[
                        content.as_deref().unwrap_or_default(),
                        location.as_str(),
                        modified.as_deref().unwrap_or_default(),
                    ],
                )
            })
            // The Name column, as wide as the header's. A content match shows its line
            // after the name.
            .child(
                self.name_block()
                    .child(entry_visual(
                        entry,
                        None,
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
                            .child(
                                div()
                                    .debug_selector({
                                        let name = Arc::clone(&entry.name);
                                        move || format!("name:{name}")
                                    })
                                    .when(hit.snippet.is_some(), |d| {
                                        d.flex_none().max_w(crate::theme::scaled_px(240.))
                                    })
                                    .min_w_0()
                                    .truncate()
                                    .child(SharedString::from(Arc::clone(&entry.name))),
                            )
                            .children(hit.snippet.clone().map(|line| {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(theme::fs_12())
                                    .text_color(theme::text_muted())
                                    .child(SharedString::from(line))
                            })),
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
            .child(size_cell(entry, super::super::sizes::FolderSize::Unknown))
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
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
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
    fn list_body(&mut self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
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
                _ if self.nothing_to_search() => message(self.search_prompt().into()),
                Some(r) if r.hits.is_empty() && !r.searching => {
                    self.no_match_state(t!("list.no_match").into_owned(), None, cx)
                }
                Some(_) if self.search_grid_active() => self.search_grid_list(focused, cx),
                Some(_) => {
                    let list = uniform_list(
                        "search-results",
                        self.search_row_count(),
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
            match &self.model {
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
                Some(model) if view_len == Some(0) && model.complete => Self::empty_state(
                    kind_icon(FileKind::Folder, theme::icon_empty()),
                    t!("list.empty").into_owned(),
                    Some(t!("list.empty_hint").into_owned()),
                ),
                Some(_) if view_len == Some(0) => message(t!("info.loading").to_string().into()),
                Some(_) if self.view_mode == ViewMode::Photos => self.photos_list(focused, cx),
                Some(_) if self.view_mode == ViewMode::Icons => {
                    self.grid_list(view_len.unwrap_or(0), focused, cx)
                }
                Some(_) => {
                    let list = self.details_list(view_len.unwrap_or(0), focused, cx);
                    if self.columns_active() {
                        div()
                            .relative()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_parent_column(cx))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .pt(theme::s_4())
                                    .child(list),
                            )
                            .child(self.render_parent_divider(cx))
                            .into_any_element()
                    } else {
                        list
                    }
                }
                None if self.failed.is_some() => match &self.failed {
                    Some(failed) => self.render_failed(failed, cx),
                    None => message(t!("list.cannot_show").to_string().into()),
                },
                None if self.error.is_some() => message(t!("list.cannot_show").to_string().into()),
                None => message(t!("info.loading").to_string().into()),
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
        let body = self.list_body(focused, cx);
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
                    let up = is_double_click(e.click_count)
                        && !this.press.row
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
            .on_action(cx.listener(Self::toggle_cursor))
            .on_action(cx.listener(Self::space_preview_action))
            .on_action(cx.listener(Self::escape))
            .on_action(cx.listener(Self::open_selected))
            .on_action(cx.listener(Self::open_in_new_tab))
            .on_action(cx.listener(Self::open_in_split))
            .on_action(cx.listener(Self::show_properties))
            .on_action(cx.listener(Self::open_location))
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
            // A drag resting near the top or bottom scrolls the list.
            .children(super::super::dnd::edge_scroller(
                self.marquee_list().0.borrow().base_handle.clone(),
                super::super::dnd::ScrollAxis::Vertical,
                cx,
            ))
            .child(Self::render_zoom_capture(cx))
            // Input method text for the type-ahead, and what is being composed.
            .children(self.render_list_ime(focused, cx))
    }
}

/// Outlined button ("Retry", "Up" on the error screen). With `focus` the keyboard can be put on
/// it; Space and Enter press it.
fn outline_button(
    id: &'static str,
    focus: Option<&FocusHandle>,
    label: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let button = crate::components::Button::new(id, label.to_string());
    match focus {
        Some(focus) => button.track_focus(focus).key_stop(),
        None => button,
    }
    .into_div()
    .on_click(on_click)
}

/// Scrolls the list only along the axis of the gesture: a sideways swipe on a touchpad is back
/// or forward (#70), and without this GPUI turns it into a scroll down a list that only scrolls
/// vertically.
pub(super) fn sideways_is_not_down(mut list: gpui::UniformList) -> gpui::UniformList {
    list.style().restrict_scroll_to_axis = Some(true);
    list
}

/// The copy flash's serial for the `k`th item drawn, if it is one of the items just copied
/// ([`Explorer::copy_flash_flags`]).
pub(super) fn flash_at(flash: Option<&(u64, Vec<bool>)>, k: usize) -> Option<u64> {
    let (serial, flags) = flash?;
    flags.get(k).copied().unwrap_or(false).then_some(*serial)
}
