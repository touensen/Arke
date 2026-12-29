// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Recycle Bin's items as drawn: rows in Details, tiles in the Icons view (#1042), and what
//! the pointer does on them.
//!
//! An item looks, is pointed at and is checked as in a folder: the rows, tiles, washes, names and
//! pictures are a folder's (`explorer/view/shells.rs`, `decor.rs`), and so are the check boxes,
//! the tip on an item, Ctrl+wheel and pointing to select. Here is only what the bin's items say,
//! and what they are known by: their place in the bin, never their row (`select.rs`).

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use arke_core::selection::position;
use arke_core::{Entry, EntryKind, Fs};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    SharedString, Stateful, div, prelude::*,
};

use super::select::BinItem;
use super::{BinCut, RecycleBin, size_text};
use crate::a11y::A11yExt as _;
use crate::explorer::checks::{CheckList, in_row, item_group, on_tile};
use crate::explorer::{
    Decoration, DragPreview, DraggedFiles, Facts, HoverInfo, HoverList, HoverPick, Marks,
    PointList, RecycledDrag, Spot, ViewMode, ZoomList, ZoomTarget, has_ring, icon_zoom, row_height,
    row_shell, row_wash, shown_name, stays_picked, tile_line, tile_name, tile_shell, tile_visual,
};
use crate::media::{ItemPicture, MediaKey};
use crate::settings::{Density, SettingsStore};
use crate::shell::Shell;
use crate::theme;

/// What the settings say of how items are shown, read once a frame.
#[derive(Clone, Copy, Default)]
pub(super) struct Display {
    pub(super) density: Density,
    /// Check boxes beside the items.
    pub(super) checkboxes: bool,
    pub(super) extensions: bool,
    pub(super) thumbnails: bool,
}

impl Display {
    pub(super) fn now(cx: &mut App) -> Self {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        Self {
            density: settings.density,
            checkboxes: settings.show_checkboxes,
            extensions: settings.show_extensions,
            thumbnails: settings.show_thumbnails,
        }
    }
}

/// The listing entry the media cache is asked about for a bin item: named as it was (its type
/// decides the thumbnail), its time the deletion's, so a thumbnail never outlives the item.
pub(super) fn row_entry(item: &BinItem) -> Entry {
    let kind = if item.is_dir {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    Entry::new(Arc::clone(&item.name), kind, item.size, item.deleted, 0)
}

/// An item about to be drawn, in a row or a tile.
struct Drawn<'a> {
    row: usize,
    /// Where it is among the page's items.
    ix: usize,
    item: &'a BinItem,
    entry: Entry,
    decor: Decoration,
    selected: bool,
    ring: bool,
    focused: bool,
    deleted: String,
    size: String,
}

impl RecycleBin {
    /// The grid's tile metrics at the current icon size.
    pub(super) fn tile(&self) -> theme::Tile {
        self.icons.tile_in(self.display.density)
    }

    /// How tall a line of the list (a row, or a row of tiles) is laid out.
    pub(super) fn laid_line_h(&self) -> Pixels {
        if self.view == ViewMode::Icons {
            self.tile().h
        } else {
            row_height(self.display.density, false)
        }
    }

    /// The item shown at `row`.
    pub(super) fn at_row(&self, row: usize) -> Option<&BinItem> {
        self.items.get(self.item_at(row)?)
    }

    /// The Details view's rows. `from`: how wide the original location is, if it shows.
    /// `focused`: the list has the keyboard.
    pub(super) fn render_rows(
        &self,
        range: Range<usize>,
        from: Option<Pixels>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let marks = self.marks(&range, theme::icon(), theme::icon(), cx);
        range
            .enumerate()
            .filter_map(|(k, row)| {
                let drawn = self.drawn(k, row, &marks, focused)?;
                Some(self.render_row(&drawn, from, cx))
            })
            .collect()
    }

    /// The Icons view (#1042): each line of the list is a row of tiles, laid out as a folder's
    /// grid. Only the tiles on screen ask for their pictures.
    pub(super) fn render_tiles(
        &self,
        lines: Range<usize>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let across = self.per_line();
        let rows = self.row_count();
        let start = (lines.start * across).min(rows);
        let end = (lines.end * across).min(rows);
        let tile = self.tile();
        let marks = self.marks(&(start..end), tile.image, tile.icon, cx);
        let (_, left, gap) = self.grid;
        lines
            .map(|line| {
                let tiles = (line * across).min(rows)..((line + 1) * across).min(rows);
                let tiles = tiles.filter_map(|row| {
                    let drawn = self.drawn(row - start, row, &marks, focused)?;
                    Some(self.render_tile(&drawn, cx))
                });
                tile_line(left, gap, tiles.collect())
            })
            .collect()
    }

