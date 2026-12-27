// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The favorite tiles' grid: how many tiles share a row, a tile and the shell it is dragged
//! in, the "Add to favorites" slot, and keeping whole rows of tiles in view.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, DragMoveEvent, ExternalPaths, MouseButton,
    MouseDownEvent, Pixels, SharedString, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::pin_drag::start_pin_drag;
use super::tree::row_look;
use super::{DraggedPin, FileDropTarget as _, Sidebar, TileLook};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::drop_policy::Role;
use crate::explorer::{DraggedFiles, TakesDrops as _};
use crate::settings::PinSlot;
use crate::theme;
use crate::workspace::pindrop::{self, PinArea, PinDrops as _};
use crate::workspace::sidebar_keys::{Movable, NavRow, Part};
use crate::workspace::{DraggedTab, Workspace};

/// Where the places' top edge goes so it doesn't cut a row of favorite tiles in half, all in the
/// list's unscrolled terms: the edge at `top` now; the tiles from `tiles.0` to `tiles.1` in
/// `rows` rows `gap` apart; the current folder's row from `here.0` to `here.1`, which must stay
/// in a view `view_h` high; the edge going no further than `max_top`. Back to the start of the cut
/// row first, else on to the next row (past the tiles when it is the last one: scrolling up shows
/// them, and the shadow under Home says there is more above). Never a half row. `None`: leave it
/// as it is.
fn tile_snap(
    top: f32,
    tiles: (f32, f32),
    rows: usize,
    gap: f32,
    here: (f32, f32),
    view_h: f32,
    max_top: f32,
) -> Option<f32> {
    if rows == 0 || top <= tiles.0 || top >= tiles.1 {
        return None;
    }
    let period = (tiles.1 - tiles.0 + gap) / rows as f32;
    let into = (top - tiles.0).rem_euclid(period);
    // In the gap between two rows, or a hair into one: nothing is cut.
    if into < 1. || into > period - gap - 1. {
        return None;
    }
    let shows_here = |t: f32| t <= max_top + 0.5 && here.0 >= t - 0.5 && here.1 <= t + view_h + 0.5;
    [top - into, (top + period - into).min(tiles.1)]
        .into_iter()
        .find(|&t| shows_here(t))
}

/// How much bigger a dragged tile is drawn under the pointer than in its slot: lifted off the grid.
pub(in crate::workspace) const TILE_LIFT: f32 = 1.1;

/// A favorite tile's height: the large ones (three a row) are taller.
pub(super) fn tile_height(large: bool) -> Pixels {
    theme::height_for_text(if large { 56. } else { 48. }, 1., 12.)
}

/// A favorite tile's icon size: the large ones have the larger icon.
pub(super) fn tile_icon_size(large: bool) -> Pixels {
    if large {
        theme::s_20()
    } else {
        theme::scaled_px(18.)
    }
}

impl Sidebar {
    /// The width of the places list last frame (an estimate from the sidebar's width before the
    /// first): the tiles' grid is as wide, and the rows of the trees under it.
    pub(super) fn places_width(&self) -> Pixels {
        let drawn = self.places_scroll.bounds().size.width;
        if drawn > px(0.) {
            drawn
        } else {
            theme::sidebar_full_width() - theme::s_12() - theme::s_8()
        }
    }

    /// The tile grid is `rows` rows high now. Scrolled out of sight above, a change in its height
    /// (the "Move to the tiles" slot opening a row while a list entry is dragged, a tile coming or
    /// going) scrolls with it, so the rows in view stay where they are, under the pointer.
    pub(super) fn keep_rows_under_tiles_still(&self, rows: usize, large: bool) {
        let height = if rows == 0 {
            0.
        } else {
            let rows = rows as f32;
            rows * f32::from(tile_height(large)) + (rows - 1.) * f32::from(theme::s_4())
        };
        let Some(was) = self.grid_height.replace(Some(height)) else {
            return;
        };
        let grew = height - was;
        if grew.abs() < 0.5 {
            return;
        }
        let scroll = self.tiles_scroll();
        // Laid out unscrolled: the top of the view in those terms follows the scroll.
        let view_top = scroll.bounds().top() - scroll.offset().y;
        if scroll
            .bounds_for_item(self.tiles_item.get())
            .is_none_or(|grid| grid.bottom() > view_top + px(0.5))
        {
            return;
        }
        let offset = scroll.offset();
        scroll.set_offset(gpui::point(offset.x, (offset.y - px(grew)).min(px(0.))));
    }

