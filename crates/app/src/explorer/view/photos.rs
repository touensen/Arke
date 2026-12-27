// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drawing the photo wall (#289; the layout and its rules are `explorer/photos.rs`).
//!
//! The wall is a `uniform_list` of thin bands, so it scrolls, virtualizes and takes the scrollbar,
//! the marquee and the drag's edge scrolling like the other lists. The first band on screen draws
//! every picture that crosses the screen, each placed where the masonry put it (they reach past
//! the band; nothing clips them but the list); the other bands draw nothing.
//!
//! A picture fills its tile, corners rounded, on a faint wash that shows until its thumbnail is
//! there. Hovering lays a light wash over it and shows its name in a small label; a selected
//! picture takes the accent's ring and wash, the keyboard's item a thinner ring. Items that aren't
//! pictures (folders, documents) are square tiles with their icon and name. Their marks (cloud
//! state, shortcut arrow, dimming) are the other views' ([`Decoration`]), laid over the picture.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use arke_core::Entry;
use arke_core::filetype::{FileKind, file_kind, maybe_transport_stream};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, ObjectFit, Pixels, RenderImage,
    SharedString, Window, anchored, deferred, div, img, linear_color_stop, linear_gradient, point,
    prelude::*, px, svg, uniform_list,
};
use rust_i18n::t;

use super::super::drop_policy::Role;
use super::super::hover_info::Spot;
use super::super::layout;
use super::super::photos::Laid;
use super::super::photos::dates::{Period, Timeline, short_month};
use super::super::tagging::TagDrag;
use super::super::{DropPlace, Explorer, Look};
use super::cells::{RenamePlace, copy_flash, name_cell};
use super::decor::Decoration;
use super::list::{flash_at, sideways_is_not_down};
use super::name_text::NameText;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::media::{ItemPicture, MediaKey, icon_source_px};
use crate::theme;

/// The height of the wall's bands: the list's unit of scrolling, not anything drawn.
fn band_h() -> Pixels {
    theme::s_32()
}

/// The icon of a tile that isn't a picture, from the column's width.
fn tile_icon(col_w: f32) -> Pixels {
    px((col_w * 0.36).clamp(f32::from(theme::s_32()), f32::from(theme::icon_hero())))
}

/// The room a tile with a program's or a shortcut's own icon keeps for its name: one line, off the
/// tile's edge, as a picture's name has.
fn name_room() -> Pixels {
    theme::s_24() + theme::s_4()
}

/// How big a program's or a shortcut's own icon is on a tile `w` by `h` where other icons are
/// `icon` wide: all its name leaves of the tile (#2315, #2441).
fn own_icon((w, h): (f32, f32), icon: Pixels) -> Pixels {
    let room = px(h) - name_room() - theme::s_8();
    room.min(px(w) - theme::s_16()).max(icon)
}

/// [`own_icon`] for one that Windows has only small, which would be stretched: up to the picture of
/// the largest tile in the icons view.
fn small_own_icon(size: (f32, f32), icon: Pixels) -> Pixels {
    let largest = crate::explorer::IconSize::LARGEST.tile().image;
    own_icon(size, icon).min(largest).max(icon)
}

/// The physical size an own icon is asked for on such a tile.
fn own_icon_px(size: (f32, f32), icon: Pixels, scale: f32) -> u32 {
    icon_source_px(f32::from(own_icon(size, icon)), scale)
}

/// An item's rename box and what is wrong with the name typed, while it is renamed.
type Rename = (
    gpui::Entity<crate::text_input::TextInput>,
    Option<arke_core::path::NameError>,
);

