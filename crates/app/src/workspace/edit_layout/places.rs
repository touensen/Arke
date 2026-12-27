// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The drives and folders under This PC and Network in the layout editor (#1262): each row takes
//! a handle, as the sections' headings do. Dragged, or moved with Shift+Alt and the arrows, one
//! passes the others of its section; the bin or Delete hides it, and a hidden one keeps its
//! place, faded, until a click or Enter shows it again. The order is `layout/places.rs`.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, DragMoveEvent,
    InteractiveElement as _, IntoElement as _, MouseButton, MouseDownEvent, Pixels, SharedString,
    Stateful, StatefulInteractiveElement as _, div, point,
};
use rust_i18n::t;

use super::{Arrangement, Paint, PieceGhost, SETTLE, SectionsFlip, Stop, change, over, piece_look};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::key_reorder::{self, KeyMove};
use crate::layout::marks::{Mark, place_key};
use crate::layout::places::{arranged, move_beside};
use crate::layout::{Item, Snapshot};
use crate::settings::{Settings, SettingsStore, SidebarSection};
use crate::shell::Place;
use crate::workspace::Workspace;
use crate::workspace::sidebar::{in_this_pc, place_icon};

/// A drive or folder the editor arranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlacePiece {
    /// What it goes by, wherever it moves ([`place_key`]).
    pub(super) key: u64,
    path: PathBuf,
    /// Its name as the sidebar shows it.
    pub(super) name: String,
    icon: Icon,
    pub(super) hidden: bool,
    /// The section it is listed in, and moves in: This PC, or Network.
    pub(super) section: Item,
}

/// The places of `s`'s sidebar, in the order arranged, hidden ones too.
pub(super) fn pieces(places: &[Place], s: &Settings) -> Vec<PlacePiece> {
    // Network drives move to This PC while Network is hidden, but the editor draws a hidden
    // section as its heading alone.
    let mapped = s.is_hidden(SidebarSection::Network);
    arranged(places, s)
        .into_iter()
        .filter_map(|place| {
            let section = if in_this_pc(place.kind, mapped) {
                Item::ThisPc
            } else if in_this_pc(place.kind, true) {
                Item::Network
            } else {
                return None;
            };
            Some(PlacePiece {
                key: place_key(&place.path),
                name: crate::place_names::place_label(&s.place_names, place),
                path: place.path.clone(),
                icon: place_icon(place.kind),
                hidden: s.is_place_hidden(&place.path),
                section,
            })
        })
        .collect()
}

/// The place that moves and the ones it moves among: those of its section, in their order.
struct Among<'a> {
    row: Vec<&'a PlacePiece>,
    at: usize,
}

impl<'a> Among<'a> {
    fn of(pieces: &'a [PlacePiece], key: u64) -> Option<Self> {
        let section = pieces.iter().find(|p| p.key == key)?.section;
        let row: Vec<&PlacePiece> = pieces.iter().filter(|p| p.section == section).collect();
        let at = row.iter().position(|p| p.key == key)?;
        Some(Self { row, at })
    }

    /// The place goes where the one at `to` is, that one making room.
    fn go(&self, to: usize, places: &[Place], s: &mut Settings) -> bool {
        to != self.at
            && move_beside(
                s,
                places,
                &self.row[self.at].path,
                &self.row[to].path,
                to > self.at,
            )
    }

    /// What screen readers are told once it is at `at`: "Data (D:), 2 of 5".
    fn text(&self, at: usize) -> String {
        t!(
            "layout.moved",
            name = self.row[self.at].name,
            position = key_reorder::position_text(at, self.row.len())
        )
        .into_owned()
    }
}

/// A place being dragged.
#[derive(Clone, Copy, Debug)]
pub(super) struct DraggedPlace {
    pub(super) key: u64,
}

/// The place passed last and when: it isn't passed back until the slide is done.
pub(super) type LastPlace = Cell<Option<(u64, u64, Instant)>>;