    /// A tile's size in the grid.
    pub(super) fn tile_size(&self, layout: TileLayout) -> gpui::Size<Pixels> {
        let per_row = layout.per_row() as f32;
        let gap = f32::from(theme::s_4());
        let width = (f32::from(self.places_width()) - gap * (per_row - 1.)) / per_row;
        gpui::size(px(width), tile_height(layout.large()))
    }

    /// How many of `count` tiles a row (`split_tiles`), in the width the places list had last
    /// frame (an estimate from the sidebar's width before the first).
    pub(super) fn tile_layout(&self, count: usize) -> TileLayout {
        split_tiles(self.places_width(), count)
    }

    /// Right after the places scrolled to the current folder's row (the frame before): when
    /// their top edge cuts through a row of favorite tiles, they scroll to a whole row
    /// ([`tile_snap`]) if the current folder's row stays in view. Scrolling to a row only ever
    /// moves as little as it needs, which often left the tiles under Home cut in half on start.
    pub(super) fn snap_tile_rows(&self) {
        if !self.snap_tiles.replace(false) {
            return;
        }
        // The tiles and that row in different lists (one moved below the tabs): nothing to line up.
        let Some((part, here)) = self.here_row.get() else {
            return;
        };
        if self.tiles_below.get() != (part == Part::Below) {
            return;
        }
        let scroll = self.tiles_scroll();
        // The tiles' item (under the Favorites heading); rows are laid out unscrolled, as in
        // `scrolling`.
        let (Some(tiles), Some(here)) = (
            scroll.bounds_for_item(self.tiles_item.get()),
            scroll.bounds_for_item(here),
        ) else {
            return;
        };
        let view = scroll.bounds();
        let view_top = f32::from(view.top());
        let Some(top) = tile_snap(
            view_top - f32::from(scroll.offset().y),
            (f32::from(tiles.top()), f32::from(tiles.bottom())),
            self.tile_rows.get(),
            f32::from(theme::s_4()),
            (f32::from(here.top()), f32::from(here.bottom())),
            f32::from(view.size.height),
            view_top + f32::from(scroll.max_offset().y),
        ) else {
            return;
        };
        scroll.set_offset(gpui::point(scroll.offset().x, px(view_top - top)));
    }