    /// The item at `row`, the `k`th one `marks` are of.
    fn drawn(&self, k: usize, row: usize, marks: &Marks, focused: bool) -> Option<Drawn<'_>> {
        let ix = self.item_at(row)?;
        let item = self.items.get(ix)?;
        let entry = row_entry(item);
        let name = shown_name(&entry, self.display.extensions);
        let decor = Decoration::of(k, &entry, name, marks);
        let selected = self.selection.contains(&item.now);
        Some(Drawn {
            row,
            ix,
            item,
            decor: self.hover_info.watch(Spot::List(row), decor),
            selected,
            ring: has_ring(self.cursor == Some(row), selected, self.selection.len()),
            focused,
            deleted: self.deleted_text(item, crate::prefs::full_dates()),
            size: size_text(item),
            entry,
        })
    }

    /// What a row and a tile have in common: the item's own id, not the row's (a press goes on
    /// with the item when the rows move under it), what a screen reader is told, and what the
    /// pointer does.
    fn item_shell(&self, drawn: &Drawn<'_>, cx: &mut Context<Self>) -> Stateful<Div> {
        let Drawn { row, item, .. } = *drawn;
        let at_cursor = self.cursor == Some(row);
        let el = div()
            .id(SharedString::from(Arc::clone(&item.now)))
            .a11y_item(row, drawn.selected, at_cursor, || {
                let name = shown_name(&drawn.entry, self.display.extensions);
                let from = item.from.display().to_string();
                crate::a11y::item_label(&name, &[&from, &drawn.deleted, &drawn.size])
            });
        self.item_events(el, row, &item.now, cx)
    }

    fn render_row(
        &self,
        drawn: &Drawn<'_>,
        from: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Drawn { row, ix, item, .. } = *drawn;
        let wash = row_wash(
            row,
            &item_group(row),
            drawn.selected,
            drawn.ring,
            drawn.focused,
            None,
        );
        let el = self.item_shell(drawn, cx).w_full().px(theme::s_12());
        let el = row_shell(el, row, row_height(self.display.density, false), wash)
            .map(|el| drawn.decor.dress(el))
            .children(self.cursor_probe(row))
            .children(
                self.check_of(row, &item.now, drawn.selected, cx)
                    .map(in_row),
            )
            .child(
                drawn
                    .decor
                    .visual(&drawn.entry, theme::icon(), theme::icon(), self.scale),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(drawn.decor.name_text()),
            )
            .when_some(from, |d, width| {
                d.child(
                    // A long path loses its middle, as search results' Location does (#625): the
                    // drive stays, and so does the folder it was in (#1218).
                    crate::explorer::location_box(width)
                        .debug_selector(move || format!("recycle-from-{ix}"))
                        .child(SharedString::from(item.from.display().to_string())),
                )
            })
            .child(
                // The file list's date cell: one line, ending in "…" when the column is narrower
                // than the date (#1304: it wrapped to two lines).
                crate::explorer::date_cell(
                    drawn.deleted.clone().into(),
                    crate::prefs::modified_width(),
                )
                .debug_selector(move || format!("recycle-deleted-{ix}")),
            )
            .child(
                crate::explorer::size_box(crate::prefs::size_width())
                    .debug_selector(move || format!("recycle-size-{ix}"))
                    .child(drawn.size.clone()),
            );
        // The outer box fills the list width with side margins; the inner one is the row (columns
        // aligned with the header).
        div().w_full().px(theme::s_8()).child(el).into_any_element()
    }

    /// One tile of the Icons view: its picture or icon at the icon size and its name under it, as
    /// a folder's tile. Where it was deleted from and when is in its tip, which Details has in its
    /// columns.
    fn render_tile(&self, drawn: &Drawn<'_>, cx: &mut Context<Self>) -> AnyElement {
        let Drawn { row, ix, item, .. } = *drawn;
        let tile = self.tile();
        let el = self
            .item_shell(drawn, cx)
            .debug_selector(move || format!("recycle-tile-{ix}"));
        let size = (tile.w, tile.h);
        tile_shell(el, row, size, drawn.selected, drawn.ring, drawn.focused)
            .map(|el| drawn.decor.dress(el))
            .children(self.cursor_probe(row))
            .child(tile_visual(row, tile.image).child(drawn.decor.visual(
                &drawn.entry,
                tile.image,
                tile.icon,
                self.scale,
            )))
            .child(tile_name().child(drawn.decor.name_text()))
            // Last: GPUI paints in order, so it covers the thumbnail (#746).
            .children(
                self.check_of(row, &item.now, drawn.selected, cx)
                    .map(on_tile),
            )
            .into_any_element()
    }

    /// On the cursor's row: notes where it is drawn, for the menu the keyboard opens there and
    /// what an input method composes.
    fn cursor_probe(&self, row: usize) -> Option<AnyElement> {
        (self.cursor == Some(row)).then(|| self.typing.cursor_probe())
    }

    /// The presses and drag of the item `now`'s row or tile, at `row`: a press selects, letting go
    /// of the right button opens the menu ([`Self::right_released`]), and dragged to a folder the item is moved out of the bin there
    /// (#739), unless the press was on a row's blank space and draws a rectangle
    /// ([`Self::row_press`]). Told by `now`: the item can be at another row by the time of a
    /// release.
    fn item_events(
        &self,
        el: Stateful<Div>,
        row: usize,
        now: &Arc<str>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let page = cx.weak_entity();
        let drags = !self.marquee.as_ref().is_some_and(|m| m.is_from(now));
        let drag = self.runner.clone().filter(|_| drags).map(|source| {
            let item = Arc::clone(now);
            DraggedFiles::from_recycled(source, RecycledDrag { page, item })
        });
        let [pressed, released, right] = [(); 3].map(|()| Arc::clone(now));
        el.when_some(drag, |d, dragged| {
            d.on_drag(dragged, |dragged, grab, _, cx| {
                let preview = DragPreview::start(dragged, grab, cx);
                cx.new(|_| preview)
            })
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.row_press(&pressed, row, event, window, cx);
            }),
        )
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            this.row_released(&released, row, event, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                this.row_right_press(&right, row, window, cx);
            }),
        )
        .on_mouse_move(
            cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
                this.on_row_pointer_move(row, event, window, cx);
                this.hover_info_moved(Spot::List(row), event, window, cx);
            }),
        )
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if !*hovered {
                this.on_row_pointer_left(row);
                this.hover_info_left(Spot::List(row), cx);
            }
        }))
    }

    /// What the items at `range` of the list are decorated by: their pictures, which of them are
    /// cut (faded while the clipboard still holds them, as in a folder), and the words typed in
    /// the search box.
    fn marks(
        &self,
        range: &Range<usize>,
        image: Pixels,
        icon: Pixels,
        cx: &mut Context<Self>,
    ) -> Marks {
        let images = self.pictures(range, image, icon, cx);
        let cut = cx
            .try_global::<BinCut>()
            .filter(|cut| cut.seq == self.shell.clipboard_seq())
            .map_or_default(|cut| {
                let is_cut = |row| self.at_row(row).is_some_and(|item| cut.has(&item.now));
                range.clone().map(is_cut).collect()
            });
        Marks::plain(images, cut, self.filter.words())
    }

    /// The thumbnails and icons of the items at `range` of the list (once loaded; `None` where one
    /// has only its kind icon), asked of the shared media cache like a file list's: those on screen,
    /// then a page ahead, then a page back. Thumbnails and files' own icons are `image` wide (a
    /// row's icon, or a tile's picture, #1042), other system icons `icon` wide. The `$R` file is
    /// what is read, in the background and only on a local disk, so nothing waits on it (#372);
    /// nothing is written into the bin.
    fn pictures(
        &self,
        range: &Range<usize>,
        image: Pixels,
        icon: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        let Some(media) = self.media.clone() else {
            return Vec::new();
        };
        let edge = f32::from(image);
        let icon_px = crate::media::icon_source_px(f32::from(icon), self.scale);
        let own_px = crate::media::icon_source_px(edge, self.scale);
        let thumb_px = self
            .display
            .thumbnails
            .then(|| arke_core::thumbs::source_size(edge, self.scale.max(1.)));
        let mut key = |row: usize| {
            let item = self.at_row(row)?;
            let path = PathBuf::from(&*item.now);
            // Only on a local disk: the first look at a drive is answered in the background, and
            // the page is drawn again then.
            let local = media.update(cx, |m, _| m.media_allowed(&path));
            let entry = row_entry(item);
            let key = if local {
                MediaKey::at(path, &entry, thumb_px)
            } else {
                MediaKey::type_icon(&entry)
            };
            key.map(|key| key.with_icon_sizes(icon_px, own_px))
        };
        let keys: Vec<Option<MediaKey>> = range.clone().map(&mut key).collect();
        let ahead = range.end..(range.end + range.len()).min(self.row_count());
        let back = range.start.saturating_sub(range.len())..range.start;
        let near: Vec<MediaKey> = ahead.chain(back.rev()).filter_map(&mut key).collect();
        let wanted = keys.iter().flatten().cloned().chain(near).collect();
        let view = cx.entity_id();
        media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = media.read(cx);
        keys.iter()
            .map(|key| key.as_ref().and_then(|key| media.picture(key)))
            .collect()
    }

    /// The check box of the item `now`, at `row`, when check boxes are on.
    fn check_of(
        &self,
        row: usize,
        now: &Arc<str>,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.display.checkboxes.then(|| {
            let now = Arc::clone(now);
            let check = move |this: &mut Self, cx: &mut Context<Self>| this.check(&now, row, cx);
            self.item_checkbox(row, selected, check, cx)
        })
    }

    /// The box of the item `now`, last drawn at `row`, was pressed.
    fn check(&mut self, now: &str, row: usize, cx: &mut Context<Self>) {
        if self.ask.is_some() {
            return;
        }
        let keys = self.keys();
        if let Some(row) = position(&keys, now, Some(row)) {
            self.selection.toggle(&keys, row);
            self.cursor = Some(row);
            self.on_release = None;
            self.notice = None;
            cx.notify();
        }
    }
}

