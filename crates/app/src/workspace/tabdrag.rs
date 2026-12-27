// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tab reordering by drag. Dragging over another tab swaps it immediately and the displaced tabs
//! slide into place, like browsers and Arc, with the favorites' drag (`arke_ui::reorder`): the
//! dragged tab's place stays empty while its copy follows the pointer, and let go over the tabs
//! it glides into its place.
//!
//! - Each tab reports its bounds during the drag (`on_drag_move`); crossing a tab's midline moves the dragged tab there.
//! - Swaps use FLIP: the new layout applies at once and tabs animate from their old positions.
//!   Hit testing uses the outer bounds without the animation offset, so sliding tabs do not cause flicker.
//! - Once the cursor leaves the tab strip (e.g. to drop on the right half for split view) swapping stops.
//! - Pinning by drag: while an unpinned tab is dragged a "Drop here to pin" zone shows at the top of
//!   the tab list (in place of the New tab row, so nothing shifts) or under the start of the
//!   horizontal strip. A pinned tab dragged past the end of the pinned group is unpinned there.
//!
//! Favorite tiles reorder the same way on their grid, like app icons on a phone: the dragged tile
//! is lifted under the pointer and leaves an empty slot; entering another tile moves that slot
//! there (saved right away), and the others slide over from their old slots. Dropped, the tile
//! glides from under the pointer into its slot.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, Bounds, Context, DragMoveEvent, IntoElement, Pixels, Point, Styled, Window,
    div, prelude::*, svg,
};
use rust_i18n::t;

use crate::assets::Icon;
use crate::explorer::DropPlace;
use crate::explorer::drop_policy::{Role, Target};
use crate::reorder::Reorder;
use crate::settings::{FavoriteGroup, Settings};
use crate::theme;

use super::sidebar::{DraggedPin, Sidebar};
use super::{DraggedTab, Workspace};

/// The key of tab `id`'s countdown while files rest over it.
fn tab_spring_key(id: u64) -> String {
    format!("tab:{id}")
}

/// Stable tab identity, so animations survive reordering.
pub(super) fn next_tab_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Drag state of the tabs.
#[derive(Default)]
pub(super) struct TabDrag {
    /// Tab being dragged; dropping on the right half of the content area splits, like Arc.
    pub(super) tab: Option<usize>,
    /// The tabs' drag to reorder, by tab id: the dragged tab's place stays empty, the others
    /// slide. Shared with the sidebar, which draws the tabs in its list (`TabsSnapshot`).
    pub(super) tabs: std::rc::Rc<Reorder<u64>>,
    /// Already swapped during this mouse move; blocks further swaps until the next frame.
    moved: bool,
    /// The tabs as they were when a tab drag started: the drag reorders them live, and Esc puts
    /// them back. Dropped when the drag ends.
    pub(super) tabs_origin: Option<TabsOrigin>,
    /// The tab the last single click on a tab landed on (`Workspace::tab_clicked`): a double
    /// click closes a tab only when both of its clicks are on it (#471).
    pub(super) clicked: Option<u64>,
}

/// Where the tabs were when a tab drag started.
pub(super) struct TabsOrigin {
    /// The tabs, in order.
    tabs: Vec<TabOrigin>,
    /// The tab in use.
    active: Option<u64>,
    /// The tabs the window's two sides showed.
    shown: Option<[u64; 2]>,
}

/// What a drag can change of a tab, as it was when the drag started.
struct TabOrigin {
    id: u64,
    pinned: bool,
    /// The pinned tab's own name, which goes with the pin.
    name: Option<String>,
    /// Whether it was on the right side.
    right: bool,
}