    /// Where the first `count` cells of the tile grid are, in grid order. `None` until every one
    /// has reported.
    pub(in crate::workspace) fn tile_slots(&self, count: usize) -> Option<Vec<Bounds<Pixels>>> {
        (0..count)
            .map(|cell| self.favorite_drag.tile_cell(cell))
            .collect()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "a tile needs its place, label, icon and state, drawn top to bottom"
    )]
    pub(super) fn render_tile(
        &self,
        ix: usize,
        path: &Path,
        label: String,
        (icon, custom): (Icon, Option<Arc<gpui::RenderImage>>),
        here: bool,
        layout: TileLayout,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let large = layout.large();
        let folder = (path, Role::Favorite);
        let drops = Workspace::favorite_drop_place(folder, true, ix, self.workspace.clone());
        // Under a drag it takes the icon grows, in the room it always has.
        let room = tile_icon_size(large);
        let size = self.swollen(drops.name(), room, cx);
        let landing = crate::explorer::landing(drops.name(), cx);
        // The folder's own icon from its desktop.ini (#274) in its own colors, else the place's.
        let glyph = match custom {
            Some(image) => crate::explorer::file_icon(image, size),
            None => crate::assets::place_visual(
                path,
                icon,
                size,
                if here {
                    theme::signal()
                } else {
                    theme::text_muted()
                },
            ),
        };
        let open = path.to_path_buf();
        let tab_path = path.to_path_buf();
        let menu_path = path.to_path_buf();
        let row_menu = path.to_path_buf();
        let renaming = self.favorite_rename_box(path);
        let renamed = renaming.is_some();
        // Renaming (#259): the name turns into the box, inside the tile. The box is taller than
        // the name, which keeps its room, so the icon stays put (#1045).
        let name = match renaming {
            Some(input) => div()
                .relative()
                .w_full()
                .child(div().invisible().truncate().child(label.clone()))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .px(theme::s_2())
                        .flex()
                        .items_center()
                        .child(crate::place_names::rename_box(input)),
                )
                .into_any_element(),
            None => div()
                .max_w_full()
                .px(theme::s_4())
                .truncate()
                .child(label.clone())
                .into_any_element(),
        };
        let workspace = self.workspace.clone();
        let dragged = DraggedPin {
            path: path.to_path_buf(),
            label: label.clone().into(),
            icon,
            from_tile: true,
            look: Some(TileLook {
                size: self.tile_size(layout),
                large,
                here,
            }),
        };
        let tile = div()
            .id(SharedString::from(format!("tile-{}", path.display())))
            .a11y_lazy(gpui::Role::TreeItem, || label.clone())
            .debug_selector(move || format!("tile {label}"))
            // "Selected" only on the current place, as on tree rows.
            .when(here, |d| d.aria_selected(true))
            .h(tile_height(large))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(if large { theme::s_4() } else { theme::s_2() })
            .rounded(theme::r_8())
            .cursor_pointer()
            .text_size(theme::fs_12())
            .relative()
            // No frame, and no fill at rest: a frame says "a group" (`groups.rs`). Only the current
            // place and the one under the pointer are filled.
            .when(here, |d| {
                // The current place is marked as in the list and the tree, by the tile once its
                // highlight has travelled here (#605).
                let glide = &self.places_glide;
                d.when(!glide.moving(), |d| d.bg(theme::selection()))
                    .child(glide.mark(row_look()))
                    .text_color(theme::text())
            })
            .when(!here, |d| {
                d.text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
            })
            .child(
                div()
                    .relative()
                    .size(room)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(glyph)
                    .children(landing),
            )
            .child(name)
            .with_file_drop(drops, cx)
            // Drag to reorder (live, see `tile_drag_shell`) or onto the list below.
            .on_drag(dragged, move |dragged, grab, _, cx| {
                start_pin_drag(&workspace, dragged, grab, cx)
            })
            // Only a list entry highlights its target; tiles make room instead.
            .drag_over::<DraggedPin>(|s, dragged, _, _| {
                if dragged.from_tile {
                    s
                } else {
                    s.bg(theme::signal_wash())
                }
            })
            .on_drop(self.on_window(move |this, dragged: &DraggedPin, window, cx| {
                cx.stop_propagation();
                let slot = crate::settings::PinSlot::Tile(ix);
                if dragged.from_tile {
                    // The tiles already reordered live while it moved: the drop only settles it.
                    this.drop_tile(&dragged.path, window, cx);
                } else {
                    this.place_pin(&dragged.path, slot, cx);
                }
            }))
            .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                this.open_clicked(open.clone(), e.modifiers(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(move |this, e: &MouseDownEvent, window, cx| {
                    this.open_middle_clicked(tab_path.clone(), e.modifiers, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, window, cx| {
                    let menu = this.favorite_menu(&menu_path, cx);
                    this.open_folder_menu(e.position, menu, false, window, cx);
                }),
            )
            // Not over its own rename box.
            .when(!renamed, |d| {
                d.tooltip(crate::workspace::tooltip(
                    t!("sidebar.tile_tooltip", path = path.display()).to_string(),
                ))
            });
        let open = path.to_path_buf();
        self.nav_row(
            tile,
            SharedString::from(format!("tile-{}", path.display())),
            here,
            move || NavRow {
                depth: 1,
                expanded: None,
                open: Rc::new(move |this, window, cx| {
                    this.open_clicked(open.clone(), gpui::Modifiers::default(), window, cx);
                }),
                expand: None,
                menu: Some(Rc::new({
                    let path = row_menu.clone();
                    move |this, cx| this.favorite_menu(&path, cx)
                })),
                // Shift+Alt with the arrows moves it among the tiles (#836).
                pin: Some(Movable::Favorite(row_menu, PinSlot::Tile(ix))),
                section: None,
            },
            self.workspace.clone(),
        )
    }

    /// Wraps a favorite tile like [`Workspace::tab_drag_shell`]: reports drag bounds and slides it from
    /// its old slot after a reorder. The dragged tile's slot stays empty (the tile is under the
    /// pointer), keeping its place in the grid.
    ///
    /// `ix` is the tile's slot among all the favorites (some are rows, #174), `cell` its place in
    /// the grid.
    pub(super) fn tile_drag_shell(
        &self,
        ix: usize,
        cell: usize,
        path: &Path,
        tile: impl IntoElement + Styled + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dragged = self.favorite_drag.tile.as_deref() == Some(path) && cx.has_active_drag();
        let key = path.to_path_buf();
        // Sliding from its old slot: only the drawing moves, like a tab's slide; the cell holds
        // still and reports where it is laid out.
        let inner = self.favorite_drag.tiles.item(
            key.clone(),
            crate::reorder::draggable(tile, dragged).into_any_element(),
        );
        // A folder or tab over its edge (all of it, for a tab) goes in beside it
        // (`workspace/pindrop.rs`).
        let mark = self
            .pin_target
            .mark()
            .filter(|m| self.pin_target.slot().is_some() && m.area == PinArea::Tiles && m.ix == ix)
            .map(|m| pindrop::insertion_mark(true, m.before));
        div()
            .id(("tile-slot", ix))
            .debug_selector(move || format!("tile-slot-{ix}"))
            .relative()
            .on_drag_move(self.on_window(
                move |this, e: &DragMoveEvent<DraggedPin>, _: &mut Window, cx| {
                    this.on_tile_drag_move(cell, &key, e, cx);
                },
            ))
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                    this.pin_hover(PinArea::Tiles, ix, e, cx);
                }),
            )
            .with_pin_drops(&self.workspace)
            .child(inner)
            .children(mark)
            .when(dragged, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .debug_selector(|| "tile-gap".to_owned()),
                )
            })
            .into_any_element()
    }

    /// The favorite tiles' grid, under the Favorites heading. A folder or tab over it washes it
    /// over, and an "Add to favorites" slot follows the last tile (`workspace/pindrop.rs`).
    pub(super) fn render_tile_grid(
        &self,
        tiles: Vec<AnyElement>,
        tile_count: usize,
        layout: TileLayout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let add_slot = self.render_add_favorite_slot(tile_count, tiles.len(), layout, cx);
        let tile_rows = tiles.len().div_ceil(layout.per_row());
        self.tile_rows.set(tile_rows);
        let slot_row = add_slot.as_ref().is_some_and(|(_, own_row)| *own_row);
        self.keep_rows_under_tiles_still(tile_rows + usize::from(slot_row), layout.large());
        let add_slot = add_slot.map(|(slot, _)| slot);
        div()
            .id("pin-tiles")
            .debug_selector(|| "pin-tiles".to_owned())
            .when_some(
                self.favorite_drag
                    .grid_hold
                    .filter(|_| self.favorite_drag.pin_dragging && cx.has_active_drag()),
                |d, height| d.min_h(px(height)),
            )
            .grid()
            .grid_cols(u16::try_from(layout.per_row()).unwrap_or(3))
            .gap(theme::s_4())
            .rounded(theme::r_8())
            .when(add_slot.is_some() || self.list_invites_tiles(cx), |d| {
                d.bg(theme::signal_wash())
                    .child(div().absolute().debug_selector(|| "tiles-invite".to_owned()))
            })
            .children(tiles)
            .children(add_slot)
            .on_drag_move(self.on_window(|this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                this.tiles_hover(e, cx);
            }))
            // A favorite from the list over the space after the last tile becomes one again.
            .on_drag_move(self.on_window(|this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                this.pin_over_tiles(e, cx);
            }))
            .on_drag_move(self.on_window(|this, e: &DragMoveEvent<DraggedFiles>, _, cx| {
                this.tiles_hover(e, cx);
            }))
            .on_drag_move(self.on_window(|this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                this.tiles_hover(e, cx);
            }))
            // Between the tiles: the dragged folders join them at the end.
            .drop_target(Workspace::favorites_gap_place(
                PinSlot::Tile(tile_count),
                "fav-tiles", self.workspace.clone()))
            .with_pin_drops(&self.workspace)
            .on_drop(self.on_window(move |this, dragged: &DraggedPin, window, cx| {
                this.drop_pin_between_tiles(dragged, tile_count, window, cx);
            }))
            .into_any_element()
    }

    /// The "Add to favorites" slot after the last tile while something that can be added is over
    /// the tiles. `count` is the number of favorites (its slot), `drawn` the tiles in the grid.
    /// It takes the rest of the last row, or a row of its own when its name doesn't fit there,
    /// so the name is never cut (a single cell is too narrow for it in any language).
    pub(super) fn render_add_favorite_slot(
        &self,
        count: usize,
        drawn: usize,
        layout: TileLayout,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, bool)> {
        // One sign at a time: at a tile's edge the insertion mark says where it goes.
        let marked = self.pin_target.slot().is_some()
            && self
                .pin_target
                .mark()
                .is_some_and(|m| m.area == PinArea::Tiles);
        // A favorite dragged from the list: the tiles show it can go up there from the start of
        // the drag, not only once it is over them (it becomes a tile on entering one).
        // Only one that started in the list: a tile dragged down into the list leaves the tiles
        // just closing its gap, nothing to add there.
        let from_list = self.favorite_drag.pin_dragging
            && cx.has_active_drag()
            && self.favorite_drag.pin_from_list()
            && !self.favorite_drag.started_on_tile();
        if !(pindrop::over_tiles(cx) || from_list) || marked {
            return None;
        }
        let hot = self.pin_target.slot() == Some(PinSlot::Tile(count));
        let slot = PinSlot::Tile(count);
        // A favorite from the list is one already: it moves up, not in.
        let label = if from_list {
            t!("sidebar.move_to_tiles")
        } else {
            t!("sidebar.add_favorite")
        }
        .into_owned();
        let per_row = u16::try_from(layout.per_row()).unwrap_or(3);
        let free = per_row - u16::try_from(drawn % usize::from(per_row)).unwrap_or(0);
        let cells = f32::from(free);
        let room = self.tile_size(layout).width * cells + theme::s_4() * (cells - 1.)
            - theme::s_4() * 3.
            - theme::icon_sm();
        let fits = cx
            .text_system()
            .line_wrapper(theme::ui_font_at(gpui::FontWeight::NORMAL), theme::fs_11())
            .should_truncate_line(&label, room, "", gpui::TruncateFrom::End)
            .is_none();
        // A row of its own when it doesn't fit beside the last tiles.
        let own_row = !fits || free == per_row;
        // For a favorite taken from the list, a row of its own would push the list down under
        // the pointer the moment it is taken: the tiles just wash over instead
        // (`Workspace::list_invites_tiles`), and take it on any tile.
        if from_list && own_row && !pindrop::over_tiles(cx) {
            return None;
        }
        Some((
            div()
                .id("tile-add-favorite")
                .debug_selector(|| "tile-add-favorite".to_owned())
                .col_span(if fits { free } else { per_row })
                .h(tile_height(layout.large()))
                .flex()
                .items_center()
                .justify_center()
                .gap(theme::s_4())
                .px(theme::s_4())
                .rounded(theme::r_8())
                .border_1()
                .border_dashed()
                .border_color(if hot {
                    theme::signal()
                } else {
                    theme::signal_line()
                })
                .when(hot, |d| d.bg(theme::signal_wash()))
                .text_size(theme::fs_11())
                .text_color(theme::text())
                .child(
                    svg()
                        .path(Icon::Plus.path())
                        .flex_none()
                        .size(theme::icon_sm())
                        .text_color(theme::signal()),
                )
                .child(div().min_w_0().truncate().child(label))
                .on_drag_move(
                    self.on_window(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                        this.pin_hover_at(slot, e, cx);
                    }),
                )
                .on_drag_move(
                    self.on_window(move |this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                        this.pin_hover_at(slot, e, cx);
                    }),
                )
                .drop_target(Workspace::favorites_gap_place(
                    slot,
                    "fav-add",
                    self.workspace.clone(),
                ))
                .with_pin_drops(&self.workspace)
                .into_any_element(),
            own_row,
        ))
    }
}