impl CheckList for RecycleBin {
    fn any_checked(&self) -> bool {
        !self.selection.is_empty()
    }

    fn checked(&self) -> (usize, usize) {
        (self.selection.len(), self.row_count())
    }

    fn check_all(&mut self, all: bool, cx: &mut Context<Self>) {
        self.notice = None;
        if all {
            self.select_all(cx);
        } else {
            self.unselect();
            cx.notify();
        }
    }
}

/// The tip says what the row or tile leaves out: the type, and in the Icons view all the columns.
impl HoverList for RecycleBin {
    fn hover_info(&self) -> &HoverInfo {
        &self.hover_info
    }

    fn hover_info_mut(&mut self) -> &mut HoverInfo {
        &mut self.hover_info
    }

    fn may_show_tip(&self, cx: &App) -> bool {
        self.may_point(cx)
            && !cx.has_active_drag()
            && !crate::platform::sys::pointer_is_touch_or_pen()
    }

    fn hover_view(&self) -> ViewMode {
        self.view
    }

    fn item_at_spot(&self, spot: Spot) -> Option<(Entry, PathBuf)> {
        let Spot::List(row) = spot else {
            return None;
        };
        let item = self.at_row(row)?;
        Some((row_entry(item), PathBuf::from(&*item.now)))
    }

