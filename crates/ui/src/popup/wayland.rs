// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Popups under Wayland, where the compositor places windows and tells no window where it is on
//! the screen. A popup can't be put somewhere: it asks to be put against its anchor
//! (`Window::place_popup`, an `xdg_positioner`), flipped or slid by the compositor to stay on the
//! screen, as [`super::place_at`], [`super::place_beside`] and [`super::place_below`] do elsewhere,
//! and reads where it went once the compositor says.
//!
//! The "screen" the anchors and a popup's place are in is the owner window's own pixels: under
//! Wayland its origin is 0. A submenu's popup is a child of its parent level's, so the compositor
//! moves the two together; its place is its parent's plus where it is in it.

use std::cell::{Cell, RefCell};

use gpui::popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions};
use gpui::{AnyWindowHandle, App, Bounds, Pixels, Point, Size, Window, point, px, size};

use super::{
    Anchor, DROP_GAP, OVERLAP, PopupState, SHADOW_BOTTOM, SHADOW_TOP, SHADOW_X, ScreenRect,
    opens_up, phys,
};

/// Whether `window` is a Wayland window.
pub(super) fn is_wayland(window: &Window) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    HasWindowHandle::window_handle(window)
        .is_ok_and(|handle| matches!(handle.as_raw(), RawWindowHandle::Wayland(_)))
}

/// Lets the mouse through popup `window` (a menu fading out).
pub(super) fn pass_mouse_through(window: &Window) {
    window.set_input_region(Some(&[]));
}

/// What a Wayland popup asked the compositor for: where it goes, its size, and the part of it
/// that is placed (the panel, without the room for its shadow).
#[derive(Clone, PartialEq)]
struct Asked {
    options: PopupOptions,
    size: Size<Pixels>,
    geometry: Bounds<Pixels>,
}

/// A Wayland popup's placement.
pub(super) struct Placement {
    /// The window the popup is a child of: the owner, or a submenu's parent level.
    parent: AnyWindowHandle,
    /// The owner's origin and scale, which the anchors are in.
    owner_origin: Point<Pixels>,
    owner_scale: f32,
    /// What it last asked for.
    asked: RefCell<Option<Asked>>,
    /// Whether it was shown: it opens hidden, and shows once it is first placed.
    shown: Cell<bool>,
}

impl Placement {
    pub(super) const fn new(
        parent: AnyWindowHandle,
        owner_origin: Point<Pixels>,
        owner_scale: f32,
    ) -> Self {
        Self {
            parent,
            owner_origin,
            owner_scale,
            asked: RefCell::new(None),
            shown: Cell::new(false),
        }
    }