impl Explorer {
    /// The photo wall: the timeline bar (when the list runs through time) over the wall itself.
    pub(super) fn photos_list(&mut self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(list) = self.view() else {
            return div().flex_1().into_any_element();
        };
        // The list's width as last laid out, as the icons grid takes it.
        let laid_out = self.list_bounds.get().size.width;
        let width = if laid_out > px(0.) {
            laid_out
        } else {
            self.measured.pane_width - layout::paper_margin()
        };
        let laid = self.photo_wall(&list, width - self.tag_corner_reserve(cx));
        let first = laid.wall.first_at(self.photo_scroll_top()).unwrap_or(0);
        if let Some(dir) = self.current_path().map(Path::to_path_buf) {
            // The headers of the whole folder are read: a few reads for each picture, which over
            // the network is the line taken for pictures not on screen (#1606). There the wall
            // takes the shapes from the thumbnails as they come, as for videos.
            let allowed = self.media_is_local(&dir, cx);
            self.photos.headers.want(
                &dir,
                &list,
                first,
                allowed,
                (&self.services.fs, &self.events_tx),
            );
        }
        let run = laid.timeline.as_ref().map(|t| t.run_at(first));
        self.photos.shown_run.set(run);
        let count = ((laid.wall.height / f32::from(band_h())).ceil() as usize).max(1);
        let wall = uniform_list(
            "photo-wall",
            count,
            cx.processor(move |this, range: Range<usize>, window, cx| {
                this.photo_bands(range, focused, window, cx)
            }),
        )
        .track_scroll(&self.scroll)
        // A sideways swipe is back or forward (#70), not a scroll down the list.
        .map(sideways_is_not_down)
        .flex_1();
        let bar = match (laid.timeline.as_ref().zip(run), laid.sort_hint) {
            (Some((timeline, run)), _) => Some(self.photo_timeline_bar(timeline, run, cx)),
            (None, true) => Some(photo_sort_hint_bar(cx)),
            (None, false) => None,
        };
        // Through time, the years and the month at the top come up along the scrollbar.
        let scrubber = laid.timeline.is_some().then(|| {
            super::photo_scrubber::scrubber(
                Rc::clone(&laid),
                self.scroll.0.borrow().base_handle.clone(),
                Rc::clone(&self.photos.scrubber),
            )
        });
        div()
            .debug_selector(|| "photo-wall".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .children(bar)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(self.with_scrollbar(wall, &self.scroll))
                    .children(scrubber),
            )
            .into_any_element()
    }

    /// Bands `range` of the wall: the first draws every picture crossing them.
    fn photo_bands(
        &mut self,
        range: Range<usize>,
        focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let band = f32::from(band_h());
        let empty = |n: usize| (0..n).map(|_| div().into_any_element()).collect::<Vec<_>>();
        let Some(laid) = self.photo_laid() else {
            return empty(range.len());
        };
        let top = range.start as f32 * band;
        let bottom = range.end as f32 * band;
        let shown = laid.wall.visible(top, bottom);
        // The bar names the period at the top of the screen; scrolled into another, it is drawn
        // again. The header reader goes on from here.
        let first = laid.wall.first_at(self.photo_scroll_top()).unwrap_or(0);
        self.photos.headers.focus(first);
        if let Some(timeline) = &laid.timeline {
            let run = timeline.run_at(first);
            if self.photos.shown_run.get() != Some(run) {
                self.photos.shown_run.set(Some(run));
                crate::redraw::after_this_frame(window);
            }
        }
        let view_h = bottom - top;
        let ahead: Vec<usize> = laid
            .wall
            .visible(bottom, bottom + view_h)
            .into_iter()
            .chain(laid.wall.visible((top - view_h).max(0.), top))
            .filter(|ix| shown.binary_search(ix).is_err())
            .collect();
        let ghosts = self.photo_ghosts(&laid, top, bottom, cx);
        let shapes = self.photo_thumb_revision();
        let tiles = self.photo_tiles(&laid, &shown, &ahead, top, focused, cx);
        // A thumbnail gave a tile its shape: laid out again on the next frame.
        if self.photo_thumb_revision() != shapes {
            crate::redraw::after_this_frame(window);
        }
        if self.photos.moves.borrow_mut().live(Instant::now()) {
            window.request_animation_frame();
        }
        let mut out = Vec::with_capacity(range.len().max(1));
        out.push(
            div()
                .relative()
                .w_full()
                .h(band_h())
                .children(ghosts)
                .children(tiles)
                .into_any_element(),
        );
        out.extend(empty(range.len().saturating_sub(1)));
        out
    }