/// Drag state of the favorites (the tiles and the list), the sidebar's own
/// (`Sidebar::favorite_drag`).
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of one drag (a pin held, swapped this move, from the tiles, outside the sidebar), not a state machine"
)]
pub(super) struct FavoriteDrag {
    /// Dragging a pinned folder, or a group by its title; an empty list needs a drop target.
    pub(super) pin_dragging: bool,
    /// Already swapped during this mouse move; blocks further swaps until the next frame.
    moved: bool,
    /// Favorite tile being dragged (its slot is left empty).
    pub(super) tile: Option<PathBuf>,
    /// Favorite being dragged, from the tiles or the list: dropped outside the sidebar, it leaves
    /// the favorites (`workspace/sidebar.rs`).
    pin: Option<PathBuf>,
    /// The group of favorites being dragged, by its name; then no favorite is.
    group: Option<String>,
    /// That favorite is outside the sidebar now: its copy under the pointer shows it would go.
    pin_out: bool,
    /// Last reported bounds of each cell of the tile grid, in grid order (outer, without the
    /// sliding offset). Kept per cell, not per tile: a cell stays put whichever tile is in it, so
    /// a reorder never reads where a tile was before the last one.
    tile_cells: HashMap<usize, Bounds<Pixels>>,
    /// The tiles' drag to reorder: the dragged tile's cell stays empty, the others slide (across
    /// rows too).
    pub(super) tiles: Reorder<PathBuf>,
    /// Bumped each time the dragged favorite turns from a list entry into a tile or back: its copy
    /// under the pointer changes shape then.
    morph: u64,
    /// A tile cell's size, for drawing a list entry that became a tile.
    tile_size: Option<gpui::Size<Pixels>>,
    /// The favorites as they were when the drag started (the drag reorders them live): let go
    /// where nothing takes it, or cancelled (Esc), they go back to this; removed, Undo puts the
    /// favorite back where it was. Taken by a drop that keeps the new order.
    pub(super) origin: Option<PinSnapshot>,
    /// The dragged favorite started on the tiles (`start_tile`).
    from_tile: bool,
    /// The tiles' height when a tile was taken: kept while it is dragged, so a tile gone to the
    /// list leaves the tiles no shorter (the rows under them don't jump up) and the place it left
    /// is still there to take it back.
    pub(super) grid_hold: Option<f32>,
    /// The rows of the places list (the favorites' list and everything under it) slide to their
    /// new places as the favorites change under the drag, like the tiles. The dragged entry's row
    /// is drawn as the gap where it lands (`workspace/sidebar.rs`), so none is lifted here.
    pub(super) rows: Reorder<PlaceRow>,
}

/// A row of the sidebar's places list, as [`FavoriteDrag::rows`] knows it across a change: a pinned
/// folder (`n`-th row of it, its folders under it when it is expanded), and the rows after the
/// favorites (the Recycle Bin and the Shelf as built, sections of their own since 0.13), by their
/// place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum PlaceRow {
    Pinned(PathBuf, usize),
    /// The block of a group of favorites (#1272), by its name. Its favorites' rows are drawn in it,
    /// each one of the kind above: a row's slide is measured from where the block is drawn, so it
    /// moves with the block and on its own only by what changed within it.
    Group(String),
    After(usize),
}

/// The favorites, as saved (`Settings::favorites`, `Settings::pinned` and its groups).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PinSnapshot {
    favorites: Option<Vec<PathBuf>>,
    pinned: Vec<PathBuf>,
    groups: Vec<FavoriteGroup>,
}

impl PinSnapshot {
    pub(super) fn of(settings: &Settings) -> Self {
        Self {
            favorites: settings.favorites.clone(),
            pinned: settings.pinned.clone(),
            groups: settings.favorite_groups.clone(),
        }
    }

    /// Puts the favorites back the way they were.
    pub(super) fn restore(self, settings: &mut Settings) {
        settings.favorites = self.favorites;
        settings.pinned = self.pinned;
        settings.favorite_groups = self.groups;
    }
}

impl TabDrag {
    /// Called on each frame, before the tabs are built, so the next mouse move may swap again.
    pub(super) fn frame(&mut self) {
        self.moved = false;
        self.tabs.frame(self.tab.is_some());
    }
}

impl FavoriteDrag {
    /// Called on each frame, before the favorites are built, so the next mouse move may move
    /// one again.
    pub(super) const fn frame(&mut self) {
        self.moved = false;
    }