/// How many favorite tiles share a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TileLayout {
    per_row: usize,
}

impl TileLayout {
    /// Three or fewer a row: the taller tiles with the larger icon.
    pub(super) const fn large(self) -> bool {
        self.per_row <= 3
    }

    pub(super) const fn per_row(self) -> usize {
        self.per_row
    }
}

/// The narrowest a tile's name gets before it is cut to a few letters ("Descargas", "EVO1 (C:)",
/// four or five CJK characters), at 100%.
const TILE_NAME_MIN: f32 = 56.;

/// Lays out `count` favorite tiles in a places list `list` wide: never more a row than leave each
/// tile room for a readable name, four at most, two at least (#371: eight favorites went four a
/// row in the default sidebar, their names cut to "Des…"). Where both four and three fit, the one
/// whose last row is fuller: six go three and three, eight four and four. Every favorite is a
/// tile: where a folder goes (the tiles or the list below) is the user's choice, by dragging it or
/// "Move to the list". A name too long for its tile is cut off, and the tile's tooltip shows the
/// whole path. (Up to 0.8 such a favorite was drawn as a row instead, #174, which looked like the
/// list but wasn't.)
fn split_tiles(list: Pixels, count: usize) -> TileLayout {
    let min = theme::width_for_text(TILE_NAME_MIN);
    let per_row = match [4, 3]
        .into_iter()
        .find(|&n| tile_text_width(list, n) >= min)
    {
        Some(4) if last_row_fill(count, 3) > last_row_fill(count, 4) => 3,
        Some(n) => n,
        None => 2,
    };
    TileLayout { per_row }
}