/// The keyboard's stops with each section's places after its heading.
pub(super) fn with_places(sections: &[Item], places: &[PlacePiece]) -> Vec<Stop> {
    sections
        .iter()
        .flat_map(|item| {
            std::iter::once(Stop::Piece(*item)).chain(
                places
                    .iter()
                    .filter(move |p| p.section == *item)
                    .map(|p| Stop::Place(p.key)),
            )
        })
        .collect()
}

impl Paint {
    /// The handles over the places' rows, where the window draws them.
    pub(super) fn place_handles(
        &self,
        arrangement: &Arrangement,
        cx: &Context<Workspace>,
    ) -> Vec<AnyElement> {
        arrangement
            .places
            .iter()
            .filter_map(|piece| {
                let bounds = self.drawn.get(&Mark::Place(piece.key)).copied()?;
                Some(self.place_handle(piece, bounds, cx))
            })
            .collect()
    }

    fn place_handle(
        &self,
        piece: &PlacePiece,
        bounds: Bounds<Pixels>,
        cx: &Context<Workspace>,
    ) -> AnyElement {
        let key = piece.key;
        let stop = Stop::Place(key);
        let selector = format!("layout-place-{}", piece.path.display());
        let label: SharedString = if piece.hidden {
            t!(
                "layout.moved",
                name = piece.name,
                position = t!("layout.hidden_tag")
            )
            .into()
        } else {
            piece.name.clone().into()
        };
        let ws = self.ws.clone();
        let (icon, name) = (piece.icon, SharedString::from(piece.name.clone()));
        let el = div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .a11y(gpui::Role::Button, label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.point_layout_cursor(stop, cx);
                }),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.hide_layout_place(key, false, cx);
            }))
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                this.hover_layout(stop, *over, cx);
            }))
            .on_drag(DraggedPlace { key }, move |_, _, _, cx| {
                let origin = SettingsStore::try_global(cx)
                    .map(|store| Snapshot::of(&store.read(cx).settings));
                let _ = ws.update(cx, |this, cx| {
                    if let Some(editor) = this.edit.as_mut() {
                        editor.drag_origin = origin;
                        editor.cursor = Some(stop);
                        editor.dragging_place.set(Some(key));
                    }
                    cx.notify();
                });
                let name = name.clone();
                cx.new(|_| PieceGhost::row(icon, name))
            });
        let el = over(self.mark(el, stop), bounds);
        piece_look(el, piece.hidden, self.dragging_place == Some(key), false).into_any_element()
    }

    /// The sidebar's region takes a place dragged over the others of its section: over a row or
    /// the folders open under it.
    pub(super) fn over_places(
        &self,
        el: Stateful<gpui::Div>,
        arrangement: &Arrangement,
        cx: &Context<Workspace>,
    ) -> Stateful<gpui::Div> {
        // Each place from its row down to the next one's.
        let drawn: Vec<(u64, Item, Bounds<Pixels>)> = arrangement
            .places
            .iter()
            .filter_map(|p| {
                let bounds = self.drawn.get(&Mark::Place(p.key))?;
                Some((p.key, p.section, *bounds))
            })
            .collect();
        let spans: Vec<(u64, Bounds<Pixels>)> = drawn
            .iter()
            .map(|(key, section, row)| {
                let bottom = drawn
                    .iter()
                    .filter(|(_, other, next)| other == section && next.top() > row.top())
                    .map(|(.., next)| next.top())
                    .reduce(Pixels::min)
                    .unwrap_or_else(|| row.bottom());
                let span = Bounds::from_corners(row.origin, point(row.right(), bottom));
                (*key, span)
            })
            .collect();
        let rows = Rc::clone(&self.rows);
        let last = Rc::clone(&self.last_place);
        let ws = self.ws.clone();
        el.on_drag_move(move |e: &DragMoveEvent<DraggedPlace>, _, cx| {
            let at = e.event.position;
            if let Some((target, span)) = spans.iter().find(|(_, b)| b.contains(&at)) {
                let key = e.drag(cx).key;
                pass(
                    key,
                    *target,
                    (at.y, span.center().y),
                    (&rows, &last),
                    &ws,
                    cx,
                );
            }
        })
        .on_drop(cx.listener(|this, dragged: &DraggedPlace, _, cx| {
            this.drop_layout_place(dragged.key, false, cx);
        }))
    }
}