    /// A drag of the favorite at `path` starts, from the tiles (`tile`) or the list, taken hold of
    /// at `grab`.
    pub(super) fn start_tile(&mut self, path: PathBuf, tile: bool, grab: Point<Pixels>) {
        self.from_tile = tile;
        self.tile = tile.then(|| path.clone());
        if tile {
            self.tiles.lift(path.clone(), grab);
        } else {
            // From the list: the tiles make room once it comes up there.
            self.tiles.watch(grab);
        }
        self.pin = Some(path);
        self.group = None;
        self.pin_out = false;
        self.rows.watch(grab);
        // The grid may have moved since the last drag (a wider sidebar): every cell reports again.
        self.tile_cells.clear();
    }

    /// A drag of the group called `name` starts, taken hold of by its title at `grab`.
    pub(super) fn start_group(&mut self, name: String, grab: Point<Pixels>) {
        self.end_tile();
        self.from_tile = false;
        self.group = Some(name);
        self.rows.watch(grab);
    }

    /// The group being dragged, if one is.
    pub(super) fn dragged_group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    /// The pin drag ended (dropped or cancelled). Slides still running finish.
    pub(super) fn end_tile(&mut self) {
        self.tile = None;
        self.pin = None;
        self.group = None;
        self.pin_out = false;
        self.grid_hold = None;
        self.tiles.end();
        self.rows.end();
    }

    /// A favorite from the list is being dragged (not yet a tile).
    pub(super) const fn pin_from_list(&self) -> bool {
        self.pin.is_some() && self.tile.is_none()
    }

    /// The dragged favorite is a tile now (the tiles leave its cell empty), or a list entry
    /// (`None`, its row left empty).
    pub(super) fn set_tile(&mut self, tile: Option<PathBuf>) {
        if self.tile.is_some() != tile.is_some() {
            self.morph += 1;
        }
        self.tiles.set_lifted(tile.clone());
        self.tile = tile;
    }

    /// The dragged favorite is a tile at the moment.
    pub(super) const fn is_tile_now(&self) -> bool {
        self.tile.is_some()
    }

    /// The dragged favorite was a tile when the drag started (else a list entry). Only the other
    /// area shows where it can go: the one it left just closes its gap.
    pub(super) const fn started_on_tile(&self) -> bool {
        self.from_tile
    }

    /// Changes each time the dragged favorite changes shape.
    pub(super) const fn morph(&self) -> u64 {
        self.morph
    }

    /// A tile cell's size, as last reported.
    pub(super) const fn tile_size(&self) -> Option<gpui::Size<Pixels>> {
        self.tile_size
    }

    /// Whether something already moved on this mouse move.
    pub(super) const fn moved_now(&self) -> bool {
        self.moved
    }

    /// Something moved: no other move until the next frame.
    pub(super) const fn mark_moved(&mut self) {
        self.moved = true;
    }

    /// Where grid cell `cell` was last reported, if it was.
    pub(super) fn tile_cell(&self, cell: usize) -> Option<Bounds<Pixels>> {
        self.tile_cells.get(&cell).copied()
    }

    /// The favorite being dragged, if any.
    pub(super) fn dragged_pin(&self) -> Option<&Path> {
        self.pin.as_deref()
    }

    /// Whether the dragged favorite is outside the sidebar, where letting go removes it.
    pub(super) const fn pin_out(&self) -> bool {
        self.pin_out
    }

    /// The pointer went outside the sidebar or back over it; returns whether that changed.
    pub(super) const fn set_pin_out(&mut self, out: bool) -> bool {
        let changed = self.pin.is_some() && self.pin_out != out;
        if changed {
            self.pin_out = out;
        }
        changed
    }
}

/// Whether dragging `from` past `over` (start and length along the strip) at `pos` should move it.
/// The cursor has to cross the midline in either direction so touching an edge does not swap.
pub(super) fn crosses(from: usize, over: usize, pos: f32, start: f32, len: f32) -> bool {
    let mid = start + len / 2.;
    (from < over && pos > mid) || (from > over && pos < mid)
}

