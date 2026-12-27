// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A favorite being dragged: its copy under the pointer, where it is let go, and letting it
//! go outside the sidebar, which takes it off the favorites with Undo on a toast.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnimationExt, AnyElement, App, Bounds, Context, DispatchPhase, DragMoveEvent, Entity,
    MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, canvas, div, prelude::*, px,
};

use super::tiles::{TILE_LIFT, tile_height};
use super::{DraggedPin, Sidebar, TileLook};
use crate::assets::Icon;
use crate::settings::{PinSlot, SettingsStore};
use crate::theme::{self, UiFont as _};
use crate::workspace::Workspace;
use crate::workspace::pindrop;
use crate::workspace::tabdrag::{PinSnapshot, crosses};

/// What follows the pointer while a favorite is dragged. A tile is lifted off the grid like an app
/// icon on a phone: the tile itself, a little bigger, on the hover surface with a soft shadow,
/// held where it was taken hold of so it doesn't jump. A list entry is a chip with its name.
/// Outside the sidebar, where letting go removes it, it fades a little and wears a trash badge.
pub(super) struct PinPreview {
    pin: DraggedPin,
    /// Where the pointer took hold of it, from its top left corner.
    grab: Point<Pixels>,
    workspace: gpui::WeakEntity<Workspace>,
}

/// How opaque a dragged favorite is drawn outside the sidebar, where letting go removes it.
const PIN_OUT_OPACITY: f32 = 0.6;

/// The trash badge on the corner of a dragged favorite that would be removed if let go.
fn remove_badge() -> AnyElement {
    div()
        .debug_selector(|| "pin-remove-cue".to_owned())
        .absolute()
        .top(-theme::s_6())
        .right(-theme::s_6())
        .size(theme::s_20())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::R_FULL)
        .bg(theme::overlay())
        .border_1()
        .border_color(theme::danger())
        .shadow(theme::elev_tooltip())
        .child(crate::assets::tinted(
            Icon::Trash,
            theme::icon_sm(),
            theme::danger(),
        ))
        .into_any_element()
}