    /// The pictures `shown`, placed relative to the band at `top`; `ahead` are asked for too.
    fn photo_tiles(
        &mut self,
        laid: &Laid,
        shown: &[usize],
        ahead: &[usize],
        top: f32,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(entries) = self.view() else {
            return Vec::new();
        };
        let names: Vec<Arc<str>> = shown
            .iter()
            .filter_map(|&ix| entries.get(ix).map(|e| Arc::clone(&e.name)))
            .collect();
        let flash = self.copy_flash_flags(&names, cx);
        let images = self.photo_media(&entries, laid, shown, ahead, cx);
        // Items with no header to read (videos, documents) take their thumbnail's shape.
        let scale = self.measured.ui_scale;
        let icon = tile_icon(laid.wall.col_w);
        if let Some(dir) = self.current_path().map(Path::to_path_buf) {
            for (k, &ix) in shown.iter().enumerate() {
                if let (Some(entry), Some(Some(picture))) = (entries.get(ix), images.get(k))
                    && !entry.is_dir_like()
                    && !picture.own_icon
                    && is_picture(&picture.image, icon, scale)
                {
                    let size = picture.image.size(0);
                    self.note_thumb_shape(&dir, entry, (size.width.0 as f32, size.height.0 as f32));
                }
            }
        }
        let marks = self.marks(&entries, &names, shown.iter().copied(), images, icon, cx);
        let renaming = self
            .list_renaming()
            .map(|r| (Arc::clone(&r.name), (r.input.clone(), r.problem)));
        let single = self.selection.len() <= 1;
        let unread = self
            .current_path()
            .map(Path::to_path_buf)
            .is_some_and(|dir| self.network_unread(&dir, cx));
        let now = Instant::now();
        let moves = self.photos.moves.borrow();
        let mut tiles = shown
            .iter()
            .enumerate()
            .filter_map(|(k, &ix)| {
                let entry = entries.get(ix)?;
                let cell = *laid.wall.cells.get(ix)?;
                let is_selected = self.selection.contains(&entry.name);
                let state = TileState {
                    selected: is_selected,
                    cursor: self.cursor == Some(ix) && !(single && is_selected),
                    focused,
                    exact: laid.exact.get(ix).copied().unwrap_or(false),
                    size: (cell.w, cell.h),
                    unread,
                };
                let rename = renaming
                    .as_ref()
                    .filter(|(name, _)| *name == entry.name)
                    .map(|(_, rename)| rename.clone());
                let decor = self.decoration(k, entry, &marks);
                let decor = self.hover_info.watch(Spot::List(ix), decor);
                // Sliding from where it was, or fading in, after a few pictures came or went.
                let ((dx, dy), fade) = moves.at(&entry.name, now);
                let tile = self
                    .photo_tile(ix, entry, &decor, state, icon, rename, cx)
                    .left(px(cell.x + dx))
                    .top(px(cell.y - top + dy))
                    .w(px(cell.w))
                    .h(px(cell.h))
                    .when_some(fade, |d, t| d.opacity(crate::motion::ease_out(t)))
                    .children(flash_at(flash.as_ref(), k).map(|s| copy_flash(s, true)));
                let sliding = dx != 0. || dy != 0.;
                Some((sliding, tile.into_any_element()))
            })
            .collect::<Vec<_>>();
        // Those sliding are painted first, under the others: one making room slides out from
        // under the picture that came, rather than over it.
        tiles.sort_by_key(|(sliding, _)| !sliding);
        tiles.into_iter().map(|(_, tile)| tile).collect()
    }