    fn facts_of(&self, spot: Spot, _: &Entry) -> Facts {
        let item = match spot {
            Spot::List(row) => self.at_row(row),
            Spot::Level(..) => None,
        };
        let Some(item) = item else {
            return Facts::default();
        };
        let mut line = vec![size_text(item)];
        if item.deleted.is_some() {
            let date = self.deleted_text(item, crate::prefs::full_dates());
            line.push(t!("sel.deleted", date = date).into_owned());
        }
        line.retain(|text| !text.is_empty());
        let from = item.from.display().to_string();
        Facts {
            line,
            was_in: Some(t!("sel.was_in", folder = from).into_owned()),
        }
    }

    /// The `$R` file, for a page that follows the bins' folders.
    fn readers(&self) -> Option<(Arc<dyn Fs>, Arc<dyn Shell>)> {
        let outside = self.outside.as_ref()?;
        Some((Arc::clone(&outside.fs), Arc::clone(&self.shell)))
    }
}

/// Single-click mode: resting on an item selects it.
impl PointList for RecycleBin {
    fn hover_pick(&mut self) -> &mut HoverPick {
        &mut self.hover_pick
    }

    fn hover_key(&self, row: usize) -> Option<Arc<str>> {
        Some(Arc::clone(&self.at_row(row)?.now))
    }

    fn may_point(&self, cx: &App) -> bool {
        self.ask.is_none() && self.marquee.is_none() && !self.menu_open(cx)
    }

    fn pick_hovered(&mut self, row: usize, key: &str, cx: &mut Context<Self>) {
        let keys = self.keys();
        let Some(row) = position(&keys, key, Some(row)) else {
            return;
        };
        if !stays_picked(&self.selection, key, self.cursor == Some(row)) {
            self.select_row(row);
            self.notice = None;
            cx.notify();
        }
    }
}

/// Ctrl+wheel and a pinch: the icon size's steps, from Details on to the largest icons, as in a
/// folder.
impl ZoomList for RecycleBin {
    fn zoom_carry(&mut self) -> Option<&mut f32> {
        Some(&mut self.wheel)
    }

    fn zoom_by(&mut self, steps: i32, cx: &mut Context<Self>) {
        // The bin has no List view: the order skips it.
        match icon_zoom(self.view, self.icons, steps, false) {
            Some(ZoomTarget::Icons(size)) => self.show_view(ViewMode::Icons, Some(size), cx),
            Some(ZoomTarget::Details) => self.show_view(ViewMode::Details, None, cx),
            Some(ZoomTarget::List | ZoomTarget::Photos(_)) | None => {}
        }
    }
}