/// How full the last of the rows `count` tiles take `per_row` a row is, in twelfths (exact for
/// three and four a row).
const fn last_row_fill(count: usize, per_row: usize) -> usize {
    match count % per_row {
        0 => 12,
        left => left * 12 / per_row,
    }
}

/// Room for a tile's name when `per_row` tiles share a row `list` wide.
fn tile_text_width(list: Pixels, per_row: usize) -> Pixels {
    let per_row = per_row as f32;
    let gap = f32::from(theme::s_4());
    let tile = (f32::from(list) - gap * (per_row - 1.)) / per_row;
    // The name's own padding, on both sides.
    px(tile - gap * 2.)
}

#[cfg(test)]
impl Workspace {
    /// How much bigger a dragged tile is drawn under the pointer.
    pub(crate) const fn tile_lift_for_test() -> f32 {
        TILE_LIFT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_row_cut_by_the_top_edge_is_shown_whole_or_scrolled_past() {
        // Two rows of 56 px tiles 4 px apart (0 to 116), a view 652 px high that can start at
        // most at 118.
        let tiles = (0., 116.);
        let snap = |top: f32, rows: usize, here: (f32, f32)| {
            tile_snap(top, tiles, rows, 4., here, 652., 118.)
        };
        // The second row cut 18 px in: back to its start while the current row stays in view.
        assert_eq!(snap(78., 2, (500., 532.)), Some(60.));
        // The current row would drop out at the bottom (the start in German at S:\Studio): on
        // past the last row, no half row left at the top.
        assert_eq!(snap(78., 2, (698., 730.)), Some(116.));
        // Three rows (0 to 176), the first cut: on to the second.
        let three = tile_snap(30., (0., 176.), 3, 4., (658., 690.), 652., 200.);
        assert_eq!(three, Some(60.));
        // At a row's start, in the gap between rows, above or past the tiles: nothing to do.
        assert_eq!(snap(60., 2, (500., 532.)), None);
        assert_eq!(snap(57., 2, (500., 532.)), None);
        assert_eq!(snap(0., 2, (500., 532.)), None);
        assert_eq!(snap(116., 2, (500., 532.)), None);
        assert_eq!(snap(78., 0, (500., 532.)), None);
    }

    /// The sidebar's width caps how many tiles a row (#371): four where each still has room for a
    /// readable name, else three, else two. Where four fit, three when that fills the last row
    /// more.
    #[test]
    fn the_width_decides_how_many_tiles_a_row() {
        let per_row = |list: f32, count: usize| split_tiles(px(list), count).per_row();
        // The default sidebar (a places list about 232 wide): three, not four cut to "Des…".
        assert_eq!(per_row(232., 8), 3);
        assert_eq!(per_row(232., 12), 3);
        // Wide enough for four: whichever fills the last row more, four on a tie.
        assert_eq!(per_row(284., 8), 4);
        assert_eq!(per_row(284., 6), 3);
        assert_eq!(per_row(364., 6), 3);
        assert_eq!(per_row(364., 7), 4);
        assert_eq!(per_row(364., 9), 3);
        assert_eq!(per_row(364., 12), 4);
        // Dragged narrow: two.
        assert_eq!(per_row(170., 8), 2);
        assert!(split_tiles(px(284.), 6).large());
        assert!(!split_tiles(px(284.), 8).large());
    }
}