    /// Pictures that just went, fading out where they were, placed relative to the band at `top`;
    /// drawn before the tiles, so those closing up slide over them.
    fn photo_ghosts(
        &mut self,
        laid: &Laid,
        top: f32,
        bottom: f32,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let leaving = self
            .photos
            .moves
            .borrow()
            .leaving_in(top, bottom, Instant::now());
        if leaving.is_empty() {
            return Vec::new();
        }
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return Vec::new();
        };
        let allowed = self.media_ok(&dir, cx);
        let thumbnails = self.display.show_thumbnails;
        let scale = self.measured.ui_scale;
        let icon = tile_icon(laid.wall.col_w);
        let icon_px = icon_source_px(f32::from(icon), scale);
        let media = self.media.read(cx);
        leaving
            .into_iter()
            .map(|(entry, cell, t)| {
                let px_size =
                    thumbnails.then(|| arke_core::thumbs::source_size(cell.w.max(cell.h), scale));
                let own_px = own_icon_px((cell.w, cell.h), icon, scale);
                let image = allowed
                    .then(|| MediaKey::sized(&dir, &entry, px_size))
                    .flatten()
                    .and_then(|k| media.get_or_nearby(&k.with_icon_sizes(icon_px, own_px)));
                div()
                    .absolute()
                    .left(px(cell.x))
                    .top(px(cell.y - top))
                    .w(px(cell.w))
                    .h(px(cell.h))
                    .rounded(theme::r_photo())
                    .bg(theme::wash())
                    .opacity(1. - t)
                    .overflow_hidden()
                    .children(image.map(|image| {
                        tile_picture(image, (cell.w, cell.h))
                            .rounded(theme::r_photo())
                            .object_fit(ObjectFit::Cover)
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// One tile, not placed yet.
    fn photo_tile(
        &self,
        ix: usize,
        entry: &Entry,
        decor: &Decoration,
        state: TileState,
        icon: Pixels,
        rename: Option<Rename>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let group = Self::check_group(ix);
        let radius = theme::r_photo();
        let scale = self.measured.ui_scale;
        // A picture fills the tile; an icon (no thumbnail, or a program's) sits over its name.
        let picture = decor
            .picture()
            .filter(|image| is_picture(image, icon, scale));
        let video = file_kind(entry) == FileKind::Video || maybe_transport_stream(entry);
        let pictured =
            picture.is_some() || awaits_picture(file_kind(entry) == FileKind::Image, state.unread);
        let body: AnyElement = match picture {
            Some(picture) => tile_picture(Arc::clone(picture), state.size)
                .debug_selector(move || format!("photo-{ix}-picture"))
                .rounded(radius)
                .object_fit(if state.exact {
                    ObjectFit::Cover
                } else {
                    ObjectFit::Contain
                })
                .map(|picture| decor.fade_hidden(picture))
                .into_any_element(),
            None if pictured && decor.picture().is_none() => div().into_any_element(),
            None if decor.shows_own_icon() => {
                let own = if decor.has_small_icon() {
                    small_own_icon(state.size, icon)
                } else {
                    own_icon(state.size, icon)
                };
                icon_body(decor.visual(entry, own, icon, scale), name_room())
            }
            None => icon_body(decor.visual(entry, icon, icon, scale), theme::s_20()),
        };
        let arrow = picture.and_then(|_| decor.arrow_on_picture(icon));
        // A picture's name shows when hovered (or always while it is renamed); anything else's
        // under its icon.
        let renaming = rename.is_some();
        let caption = match rename {
            Some(rename) => Some(
                div()
                    .absolute()
                    .left(theme::s_4())
                    .right(theme::s_4())
                    .bottom(theme::s_4())
                    .child(name_cell(
                        entry,
                        Some(rename),
                        SharedString::default(),
                        RenamePlace::Tile,
                        None,
                        theme::s_24(),
                        None,
                    ))
                    .into_any_element(),
            ),
            None if pictured => Some(hover_name(decor.name_on_picture())),
            None => {
                let lines = if decor.shows_own_icon() { 1 } else { 2 };
                Some(tile_name(decor.name_text(), lines))
            }
        };
        let play = (video && picture.is_some()).then(play_mark);
        let corner = self.corner_marks(ix, entry, decor, Self::picture_tag(decor, icon));
        let check = self.tile_check(ix, state.selected, cx);
        let ime_anchor =
            (state.focused && self.cursor == Some(ix)).then(|| self.ime_anchor_probe());
        let place = self.photo_drop_place(ix, cx);

        self.item_events(ix, place, cx)
            .debug_selector(move || format!("photo-{ix}"))
            .a11y_item(ix, state.selected, self.cursor == Some(ix), || {
                self.item_a11y_label(entry, decor)
            })

            .group(group.clone())
            .absolute()
            // Nothing drawn in a tile reaches past it, but the rename box, which grows down.
            .when(!renaming, Styled::overflow_hidden)
            .rounded(radius)
            .bg(theme::wash())
            .map(|tile| decor.dress(tile))
            .child(body)
            .children(arrow)
            .child(selection_layer(state, radius, &group))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(radius)
                    .border_2()
                    .border_color(theme::clear())
                    .group_drag_over::<TagDrag>(group.clone(), |s| {
                        s.border_color(theme::signal())
                    }),
            )
            .children(caption)
            .children(play)
            // Last: GPUI paints in order, so they cover the picture (#746).
            .children(check)
            .children(corner)
            .children(ime_anchor)
    }

    /// Where a drop on item `ix` goes: into a folder, or to a program that opens it.
    fn photo_drop_place(&self, ix: usize, cx: &Context<Self>) -> Option<DropPlace> {
        self.drop_program(ix, cx).or_else(|| {
            self.drop_dir(ix).map(|(dir, own): (PathBuf, bool)| {
                let look = if own { Look::Itself } else { Look::Not };
                DropPlace::folder(dir, Role::Tile, Self::drop_tab(cx)).look(look)
            })
        })
    }

    /// Thumbnails (or icons) of the items `shown`, once loaded; `ahead` (a screen on either side)
    /// are asked for after them. Each picture is decoded at the size its tile is drawn at.
    fn photo_media(
        &mut self,
        entries: &[Entry],
        laid: &Laid,
        shown: &[usize],
        ahead: &[usize],
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        if let (Some(&lo), Some(&hi)) = (shown.first(), shown.last()) {
            self.folder_sizes_shown(entries, lo..hi + 1, cx);
            self.cloud_items_shown(entries, lo..hi + 1, cx);
            self.marked_items_shown(entries, lo..hi + 1, cx);
        }
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return vec![None; shown.len()];
        };
        // Elsewhere (network shares) only type icons: they read no file.
        let allowed = self.media_ok(&dir, cx);
        let thumbnails = self.display.show_thumbnails;
        let scale = self.measured.ui_scale;
        let icon = tile_icon(laid.wall.col_w);
        let icon_px = icon_source_px(f32::from(icon), scale);
        let own_px = |ix: usize| {
            laid.wall
                .cells
                .get(ix)
                .map_or(icon_px, |cell| own_icon_px((cell.w, cell.h), icon, scale))
        };
        let px_of = |ix: usize| -> Option<u32> {
            let cell = laid.wall.cells.get(ix)?;
            thumbnails.then(|| arke_core::thumbs::source_size(cell.w.max(cell.h), scale))
        };
        // A shortcut to a picture shows the picture's thumbnail (#1660).
        let shortcuts = if allowed {
            let wanted = shown.iter().chain(ahead).map(|&ix| (ix, px_of(ix)));
            self.shortcut_keys(&dir, entries, wanted, cx)
        } else {
            std::collections::HashMap::new()
        };
        let key_of = |entry: &Entry, ix: usize| -> Option<MediaKey> {
            let cell = laid.wall.cells.get(ix)?;
            let px = thumbnails.then(|| arke_core::thumbs::source_size(cell.w.max(cell.h), scale));
            let key = if allowed {
                MediaKey::sized(&dir, entry, px)
            } else {
                MediaKey::unread(&dir, entry, thumbnails)
            };
            key.map(|k| k.with_icon_sizes(icon_px, own_px(ix)))
        };
        let key = |ix: usize| {
            let key = match shortcuts.get(&ix) {
                Some(leads_to) => leads_to.clone(),
                None => return key_of(entries.get(ix)?, ix),
            };
            key.map(|key| key.with_icon_sizes(icon_px, own_px(ix)))
        };
        let keys: Vec<Option<MediaKey>> = shown.iter().map(|&ix| key(ix)).collect();
        // A picture renamed in place shows its old name's thumbnail until its own is loaded.
        let was: Vec<Option<MediaKey>> = {
            let renamed = self.photos.renamed.borrow();
            shown
                .iter()
                .map(|&ix| {
                    let old = renamed.get(&*entries.get(ix)?.name)?;
                    key_of(old, ix)
                })
                .collect()
        };
        let wanted: Vec<MediaKey> = keys
            .iter()
            .flatten()
            .cloned()
            .chain(ahead.iter().filter_map(|&ix| key(ix)))
            .collect();
        let view = cx.entity_id();
        self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = self.media.read(cx);
        keys.iter()
            .zip(&was)
            .map(|(k, was)| {
                k.as_ref()
                    .and_then(|k| media.picture(k))
                    .or_else(|| was.as_ref().and_then(|w| media.picture(w)))
            })
            .collect()
    }

    /// The timeline bar: the period at the top of the screen, a button opening the jump list (the
    /// years come up along the scrollbar, `photo_scrubber.rs`).
    fn photo_timeline_bar(
        &self,
        timeline: &Timeline,
        run: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let period = timeline.runs.get(run).map_or(Period::Undated, |r| r.period);
        let label = period.label();
        let open = self.photos.jump_open;
        let button = div()
            .id("photo-period")
            .debug_selector(|| "photo-period".to_owned())
            .a11y_button(format!("{label}, {}", t!("photos.jump")))
            .a11y_open_close(open, cx.entity().downgrade(), |this, _, cx| {
                this.toggle_photo_jump(cx);
            })
            .h(theme::h_ctl_sm())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_6())
            .px(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(open, |d| d.bg(theme::wash_strong()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            .child(
                div()
                    .text_size(theme::fs_14())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(label),
            )
            .child(
                svg()
                    .path(Icon::ChevronRight.path())
                    .size(theme::icon_sm())
                    .text_color(theme::text_subtle())
                    .with_transformation(gpui::Transformation::rotate(gpui::radians(
                        std::f32::consts::FRAC_PI_2,
                    ))),
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_photo_jump(cx)))
            // Not over its own open list.
            .when(!open, |d| {
                d.tooltip(crate::workspace::tooltip(t!("photos.jump").into_owned()))
            });
        let mut period_slot = div().relative().flex_none().child(button);
        if open {
            period_slot = period_slot.children(self.photo_jump_list(timeline, run, cx));
        }
        div()
            .id("photo-timeline")
            .debug_selector(|| "photo-timeline".to_owned())
            .a11y(gpui::Role::Toolbar, t!("photos.timeline"))
            .h(theme::h_photo_timeline())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .pl(theme::list_inset() - theme::s_8())
            .pr(theme::list_inset())
            // Presses here aren't on the wall: no marquee, the selection stays.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, _| this.press.row = true),
            )
            .child(period_slot)
            .into_any_element()
    }

    /// The jump list under the period: each year's months, those with pictures to jump to.
    fn photo_jump_list(
        &self,
        timeline: &Timeline,
        run: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let current = timeline.runs.get(run).and_then(|r| r.period.month());
        let (width, height) = (self.measured.screen.0.width, self.measured.screen.0.height);
        let scrim = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("photo-jump-scrim")
                    .w(width)
                    .h(height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.close_photo_jump(cx);
                        }),
                    ),
            ),
        )
        .with_priority(1)
        .into_any_element();
        let rows: Vec<AnyElement> = timeline
            .months()
            .into_iter()
            .map(|(year, months)| {
                let cells: Vec<AnyElement> = months
                    .iter()
                    .enumerate()
                    .map(|(m, first)| {
                        let month = u8::try_from(m + 1).unwrap_or(1);
                        let here = current == Some((year, month));
                        month_cell(year, month, *first, here, cx)
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .child(
                        div()
                            .px(theme::s_6())
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(year.to_string()),
                    )
                    .child(div().flex().flex_wrap().children(cells))
                    .into_any_element()
            })
            .collect();
        let panel = div()
            .id("photo-jump")
            .debug_selector(|| "photo-jump".to_owned())
            .a11y(gpui::Role::Dialog, t!("photos.jump"))
            .occlude()
            .w(month_w() * 6. + theme::s_8() * 2.)
            .max_h(theme::scaled_px(380.))
            .overflow_y_scroll()
            .p(theme::s_8())
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .children(rows);
        let flyout = div()
            .absolute()
            .top(theme::h_ctl_sm() + theme::s_6())
            .left_0()
            .child(
                deferred(
                    anchored()
                        .anchor(gpui::Anchor::TopLeft)
                        .snap_to_window_with_margin(theme::s_8())
                        .child(crate::motion::appear(
                            div().child(panel),
                            "photo-jump-appear",
                            0.,
                            -crate::motion::NUDGE,
                        )),
                )
                .with_priority(2),
            )
            .into_any_element();
        vec![scrim, flyout]
    }
}

/// How an item's tile is drawn: picked, under the keyboard, at its own shape.
#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one tile, not a state machine"
)]
struct TileState {
    selected: bool,
    cursor: bool,
    focused: bool,
    exact: bool,
    /// The tile's width and height.
    size: (f32, f32),
    /// The folder is a network location whose pictures are not read (the setting is off): a
    /// picture shows its type's icon and name, not a blank tile that never fills.
    unread: bool,
}