impl Workspace {
    /// A tab reports its bounds during a drag: the dragged tab moves here once its midline is
    /// crossed.
    fn on_tab_drag_move(&mut self, id: u64, e: &DragMoveEvent<DraggedTab>, cx: &mut Context<Self>) {
        let Some(from) = self.tab_drag.tab else {
            return;
        };
        let Some(over) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        // Over the other side's strip, the strip takes it there (`on_tab_over_strip`).
        if over == from || self.tab_drag.moved || self.is_right(over) != self.is_right(from) {
            return;
        }
        let horizontal = Self::horizontal_tabs(cx);
        let p = e.event.position;
        let b = e.bounds;
        // The cursor must be on the tab strip (within this tab on the cross axis), and among the
        // tabs: on its way up to the favorites over the sidebar, the tab stays where it is.
        let among_tabs = self
            .tab_layout
            .borrow()
            .area()
            .is_none_or(|area| area.contains(&p));
        let inside = among_tabs
            && if horizontal {
                p.y >= b.top() && p.y <= b.bottom()
            } else {
                p.x >= b.left() && p.x <= b.right()
            };
        let (pos, start, len) = if horizontal {
            (p.x, b.left(), b.size.width)
        } else {
            (p.y, b.top(), b.size.height)
        };
        if !inside || !crosses(from, over, pos.into(), start.into(), len.into()) {
            return;
        }
        self.reorder_dragged_tab(from, over, cx);
    }

    /// A tab dragged over the strip of side `right`, coming from the other side: it goes over
    /// there at once, between the tabs under the pointer, and that side shows it. The last tab
    /// of its side only goes when it is let go, as the side goes with it.
    pub(super) fn on_tab_over_strip(
        &mut self,
        right: bool,
        e: &DragMoveEvent<DraggedTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = e.event.position;
        let Some(from) = self.tab_drag.tab else {
            return;
        };
        if self.tab_drag.moved
            || !self.two_strips()
            || self.is_right(from) == right
            || !e.bounds.contains(&at)
            || self.side_range(!right).len() < 2
        {
            return;
        }
        self.tab_to_strip(from, right, at, window, cx);
        self.tab_drag.tab = Some(self.active);
        self.tab_drag.moved = true;
    }

    /// Moves tab `from` to side `right`, between the tabs of its strip at `at`.
    fn tab_to_strip(
        &mut self,
        from: usize,
        right: bool,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = self.strip_index(at, right, cx);
        self.tab_drag.tabs.moving();
        self.move_to_side(from, right, Some(slot), cx);
        self.focus_active(window, cx);
    }

    /// A tab let go on the strip of side `right` (`None`: the only strip): from the other side it
    /// goes over there, else it ends where the drag has it, or with `end` after the last tab.
    pub(super) fn drop_tab_on_strip(
        &mut self,
        right: Option<bool>,
        end: bool,
        dragged: &DraggedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The tab may already have moved during the drag; use its current index.
        let from = self.tab_drag.tab.take().unwrap_or(dragged.ix);
        let Some(id) = self.tabs.get(from).map(|t| t.id) else {
            return;
        };
        if let Some(right) = right.filter(|&right| self.is_right(from) != right) {
            self.tab_to_strip(from, right, window.mouse_position(), window, cx);
        } else if end {
            // The tabs after it slide over.
            self.tab_drag.tabs.moving();
            self.move_tab(from, self.tabs.len(), cx);
        }
        // It glides from under the pointer into its place.
        self.tab_drag.tabs.settle(id, window.mouse_position(), 1.);
        cx.notify();
    }

    /// A tab drag starts: the tabs' order as it is, for Esc to put back.
    pub(super) fn note_tabs_origin(&mut self) {
        self.tab_drag.tabs_origin = Some(TabsOrigin {
            tabs: self
                .tabs
                .iter()
                .map(|t| TabOrigin {
                    id: t.id,
                    pinned: t.pinned,
                    name: t.name.clone(),
                    right: t.right,
                })
                .collect(),
            active: self.tabs.get(self.active).map(|t| t.id),
            shown: self.sides.as_ref().map(|s| s.shown),
        });
    }