impl Render for PinPreview {
    #[expect(
        clippy::too_many_lines,
        reason = "one card in two shapes, a tile and a row, and the change between them"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (out, tile_now, morph, cell) =
            self.workspace
                .upgrade()
                .map_or((false, self.pin.from_tile, 0, None), |ws| {
                    let drag = &ws.read(cx).sidebar.read(cx).favorite_drag;
                    (
                        drag.pin_out(),
                        drag.is_tile_now(),
                        drag.morph(),
                        drag.tile_size(),
                    )
                });
        let pin = &self.pin;
        // The favorite is a tile while over the tiles, a row elsewhere: its copy takes that shape
        // (#278 follow-up). A list entry over the tiles takes a tile cell's size.
        let look = pin.look.or_else(|| {
            cell.map(|size| TileLook {
                size,
                large: size.height >= tile_height(true) - px(1.),
                here: false,
            })
        });
        let lift = TILE_LIFT;
        // The row: as tall as a list row, as wide as its icon and name; taken as a tile, placed
        // with the pointer on its icon.
        let label_w = {
            let run = gpui::TextRun {
                len: pin.label.len(),
                font: theme::ui_font_at(gpui::FontWeight::NORMAL),
                color: gpui::Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window
                .text_system()
                .shape_line(pin.label.clone(), theme::fs_14(), &[run], None)
                .width
        };
        let row_w = (theme::s_8() * 2. + theme::icon() + theme::s_8() + label_w).min(px(280.));
        let row_h = theme::h_row_side();
        let (row_x, row_y) = if pin.from_tile {
            (
                self.grab.x - theme::s_16(),
                self.grab.y - theme::h_row_side() / 2.,
            )
        } else {
            (px(0.), px(0.))
        };
        // The tile: lifted a little bigger; taken as a tile, placed as it was taken hold of
        // (growing around the grab point), a row turned tile centered on the pointer.
        let tile = look.map(|look| {
            let (w, h) = (look.size.width * lift, look.size.height * lift);
            let (x, y) = if pin.from_tile {
                (-(self.grab.x * (lift - 1.)), -(self.grab.y * (lift - 1.)))
            } else {
                (self.grab.x - w / 2., self.grab.y - h / 2.)
            };
            (look, x, y, w, h)
        });
        // How much of a tile it is: 1 a tile, 0 a row. Changing shape since it was taken, it
        // moves from the other one over [`MORPH`]; a shape it starts in shows at once.
        let target = if tile_now && tile.is_some() { 1. } else { 0. };
        let animate = morph > 0 && crate::motion::enabled() && tile.is_some();
        let (tx, ty, tw, th) =
            tile.map_or((row_x, row_y, row_w, row_h), |(_, x, y, w, h)| (x, y, w, h));
        let large = tile.is_some_and(|(look, ..)| look.large);
        let here = tile.is_some_and(|(look, ..)| look.here);
        let (gap, icon) = if large {
            (theme::s_4(), theme::s_20())
        } else {
            (theme::s_2(), theme::scaled_px(18.))
        };
        let icon_color = if here {
            theme::signal()
        } else {
            theme::text_muted()
        };
        let lerp = |a: Pixels, b: Pixels, k: f32| a + (b - a) * k;
        let radius = (theme::r_8() * lift, theme::r_8());
        // One card, the same surface in both shapes; what is inside fades from one layout to
        // the other while the card changes size.
        // Both fill the card as it changes size, so what fades out stays centered in it.
        let tile_face = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(gap * lift)
            .text_size(theme::fs_12() * lift)
            .debug_selector(|| "tile-lifted".to_owned())
            .child(crate::assets::place_visual(
                &pin.path,
                pin.icon,
                icon * lift,
                icon_color,
            ))
            .child(
                div()
                    .max_w_full()
                    .px(theme::s_4() * lift)
                    .truncate()
                    .child(pin.label.clone()),
            );
        let row_face = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .text_size(theme::fs_14())
            .debug_selector(|| "pin-chip".to_owned())
            .child(crate::assets::place_visual(
                &pin.path,
                pin.icon,
                theme::icon(),
                icon_color,
            ))
            .child(div().min_w_0().truncate().child(pin.label.clone()));
        let card = |k: f32| {
            div()
                .absolute()
                .left(lerp(row_x, tx, k))
                .top(lerp(row_y, ty, k))
                .w(lerp(row_w, tw, k))
                .h(lerp(row_h, th, k))
                .overflow_hidden()
                .rounded(lerp(radius.1, radius.0, k))
                // Opaque under the hover wash: it floats over rows, and a shadow under a
                // see-through surface would darken it.
                .bg(theme::frame_solid())
                .shadow(theme::elev_float())
                .ui_font()
                .text_color(theme::text())
                .child(div().absolute().top_0().left_0().size_full().bg(theme::wash_strong()))
                .when(out, |d| d.opacity(PIN_OUT_OPACITY))
        };
        let id = usize::try_from(morph).unwrap_or_default();
        let shape = if animate {
            // How much of a tile it is at `t`: the faces fade evenly, the card springs into its
            // new shape like jelly, its height a moment ahead of its width (squashed, then
            // stretched) and both passing the shape a little before they settle. Kept around the
            // same center, so it wobbles in place under the pointer.
            let toward = move |k: f32| if target > 0.5 { k } else { 1. - k };
            let fade = move |t: f32| toward(crate::motion::ease_out(t));
            let lag = |t: f32| ((t - 0.08) / 0.92).max(0.);
            let ease = || gpui::Animation::new(MORPH).with_easing(crate::motion::ease_out);
            let from_c = (row_x + row_w / 2., row_y + row_h / 2.);
            let to_c = (tx + tw / 2., ty + th / 2.);
            card(1. - target)
                .child(
                    tile_face.with_animation(("pin-morph-tile", id), ease(), move |el, t| {
                        el.opacity(fade(t))
                    }),
                )
                .child(
                    row_face.with_animation(("pin-morph-row", id), ease(), move |el, t| {
                        el.opacity(1. - fade(t))
                    }),
                )
                .with_animation(
                    ("pin-morph", id),
                    gpui::Animation::new(MORPH),
                    move |el, t| {
                        let kh = toward(crate::motion::spring(t));
                        let kw = toward(crate::motion::spring(lag(t)));
                        let place = toward(crate::motion::ease_out(t));
                        let w = lerp(row_w, tw, kw).max(px(8.));
                        let h = lerp(row_h, th, kh).max(px(8.));
                        let center_x = lerp(from_c.0, to_c.0, place);
                        let center_y = lerp(from_c.1, to_c.1, place);
                        el.left(center_x - w / 2.)
                            .top(center_y - h / 2.)
                            .w(w)
                            .h(h)
                            .rounded(lerp(radius.1, radius.0, kh.clamp(0., 1.)))
                    },
                )
                .into_any_element()
        } else if target > 0.5 {
            card(1.).child(tile_face).into_any_element()
        } else {
            card(0.).child(row_face).into_any_element()
        };
        // The trash badge sits on the corner of the shape it ends in.
        let (bx, by, bw) = if target > 0.5 {
            (tx, ty, tw)
        } else {
            (row_x, row_y, row_w)
        };
        div()
            .relative()
            .child(shape)
            .children(out.then(|| {
                div()
                    .absolute()
                    .left(bx)
                    .top(by)
                    .w(bw)
                    .child(remove_badge())
            }))
            .into_any_element()
    }
}