/// `image` over a whole tile of `size`. In pixels, both ways: GPUI gives an image without a width
/// or height of its own the thumbnail's, whatever edges it is pinned to, so the tile would show
/// only the thumbnail's top left corner (#962); sized in percent it takes the picture's shape and
/// spills over the tiles under it.
fn tile_picture(image: Arc<RenderImage>, (w, h): (f32, f32)) -> gpui::Img {
    img(image).absolute().top_0().left_0().w(px(w)).h(px(h))
}

/// Over the picture: the selection's ring and wash, the keyboard's ring, or the hover's wash.
///
/// A ring is kept off the picture by a line of the list's own color inside it, so it reads on any
/// picture, one in the accent's own colors too.
fn selection_layer(state: TileState, radius: Pixels, group: &SharedString) -> AnyElement {
    let layer = div().absolute().inset_0().rounded(radius);
    let ring = |layer: gpui::Div, color| {
        layer.border_2().border_color(color).child(
            div()
                .absolute()
                .inset_0()
                .rounded(radius - px(2.))
                .border_2()
                .border_color(theme::surface()),
        )
    };
    if state.selected {
        let color = if state.focused {
            theme::signal()
        } else {
            theme::line_strong()
        };
        return ring(layer, color)
            .bg(theme::list_selection(state.focused))
            .into_any_element();
    }
    if state.cursor && state.focused {
        return ring(layer, theme::signal_line()).into_any_element();
    }
    layer
        .group_hover(group.clone(), |s| s.bg(theme::wash()))
        .into_any_element()
}