/// The place `key` is dragged over `target`: it takes its place once the pointer is past the
/// middle of it in the direction it moves (`pointer`, `middle`), the others making room.
fn pass(
    key: u64,
    target: u64,
    (pointer, middle): (Pixels, Pixels),
    (rows, last): (&SectionsFlip, &LastPlace),
    ws: &gpui::WeakEntity<Workspace>,
    cx: &mut App,
) {
    // Just past `target`, the rows still slide and are measured where they pass.
    if key == target
        || last
            .get()
            .is_some_and(|(k, t, at)| k == key && t == target && at.elapsed() < SETTLE)
    {
        return;
    }
    let _ = ws.update(cx, |this, cx| {
        let places = std::sync::Arc::clone(&this.active_view().read(cx).places);
        let pieces = this.layout_places(cx);
        let Some(among) = Among::of(&pieces, key) else {
            return;
        };
        let Some(to) = among.row.iter().position(|p| p.key == target) else {
            // In the other section: it stays in its own.
            return;
        };
        if !((to > among.at && pointer >= middle) || (to < among.at && pointer <= middle)) {
            return;
        }
        rows.moved();
        last.set(Some((key, target, Instant::now())));
        change(cx, |s| among.go(to, &places, s));
    });
}

impl Workspace {
    /// The drives and folders the editor arranges now.
    pub(super) fn layout_places(&self, cx: &App) -> Vec<PlacePiece> {
        SettingsStore::try_global(cx).map_or_default(|store| {
            pieces(
                &self.active_view().read(cx).places,
                &store.read(cx).settings,
            )
        })
    }

    /// Shift+Alt with an arrow, Home or End on the place `key`.
    pub(super) fn shift_layout_place(&mut self, key: u64, to: KeyMove, cx: &mut Context<Self>) {
        let pieces = self.layout_places(cx);
        let Some(among) = Among::of(&pieces, key) else {
            return;
        };
        let Some(place) = key_reorder::target(among.at, among.row.len(), to) else {
            return;
        };
        self.sidebar.read(cx).sections_flip.moved();
        let places = std::sync::Arc::clone(&self.active_view().read(cx).places);
        let moved = change(cx, |s| among.go(place, &places, s)).unwrap_or(false);
        self.layout_said(moved.then(|| among.text(place)), cx);
    }

    /// Hides the place `key`, or shows it again; nothing when it is so already.
    pub(super) fn hide_layout_place(&mut self, key: u64, hidden: bool, cx: &mut Context<Self>) {
        let pieces = self.layout_places(cx);
        let Some(piece) = pieces.iter().find(|p| p.key == key) else {
            return;
        };
        if piece.hidden == hidden {
            return;
        }
        change(cx, |s| s.set_place_hidden(&piece.path, hidden));
        let said = if hidden {
            t!("layout.hidden_done", name = piece.name)
        } else {
            t!("layout.shown_done", name = piece.name)
        };
        self.layout_said(Some(said.into_owned()), cx);
    }

    /// The place `key` was let go: on the bin it is hidden, over the sidebar it stays where the
    /// drag left it.
    pub(super) fn drop_layout_place(&mut self, key: u64, bin: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.edit.as_mut() {
            editor.drag_origin = None;
            editor.cursor = Some(Stop::Place(key));
        }
        if bin {
            self.hide_layout_place(key, true, cx);
            return;
        }
        let pieces = self.layout_places(cx);
        let said = Among::of(&pieces, key).map(|among| among.text(among.at));
        self.layout_said(said, cx);
    }

    /// The pointer is over the editor's `stop`, or left it.
    pub(super) fn hover_layout(&mut self, stop: Stop, over: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.edit.as_mut() {
            if over {
                editor.hovered = Some(stop);
            } else if editor.hovered == Some(stop) {
                editor.hovered = None;
            }
            cx.notify();
        }
    }
}