/// How long a dragged favorite takes to change shape between a row and a tile, wobble included
/// (`motion::spring` has settled well before the end).
const MORPH: std::time::Duration = std::time::Duration::from_millis(340);

/// Starts a pin drag, taken hold of at `grab`: records it (an empty list needs a drop target, and
/// the sidebar watches for it leaving) and returns the drag preview.
pub(super) fn start_pin_drag(
    workspace: &gpui::WeakEntity<Workspace>,
    dragged: &DraggedPin,
    grab: Point<Pixels>,
    cx: &mut App,
) -> Entity<PinPreview> {
    let _ = workspace.update(cx, |ws, cx| {
        let origin = PinSnapshot::of(&SettingsStore::global(cx).read(cx).settings);
        ws.sidebar.update(cx, |s, cx| {
            let drag = &mut s.favorite_drag;
            drag.pin_dragging = true;
            drag.start_tile(dragged.path.clone(), dragged.from_tile, grab);
            drag.grid_hold = dragged.from_tile.then(|| s.grid_height.get()).flatten();
            drag.origin = Some(origin);
            cx.notify();
        });
        cx.notify();
    });
    cx.new(|_| PinPreview {
        pin: dragged.clone(),
        grab,
        workspace: workspace.clone(),
    })
}

/// Whether a dragged favorite at `at` is outside the sidebar drawn at `sidebar` (left or right of
/// its column, or out of the window), where letting go removes it.
fn pin_outside(sidebar: Bounds<Pixels>, at: Point<Pixels>, window: gpui::Size<Pixels>) -> bool {
    at.x < sidebar.left() || at.x > sidebar.right() || at.y < px(0.) || at.y > window.height
}

/// Whether letting go of a dragged favorite at `at` removes it: outside the sidebar, but not over
/// the tab area (`tabs`), which takes no favorite and where the drag ends as dropped nowhere, so
/// the favorite goes back (#548).
fn pin_removed(
    sidebar: Bounds<Pixels>,
    tabs: Option<Bounds<Pixels>>,
    at: Point<Pixels>,
    window: gpui::Size<Pixels>,
) -> bool {
    pin_outside(sidebar, at, window) && !tabs.is_some_and(|tabs| tabs.contains(&at))
}

impl Workspace {
    /// Drops a dragged pin: reorders or moves it between tiles and list depending on the slot.
    pub(super) fn place_pin(
        &mut self,
        path: &Path,
        slot: crate::settings::PinSlot,
        cx: &mut Context<Self>,
    ) {
        self.keep_pins(cx);
        self.move_pin(path, slot, cx);
    }