/// Whether a picture's tile is waiting for its thumbnail, so it stays blank (and shows its name
/// on hover) until then. A picture that is never read (a network location with its thumbnails
/// off) waits for nothing: its tile shows its type's icon and name, so it doesn't look broken.
const fn awaits_picture(is_image: bool, unread: bool) -> bool {
    is_image && !unread
}

/// Whether `image` is a thumbnail rather than a system icon, which is asked for at the size the
/// kind icon is drawn at: either side bigger than that. A tall strip's thumbnail can be as narrow
/// as an icon, but not as short.
fn is_picture(image: &RenderImage, icon: Pixels, scale: f32) -> bool {
    let size = image.size(0);
    let icon_px = crate::media::icon_source_px(f32::from(icon), scale);
    let pixels = |v: i32| u32::try_from(v).unwrap_or(0);
    // A photo's preview standing in for its thumbnail is one however small it is.
    pixels(size.width.0) > icon_px
        || pixels(size.height.0) > icon_px
        || crate::media::is_preview(image)
}

/// An icon in the middle of what `name` leaves of its tile.
fn icon_body(icon: AnyElement, name: Pixels) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .pb(name)
        .child(icon)
        .into_any_element()
}

/// A picture's name over its bottom, on a shade that fades in from clear above it,
/// so it reads as part of the picture rather than a label laid on it (the video player's scrim).
fn hover_name(name: NameText) -> AnyElement {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .pt(theme::s_24())
        .px(theme::s_8())
        .pb(theme::s_6())
        // All four: the top is clear anyway.
        .rounded(theme::r_photo())
        .bg(linear_gradient(
            180.,
            linear_color_stop(theme::video_scrim_clear(), 0.),
            linear_color_stop(theme::video_scrim(), 1.),
        ))
        .text_size(theme::fs_12())
        .text_color(theme::video_ink())
        .child(div().min_w_0().truncate().child(name))
        .into_any_element()
}