    /// Esc during a tab drag: the tabs go back to the order (and pinned group, with their names, and
    /// side) they had when it started, the tab in use then back in front.
    pub(super) fn restore_tabs_origin(&mut self, cx: &mut Context<Self>) {
        let Some(origin) = self.tab_drag.tabs_origin.take() else {
            return;
        };
        let mut left = std::mem::take(&mut self.tabs);
        let mut tabs = Vec::with_capacity(left.len());
        for was in origin.tabs {
            if let Some(ix) = left.iter().position(|t| t.id == was.id) {
                let mut tab = left.remove(ix);
                tab.pinned = was.pinned;
                tab.name = was.name;
                tab.right = was.right;
                tabs.push(tab);
            }
        }
        // Opened while it was dragged (none can be, but none is lost either).
        tabs.extend(left);
        self.tabs = tabs;
        if let Some(ix) = origin
            .active
            .and_then(|id| self.tabs.iter().position(|t| t.id == id))
        {
            self.active = ix;
        }
        if let (Some(sides), Some(shown)) = (&mut self.sides, origin.shown) {
            sides.shown = shown;
        }
        // They slide back from where they are drawn.
        self.tab_drag.tabs.moving();
        cx.notify();
    }

    fn reorder_dragged_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        // A pinned tab dragged onto the tabs below the pinned group leaves the group there.
        // Otherwise pinned tabs only reorder among themselves, the others below them.
        let unpin = self.tabs.get(from).is_some_and(|t| t.pinned)
            && self.tabs.get(to).is_some_and(|t| !t.pinned);
        if unpin {
            self.tabs[from].pinned = false;
            self.tabs[from].name = None;
            cx.notify();
        }
        let to = self.clamp_move(from, to);
        if to == from {
            return;
        }
        // The tabs that move slide from where they are drawn (a tab still sliding from the last
        // swap goes on from where it is).
        self.tab_drag.tabs.moving();
        self.move_tab(from, to, cx);
        self.tab_drag.tab = Some(to);
        self.tab_drag.moved = true;
    }

    /// The folder files dropped on tab `ix` go into: what its active side shows, unless a page
    /// (Home, Settings, the Recycle Bin) covers it.
    pub(super) fn tab_drop_folder(&self, ix: usize, cx: &App) -> Option<PathBuf> {
        let view = self.tabs.get(ix)?.view();
        if self.page_icon(view.entity_id()).is_some() {
            return None;
        }
        view.read(cx).current_path().map(Path::to_path_buf)
    }

    /// While an unpinned tab is being dragged: the drop zone that pins it. The caller places it.
    pub(super) fn pin_drop_zone(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let from = self.tab_drag.tab?;
        if self.tabs.get(from).is_none_or(|t| t.pinned) {
            return None;
        }
        Some(pin_zone(cx.listener(
            |this, dragged: &DraggedTab, _, cx| {
                this.drop_tab_to_pin(dragged, cx);
            },
        )))
    }

    /// A tab dropped on the pin zone: pins it (at the end of the pinned group).
    fn drop_tab_to_pin(&mut self, dragged: &DraggedTab, cx: &mut Context<Self>) {
        // The tab may already have moved during the drag; use its current index.
        let from = self.tab_drag.tab.take().unwrap_or(dragged.ix);
        if self.tabs.get(from).is_some_and(|t| !t.pinned) {
            self.toggle_pin(from, cx);
        }
        cx.notify();
    }
}