    /// After the panel of `popup` was laid out at `bounds` in its `window`: asks the compositor to
    /// put it where it goes at its size, and shows it the first time.
    pub(super) fn drawn(
        &self,
        popup: &PopupState,
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &mut App,
    ) {
        let Some(options) = self.options(popup) else {
            return;
        };
        let asked = Asked {
            options,
            size: size(
                bounds.size.width + px(2. * SHADOW_X),
                bounds.size.height + px(SHADOW_TOP + SHADOW_BOTTOM),
            ),
            // The panel's resting place, not `bounds.origin`: a panel that slides in is first
            // drawn off it.
            geometry: Bounds::new(point(px(SHADOW_X), px(SHADOW_TOP)), bounds.size),
        };
        if self.asked.borrow().as_ref() == Some(&asked) {
            return;
        }
        *self.asked.borrow_mut() = Some(asked.clone());
        let show = !self.shown.replace(true);
        let handle = window.window_handle();
        // Not now: GPUI is drawing the popup, and placing it lays it out again.
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| {
                window.place_popup(&asked.options, asked.size, asked.geometry);
                // Only the panel takes the mouse: a press on the room around it for the shadow
                // reaches what is below, as beside a File Explorer menu (#600).
                window.set_input_region(Some(&[asked.geometry]));
                if show {
                    window.activate_window();
                }
            });
        });
    }

    /// Before `popup` draws in its `window`: where the compositor put it, once it has, kept as
    /// its place, the way it opened and whether it flipped up. Its submenus are placed again
    /// when it moved.
    pub(super) fn learn(&self, popup: &PopupState, window: &Window, cx: &mut App) {
        let Some(asked) = self.asked.borrow().clone().filter(|_| self.shown.get()) else {
            return;
        };
        let scale = self.owner_scale;
        // Where it is in its parent: the owner, or the parent level of a submenu.
        let at = window.bounds().origin;
        let parent = match &popup.anchor {
            Anchor::Beside { parent, .. } => parent.upgrade(),
            Anchor::At(..) | Anchor::Below { .. } | Anchor::Above { .. } => None,
        };
        let (left, top) = match &parent {
            Some(parent) => {
                let Some(frame) = parent.frame.get() else {
                    return;
                };
                (
                    frame.left + phys(f32::from(at.x), scale),
                    frame.top + phys(f32::from(at.y), scale),
                )
            }
            None => (
                phys(f32::from(self.owner_origin.x + at.x), scale),
                phys(f32::from(self.owner_origin.y + at.y), scale),
            ),
        };
        let frame = ScreenRect::new(
            left,
            top,
            phys(f32::from(asked.size.width), scale),
            phys(f32::from(asked.size.height), scale),
        );
        let placed = ScreenRect {
            left: frame.left + phys(SHADOW_X, scale),
            top: frame.top + phys(SHADOW_TOP, scale),
            right: frame.right - phys(SHADOW_X, scale),
            bottom: frame.bottom - phys(SHADOW_BOTTOM, scale),
        };
        let opens_left = parent
            .and_then(|parent| parent.placed.get())
            .is_some_and(|parent| placed.left < parent.left);
        if popup.opened_up.get().is_none() {
            popup.opened_up.set(Some(opens_up(&popup.anchor, placed)));
        }
        if popup.frame.get() == Some(frame) && popup.left.get() == opens_left {
            return;
        }
        popup.placed.set(Some(placed));
        popup.frame.set(Some(frame));
        popup.left.set(opens_left);
        popup.group.refresh(cx);
    }

    /// Where `popup` asks to go: against its anchor, in its parent's coordinates, flipped where
    /// it doesn't fit and slid to stay on the screen. `None` while a submenu's row isn't known.
    fn options(&self, popup: &PopupState) -> Option<PopupOptions> {
        use PopupConstraintAdjustment as Adjust;
        let in_owner = |x: i32, y: i32| {
            point(
                px(x as f32 / self.owner_scale) - self.owner_origin.x,
                px(y as f32 / self.owner_scale) - self.owner_origin.y,
            )
        };
        let (anchor_rect, anchor, gravity, constraint_adjustment) = match &popup.anchor {
            // At a point: below and right of it, flipped up or left where it doesn't fit.
            Anchor::At(x, y) => {
                let (x, y) = popup.moved_to.get().map_or((*x, *y), |moved| moved.at);
                (
                    Bounds::new(in_owner(x, y), size(px(1.), px(1.))),
                    PopupAnchor::TopLeft,
                    PopupGravity::BottomRight,
                    Adjust::FLIP_X | Adjust::FLIP_Y | Adjust::SLIDE_X | Adjust::SLIDE_Y,
                )
            }
            // Under a control, the gap kept on either side, so a list flipped above it keeps it.
            Anchor::Below {
                control,
                align_right,
            } => {
                let gap = px(DROP_GAP);
                let top_left = in_owner(control.left, control.top);
                let bottom_right = in_owner(control.right, control.bottom);
                let rect = Bounds::from_corners(
                    point(top_left.x, top_left.y - gap),
                    point(bottom_right.x, bottom_right.y + gap),
                );
                let (anchor, gravity) = if *align_right {
                    (PopupAnchor::BottomRight, PopupGravity::BottomLeft)
                } else {
                    (PopupAnchor::BottomLeft, PopupGravity::BottomRight)
                };
                (
                    rect,
                    anchor,
                    gravity,
                    Adjust::FLIP_Y | Adjust::SLIDE_X | Adjust::SLIDE_Y,
                )
            }
            // Over a control, the gap kept on either side.
            Anchor::Above { control } => {
                let gap = px(DROP_GAP);
                let top_left = in_owner(control.left, control.top);
                let bottom_right = in_owner(control.right, control.bottom);
                (
                    Bounds::from_corners(
                        point(top_left.x, top_left.y - gap),
                        point(bottom_right.x, bottom_right.y + gap),
                    ),
                    PopupAnchor::TopLeft,
                    PopupGravity::TopRight,
                    Adjust::FLIP_Y | Adjust::SLIDE_X | Adjust::SLIDE_Y,
                )
            }
            // Beside its row, overlapping its parent level, on the side the parent opened to and
            // on the other where that doesn't fit; slid over the parent where neither does.
            Anchor::Beside { parent, row, pad } => {
                let parent = parent.upgrade()?;
                let parent_panel = parent.panel.get()?.size;
                let top = row()?.top() - *pad;
                let rect = Bounds::from_corners(
                    point(px(SHADOW_X + OVERLAP), top),
                    point(px(SHADOW_X - OVERLAP) + parent_panel.width, top + px(1.)),
                );
                let (anchor, gravity) = if parent.left.get() {
                    (PopupAnchor::TopLeft, PopupGravity::BottomLeft)
                } else {
                    (PopupAnchor::TopRight, PopupGravity::BottomRight)
                };
                (
                    rect,
                    anchor,
                    gravity,
                    Adjust::FLIP_X | Adjust::SLIDE_X | Adjust::SLIDE_Y,
                )
            }
        };
        Some(PopupOptions {
            parent: self.parent,
            anchor_rect,
            anchor,
            gravity,
            constraint_adjustment,
            offset: Point::default(),
            grab: false,
        })
    }
}