/// A folder's, a document's or a program's name, under its icon, on at most `lines`.
fn tile_name(name: NameText, lines: usize) -> AnyElement {
    div()
        .debug_selector(|| "photo-name".to_owned())
        .absolute()
        .left(theme::s_6())
        .right(theme::s_6())
        .bottom(theme::s_6())
        .text_center()
        .line_clamp(lines)
        .text_ellipsis()
        .text_size(theme::fs_12())
        .child(name)
        .into_any_element()
}

/// The play mark on a video's frame, so it isn't taken for a photo (#481).
fn play_mark() -> AnyElement {
    div()
        .debug_selector(|| "video-badge".to_owned())
        .absolute()
        .right(theme::s_6())
        .bottom(theme::s_6())
        .size(theme::s_24())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::R_FULL)
        .bg(theme::overlay())
        .shadow(theme::elev_tooltip())
        .child(
            svg()
                .path(Icon::PlayBadge.path())
                .size(theme::s_12())
                .text_color(theme::text()),
        )
        .into_any_element()
}

/// The bar over a wall whose pictures don't run through time: where the timeline would be, the
/// offer to sort them by date (newest first, as dates start), which brings it.
fn photo_sort_hint_bar(cx: &mut Context<Explorer>) -> AnyElement {
    let button = div()
        .id("photo-sort-by-date")
        .debug_selector(|| "photo-sort-by-date".to_owned())
        .a11y_button(t!("photos.sort_by_date"))
        .h(theme::h_ctl_sm())
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_6())
        .px(theme::s_8())
        .rounded(theme::r_8())
        .cursor_pointer()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
        .child(
            svg()
                .path(Icon::Sort.path())
                .size(theme::icon_sm())
                .text_color(theme::text_subtle()),
        )
        .child(t!("photos.sort_by_date").into_owned())
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            let column = arke_core::SortColumn::Modified;
            let sort = arke_core::SortSpec {
                column,
                ascending: column.starts_ascending(),
                ..this.sort
            };
            this.set_sort(sort, cx);
        }));
    div()
        .id("photo-timeline")
        .debug_selector(|| "photo-timeline".to_owned())
        .h(theme::h_photo_timeline())
        .flex_none()
        .flex()
        .items_center()
        .pl(theme::list_inset() - theme::s_8())
        .pr(theme::list_inset())
        .child(button)
        .into_any_element()
}