/// The drop zone that pins a dragged tab (`on_drop` pins it), in place of the Tabs heading or
/// floating under the strip on top.
fn pin_zone(
    on_drop: impl Fn(&DraggedTab, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("tab-pin-drop")
        .debug_selector(|| "tab-pin-drop".to_owned())
        .h(theme::h_row_side())
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_8())
        .px(theme::s_8())
        .rounded(theme::r_8())
        .border_1()
        .border_dashed()
        .border_color(theme::signal_line())
        .bg(theme::signal_wash())
        .text_color(theme::text())
        .child(
            svg()
                .path(Icon::Pin.path())
                .size(theme::icon())
                .flex_none()
                .text_color(theme::signal()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(t!("sidebar.drop_to_pin_tab").into_owned()),
        )
        .drag_over::<DraggedTab>(|s, _, _, _| s.border_color(theme::signal()))
        .on_drop(on_drop)
}

/// The tabs in the sidebar: the drag that reorders them and the drops they take. The tabs' order
/// and drag stay with the window, which the strip on top shares.
impl Sidebar {
    /// Tab `ix` as a place that takes file drags (from Arke or from Windows): a tab showing a
    /// folder drops into it, as a folder does, and one showing a page takes nothing. Either comes
    /// forward after a pause when it isn't the active tab, so the list shows where they go.
    pub(super) fn tab_drop_place(&self, ix: usize) -> DropPlace {
        let tabs = &self.props.tabs;
        let active = ix == tabs.active;
        let tab = &tabs.rows[ix];
        let runs = crate::spring::Target::Tab {
            workspace: self.workspace.clone(),
            view: tab.view.clone(),
        };
        let place = match tab.drop_folder.clone() {
            Some(dest) => DropPlace::folder(dest, Role::Tab { active }, runs),
            None => DropPlace::new(Target::TabPage { active }, runs),
        };
        place.key(tab_spring_key(tab.id)).tab_id(tab.id)
    }

    /// While an unpinned tab is being dragged: the drop zone that pins it, in place of the Tabs
    /// heading.
    pub(super) fn pin_drop_zone(&self) -> Option<gpui::Stateful<gpui::Div>> {
        let tabs = &self.props.tabs;
        let from = tabs.dragged?;
        if tabs.rows.get(from).is_none_or(|t| t.pinned) {
            return None;
        }
        Some(pin_zone(self.on_window(
            |this, dragged: &DraggedTab, _, cx| {
                this.drop_tab_to_pin(dragged, cx);
            },
        )))
    }

    /// Wraps a tab: reports drag bounds, slides recently moved tabs from their old position, and
    /// leaves the dragged tab's place empty (its copy follows the pointer), as the favorites do.
    pub(super) fn tab_drag_shell(
        &self,
        ix: usize,
        row: impl IntoElement + Styled + 'static,
    ) -> AnyElement {
        let tabs = &self.props.tabs;
        let id = tabs.rows[ix].id;
        let lifted = tabs.reorder.is_lifted(&id);
        // Sliding from its old place: only the drawing moves, so the row is the same element
        // while it slides and afterwards (a click across the end of the slide still lands), and
        // the slot around it reports where the tab is laid out.
        let inner = tabs.reorder.item(
            id,
            crate::reorder::draggable(row, lifted).into_any_element(),
        );
        div()
            .id(("tab-slot", ix))
            .relative()
            .child(super::tabmove::slot_recorder(&tabs.layout, id))
            .on_drag_move(self.on_window(
                move |this, e: &DragMoveEvent<DraggedTab>, _: &mut Window, cx| {
                    this.on_tab_drag_move(id, e, cx);
                },
            ))
            // Let go over the tabs: its position was already updated during the drag, so it only
            // glides into its place. Taken by the slot, which is there for its own tab too (the
            // dragged tab is hidden, and a hidden tab takes no drop).
            .on_drop(self.on_window(move |this, dragged: &DraggedTab, window, cx| {
                let over = this.tabs.iter().find(|t| t.id == id);
                let right = this.sides.as_ref().and(over).map(|t| t.right);
                this.drop_tab_on_strip(right, false, dragged, window, cx);
            }))
            .child(inner)
            .into_any_element()
    }
}

impl Workspace {
    /// The tile in grid cell `cell` reports its bounds during a pin drag. Entering it with another
    /// tile moves that one here; a favorite dragged up from the list becomes a tile here, its cell
    /// left empty under the pointer like a dragged tile's.
    pub(super) fn on_tile_drag_move(
        &mut self,
        cell: usize,
        path: &Path,
        e: &DragMoveEvent<DraggedPin>,
        cx: &mut Context<Self>,
    ) {
        self.sidebar
            .update(cx, |s, _| s.favorite_drag.tile_cells.insert(cell, e.bounds));
        self.sidebar
            .update(cx, |s, _| s.favorite_drag.tile_size = Some(e.bounds.size));
        let dragged = e.drag(cx).path.clone();
        if dragged == path
            || self.sidebar.read(cx).favorite_drag.moved
            || !e.bounds.contains(&e.event.position)
        {
            return;
        }
        // The saved order counts every favorite, tiles and the ones listed as rows (#174).
        let old: Vec<PathBuf> = self.favorites(cx).into_iter().map(|(p, ..)| p).collect();
        let Some(to) = old.iter().position(|p| p == path) else {
            return;
        };
        // The tiles that move slide over from where they are drawn, across rows too; a list
        // entry leaving the list closes its gap there.
        self.sidebar.read(cx).favorite_drag.tiles.moving();
        self.sidebar.read(cx).favorite_drag.rows.moving();
        self.move_pin(&dragged, crate::settings::PinSlot::Tile(to), cx);
        self.sidebar.update(cx, |s, _| s.favorite_drag.moved = true);
        // From the list: it is a tile now, drawn as the gap where it would land.
        self.sidebar
            .update(cx, |s, _| s.favorite_drag.set_tile(Some(dragged)));
    }

    /// A favorite from the list over the tiles' empty space, past the last tile (where one that
    /// left for the list was): it becomes a tile again, the last one, as over a tile it would
    /// take that tile's place.
    pub(super) fn pin_over_tiles(&mut self, e: &DragMoveEvent<DraggedPin>, cx: &mut Context<Self>) {
        let at = e.event.position;
        if !e.bounds.contains(&at)
            || self.sidebar.read(cx).favorite_drag.moved
            || self.sidebar.read(cx).favorite_drag.tile.is_some()
            || self.sidebar.read(cx).favorite_drag.pin.is_none()
        {
            return;
        }
        let old_tiles = self.tile_favorites(cx);
        // Over a tile, that tile takes it (`on_tile_drag_move`). Only the cells drawn now count
        // (the one a tile left for the list keeps its last bounds), and only once all of them
        // have said where they are: before, any of them may be under the pointer.
        let Some(cells) = self.sidebar.read(cx).tile_slots(old_tiles.len()) else {
            return;
        };
        if cells.iter().any(|cell| cell.contains(&at)) {
            return;
        }
        let places = std::sync::Arc::clone(&self.active_view().read(cx).places);
        if crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .tiles(&places)
            .len()
            >= crate::settings::FAVORITES_MAX
        {
            return;
        }
        let dragged = e.drag(cx).path.clone();
        let end = self.favorites(cx).len();
        self.sidebar.read(cx).favorite_drag.tiles.moving();
        self.sidebar.read(cx).favorite_drag.rows.moving();
        self.move_pin(&dragged, crate::settings::PinSlot::Tile(end), cx);
        self.sidebar.update(cx, |s, _| s.favorite_drag.moved = true);
        self.sidebar
            .update(cx, |s, _| s.favorite_drag.set_tile(Some(dragged)));
    }

    /// A dragged tile let go over the tiles: the tiles already reordered while it moved, so it
    /// only glides from under the pointer, where its lifted copy was, into its slot.
    pub(super) fn drop_tile(&mut self, path: &Path, window: &Window, cx: &mut Context<Self>) {
        self.sidebar.read(cx).favorite_drag.tiles.settle(
            path.to_path_buf(),
            window.mouse_position(),
            super::sidebar::TILE_LIFT,
        );
        self.keep_pins(cx);
        cx.notify();
    }
}

#[cfg(test)]
impl Workspace {
    /// Where tab `ix` slides in from (its offset from its place), while it slides.
    pub(crate) fn tab_slide_from_for_test(&self, ix: usize) -> Option<(f32, f32)> {
        self.tab_drag.tabs.sliding_from(&self.tabs.get(ix)?.id)
    }

    /// Whether tab `ix` is the one lifted by a drag (its place left empty).
    pub(crate) fn tab_lifted_for_test(&self, ix: usize) -> bool {
        self.tabs
            .get(ix)
            .is_some_and(|tab| self.tab_drag.tabs.is_lifted(&tab.id))
    }
}

#[cfg(test)]
mod tests {
    use super::crosses;

    #[test]
    fn swaps_only_past_the_midline() {
        // Dragging forward swaps only past the next tab's midline.
        assert!(!crosses(0, 1, 40., 32., 30.));
        assert!(crosses(0, 1, 48., 32., 30.));
        // Dragging backward swaps only past the previous tab's midline.
        assert!(!crosses(2, 1, 50., 32., 30.));
        assert!(crosses(2, 1, 46., 32., 30.));
    }
}