    /// The drag of a favorite or a group is over, and nothing it showed stays.
    fn end_pin_drag(&self, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, _| {
            s.favorite_drag.pin_dragging = false;
            s.favorite_drag.end_tile();
        });
        pindrop::clear(cx);
    }

    /// The same, let go where it stays: the order it made on the way is kept.
    pub(in crate::workspace) fn keep_pins(&self, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |s, _| s.favorite_drag.origin = None);
        self.end_pin_drag(cx);
    }

    /// A pin dropped in a gap of the tile grid. A list entry goes in the last slot; a tile keeps the
    /// slot it reached while dragging and settles into it.
    pub(super) fn drop_pin_between_tiles(
        &mut self,
        dragged: &DraggedPin,
        last: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // A tile, or a list entry that became one on the way (`on_tile_drag_move`).
        if self.tile_favorites(cx).contains(&dragged.path) {
            self.drop_tile(&dragged.path, window, cx);
        } else {
            self.place_pin(&dragged.path, crate::settings::PinSlot::Tile(last), cx);
        }
    }

    /// A favorite dropped on the list (a row, the Favorites heading or a group): it goes in where
    /// the drag last said, or at `slot` once the pointer is away from there.
    pub(super) fn drop_pin_in_list(
        &mut self,
        dragged: &DraggedPin,
        slot: PinSlot,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let slot = match pindrop::current(window, cx) {
            Some(at @ (PinSlot::List(_) | PinSlot::Group { .. })) => at,
            _ => slot,
        };
        self.keep_pins(cx);
        // Moved there on the way (`pin_over_list`): it is where it was let go. Only a collapsed
        // group takes it now.
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let there = settings
            .listed_slot(&dragged.path)
            .is_some_and(|at| at.group() == slot.group());
        if !there {
            let places = Arc::clone(&self.active_view().read(cx).places);
            SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| {
                        st.insert_pin(&dragged.path, slot, &places);
                    },
                    cx,
                );
            });
        }
        cx.notify();
    }

    /// Moves a pin to `slot` and saves the new order, without ending the drag.
    pub(in crate::workspace) fn move_pin(
        &mut self,
        path: &Path,
        slot: crate::settings::PinSlot,
        cx: &mut Context<Self>,
    ) {
        let places = Arc::clone(&self.active_view().read(cx).places);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.place_pin(path, slot, &places), cx);
        });
        cx.notify();
    }

    /// A favorite dragged over the list at `slot` (a row's place, the heading's first slot, an open
    /// group's title or end): it goes there at once and its row is the gap where it would land, the
    /// rows making room, as tiles do among the tiles. A tile turns into a list entry on the way,
    /// its copy under the pointer turning into a row.
    pub(super) fn pin_over_list(
        &mut self,
        slot: PinSlot,
        e: &DragMoveEvent<DraggedPin>,
        cx: &mut Context<Self>,
    ) {
        if !e.bounds.contains(&e.event.position) {
            return;
        }
        // A collapsed group it was over just before doesn't take it any more.
        pindrop::clear(cx);
        if self.sidebar.read(cx).favorite_drag.moved_now() {
            return;
        }
        let path = e.drag(cx).path.clone();
        let settings = &SettingsStore::global(cx).read(cx).settings;
        if settings.is_at(&path, slot) {
            return;
        }
        self.sidebar.read(cx).favorite_drag.tiles.moving();
        self.sidebar.read(cx).favorite_drag.rows.moving();
        self.move_pin(&path, slot, cx);
        self.sidebar.update(cx, |s, _| {
            s.favorite_drag.mark_moved();
            s.favorite_drag.set_tile(None);
        });
    }

    /// A favorite dragged over the list row `ix`. One from the same part of the list (the
    /// ungrouped ones, or the row's group) takes its place only once the pointer is past the row's
    /// middle, coming from where it is, as tabs do: swapped at the row's edge, the rows would trade
    /// places back and forth under a pointer resting between them. One from another part goes in
    /// at once, on the side of the row the pointer is on.
    pub(super) fn pin_over_row(
        &mut self,
        ix: usize,
        e: &DragMoveEvent<DraggedPin>,
        cx: &mut Context<Self>,
    ) {
        if !e.bounds.contains(&e.event.position) {
            return;
        }
        let path = e.drag(cx).path.clone();
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let mut slot = settings.row_slot(ix, false);
        if let Some(from) = settings.pinned.iter().position(|p| *p == path) {
            let (at, row) = (e.event.position.y, e.bounds);
            if settings.row_slot(from, false).group() == slot.group() {
                let (start, len) = (row.top().into(), row.size.height.into());
                if !crosses(from, ix, at.into(), start, len) {
                    pindrop::clear(cx);
                    return;
                }
            } else if at > row.center().y {
                slot = slot.after();
            }
        }
        self.pin_over_list(slot, e, cx);
    }

    /// The dragged favorite was let go outside the sidebar: it leaves the favorites.
    fn drop_pin_outside(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .sidebar
            .read(cx)
            .favorite_drag
            .dragged_pin()
            .map(Path::to_path_buf)
        else {
            return;
        };
        self.end_pin_drag(cx);
        // It may have become a list entry or a tile on its way out, moving others: the order
        // goes back to how it was, so Undo puts it back where the drag started.
        self.restore_pins(cx);
        self.remove_favorite(&path, cx);
    }

    /// The drag ended where nothing took it (This PC, the tabs, a folder outside the sidebar): the
    /// favorite goes back where it was when the drag started.
    fn end_pin_drag_nowhere(&mut self, cx: &mut Context<Self>) {
        if !self.sidebar.read(cx).favorite_drag.pin_dragging {
            return;
        }
        self.end_pin_drag(cx);
        self.restore_pins(cx);
        cx.notify();
    }

    /// Puts the favorites back the way they were when the drag started (`FavoriteDrag::origin`).
    pub(in crate::workspace) fn restore_pins(&mut self, cx: &mut Context<Self>) {
        let Some(origin) = self
            .sidebar
            .update(cx, |s, _| s.favorite_drag.origin.take())
        else {
            return;
        };
        // The tiles and rows slide back with it.
        self.sidebar.read(cx).favorite_drag.tiles.moving();
        self.sidebar.read(cx).favorite_drag.rows.moving();
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| origin.restore(st), cx);
        });
        cx.notify();
    }

    /// Takes `path` off the favorites (tiles or list) and offers Undo on a toast for a while: a
    /// drag off the sidebar, or "Remove from favorites" in a menu.
    pub(in crate::workspace) fn remove_favorite(&self, path: &Path, cx: &mut Context<Self>) {
        // The toast shows where all the others do (the file list's notice).
        self.active_view()
            .update(cx, |view, cx| view.remove_favorite(path, cx));
        cx.notify();
    }
}