/// A month cell of the jump list's grid.
fn month_w() -> Pixels {
    theme::scaled_px(44.)
}

/// A month in the jump list: a picture's first in it to jump to, or dimmed without one.
fn month_cell(
    year: u16,
    month: u8,
    first: Option<usize>,
    current: bool,
    cx: &mut Context<Explorer>,
) -> AnyElement {
    let name = short_month(month);
    let cell = div()
        .id(("photo-month", usize::from(year) * 12 + usize::from(month)))
        .w(month_w())
        .h(theme::h_ctl_xs())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_4())
        .text_size(theme::fs_12());
    match first {
        Some(first) => cell
            .debug_selector(move || format!("photo-month-{year}-{month}"))
            .a11y_button(Period::Month { year, month }.label())
            .cursor_pointer()
            .text_color(theme::text())
            .when(current, |d| d.bg(theme::signal_wash()))
            .when(!current, |d| d.hover(|s| s.bg(theme::wash())))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.photo_jump(first, cx)))
            .child(name)
            .into_any_element(),
        None => cell
            .text_color(theme::text_disabled())
            .child(name)
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::awaits_picture;

    #[test]
    fn only_a_picture_that_will_be_read_waits_blank() {
        assert!(awaits_picture(true, false));
        // On a network location with thumbnails off, nothing will fill the tile.
        assert!(!awaits_picture(true, true));
        // Not a picture: never blank.
        assert!(!awaits_picture(false, false));
        assert!(!awaits_picture(false, true));
    }
}