impl Sidebar {
    /// While a favorite is dragged: watches the pointer anywhere in the window. Outside the
    /// sidebar (`bounds`, this element's) the dragged copy shows it would be removed, and letting
    /// go there removes it, unless it is over a place that takes drops (any folder, the list's
    /// background, the shelf, Back: the drop policy's [`crate::explorer::favorite_leaves_at`]).
    /// Removing it there would look like the drop went wrong (#16), so it goes back where it was
    /// instead. Nothing takes a dragged favorite, so that is all a drop outside does.
    pub(super) fn pin_out_watch(&self, cx: &App) -> Option<AnyElement> {
        if !self.favorite_drag.pin_dragging || !cx.has_active_drag() {
            return None;
        }
        let workspace = self.workspace.clone();
        let layout = Rc::clone(&self.props.tabs.layout);
        Some(
            canvas(
                |_, _, _| (),
                move |sidebar, (), window, _| {
                    // The mouse stays captured by the window during a drag: moves and the release
                    // past its edge arrive here too. Heard in the capture phase, before anything
                    // under the pointer could keep the event to itself.
                    let mover = workspace.clone();
                    let ender = workspace.clone();
                    let tabs = Rc::clone(&layout);
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let area = layout.borrow().area();
                        let out = pin_removed(sidebar, area, e.position, window.viewport_size());
                        // The folders under the pointer report themselves during this same move,
                        // after this listener: once it has been handled, it is known whether one
                        // is there.
                        let (mover, at) = (mover.clone(), e.position);
                        cx.defer(move |cx| {
                            let out = out && crate::explorer::favorite_leaves_at(at, cx);
                            let _ = mover.update(cx, |ws, cx| {
                                if ws
                                    .sidebar
                                    .update(cx, |s, _| s.favorite_drag.set_pin_out(out))
                                {
                                    cx.notify();
                                }
                            });
                        });
                    });
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        // A cancelled press (`press_guard.rs`) was released nowhere.
                        if phase != DispatchPhase::Capture
                            || e.button != MouseButton::Left
                            || crate::press_guard::is_cancel(e)
                            || !pin_removed(
                                sidebar,
                                tabs.borrow().area(),
                                e.position,
                                window.viewport_size(),
                            )
                            // Over a place that takes drops (as the last move found): the
                            // favorite stays, as the drop policy says.
                            || !crate::explorer::favorite_leaves_at(e.position, cx)
                        {
                            return;
                        }
                        let _ = workspace.update(cx, Workspace::drop_pin_outside);
                    });
                    // Let go anywhere else (in the sidebar, not on a place that takes it): once
                    // the drops have run, the favorite goes back where it was and nothing the drag
                    // showed stays behind.
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture || e.button != MouseButton::Left {
                            return;
                        }
                        let ender = ender.clone();
                        cx.defer(move |cx| {
                            let _ = ender.update(cx, Workspace::end_pin_drag_nowhere);
                        });
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_favorite_is_out_once_past_the_sidebars_column() {
        let sidebar = Bounds::new(gpui::point(px(0.), px(80.)), gpui::size(px(240.), px(700.)));
        let window = gpui::size(px(1200.), px(900.));
        let at = |x: f32, y: f32| gpui::point(px(x), px(y));
        assert!(
            !pin_outside(sidebar, at(120., 400.), window),
            "over the sidebar"
        );
        assert!(
            !pin_outside(sidebar, at(120., 20.), window),
            "over the rows above it (Home), in its column"
        );
        assert!(
            pin_outside(sidebar, at(241., 400.), window),
            "over the content"
        );
        assert!(
            pin_outside(sidebar, at(-5., 400.), window),
            "left of the window"
        );
        assert!(
            pin_outside(sidebar, at(120., 910.), window),
            "below the window"
        );
    }
}
