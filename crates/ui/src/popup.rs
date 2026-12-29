// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Menus in windows of their own.
//!
//! A menu level, each submenu, and the dropdown lists that are menus are each a borderless popup
//! window (`WindowKind::AnchoredPopup`, see `third_party/README.md`) owned by the window the menu
//! belongs to. A popup is never activated and never takes focus: keys still go to that window,
//! which keeps the menu's key context and actions, and a text box keeps editing. The panel is
//! drawn as before (rounded, shadow, fade) with room around it for the shadow, and the window is
//! sized to it. Only the panel takes the mouse: a press on the room for the shadow acts on what is
//! below it, as beside a Windows menu. It can reach past the main window, up to the edge of the
//! monitor's work area, like a Windows menu.
//!
//! Placement is done in physical screen pixels, so monitors with different scales line up:
//! - at a point (a right-click): below and right of it, flipped up or left only where it doesn't
//!   fit the work area, then kept inside it ([`place_at`]);
//! - beside a submenu row: on the side its parent level opened to, otherwise on the other side of
//!   that level, never past the levels further out; if neither side fits it covers its parent,
//!   as in Windows ([`place_beside`]);
//! - under a control (a dropdown): below it, or above when it doesn't fit ([`place_below`]).
//! - over a control at the bottom of a window: above it, or below when it doesn't fit
//!   ([`place_above`]).
//!
//! The owner keeps the menu state; a popup's content is drawn from it on every frame, so rows
//! filled in later show up in the popup, which then fits itself to them. A popup closes itself
//! once its content is gone.

#[cfg(target_os = "linux")]
mod wayland;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gpui::popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions};

use crate::theme::UiFont as _;
use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Bounds, Context, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels,
    PlatformInput, Point, Render, Size, Styled as _, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, point, px, size,
};

/// Room around a panel for its shadow. Menus use `theme::elev_menu`, whose widest layer in the
/// dark theme is 6 px down with sigma 12 (#798), and the tab ghost `theme::elev_float` (at most
/// 3 px down, sigma 6). The margins hold the visible part of a menu's shadow, about two sigmas
/// past the panel on every side once its offset is counted: what they cut off of its tail darkens
/// by well under 1%. Only the panel takes the mouse (`os_popup::set_hit_area`), so the larger room
/// doesn't take clicks from what is under it.
pub(crate) const SHADOW_X: f32 = 28.;
/// Room above the panel (the shadows are offset down, so less is needed than below).
pub(crate) const SHADOW_TOP: f32 = 20.;
/// Room below the panel.
pub(crate) const SHADOW_BOTTOM: f32 = 36.;
/// A submenu overlaps its parent level by this much, as before.
const OVERLAP: f32 = 2.;
/// Space between a control and the dropdown under it.
const DROP_GAP: f32 = 4.;
/// Widest a popup window starts, so its panel lays out at its natural width before the window is
/// fitted to it.
const START_W: f32 = 640.;

/// A rectangle in physical screen pixels (right and bottom exclusive).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenRect {
    /// Left edge.
    pub left: i32,
    /// Top edge.
    pub top: i32,
    /// Right edge (exclusive).
    pub right: i32,
    /// Bottom edge (exclusive).
    pub bottom: i32,
}

impl ScreenRect {
    /// The rectangle at `(left, top)` of `width` by `height`.
    pub const fn new(left: i32, top: i32, width: i32, height: i32) -> Self {
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    /// Its width.
    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    /// Its height.
    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// How far `(x, y)` is from this rectangle (0 inside), squared.
    fn distance_to(self, x: i32, y: i32) -> i64 {
        let dx = i64::from((self.left - x).max(0).max(x - (self.right - 1)));
        let dy = i64::from((self.top - y).max(0).max(y - (self.bottom - 1)));
        dx * dx + dy * dy
    }
}

/// A monitor: its whole area, its work area (without the taskbar and docked bars) and its scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    /// The whole monitor.
    pub bounds: ScreenRect,
    /// The part popups may use: without the taskbar and docked bars.
    pub work: ScreenRect,
    /// Its DPI scale (1.0 at 96 DPI).
    pub scale: f32,
}

/// The monitor `(x, y)` is on, or the nearest one when it is on none.
pub(crate) fn monitor_at(monitors: &[Monitor], x: i32, y: i32) -> Monitor {
    monitors
        .iter()
        .find(|m| m.bounds.contains(x, y))
        .or_else(|| monitors.iter().min_by_key(|m| m.bounds.distance_to(x, y)))
        .copied()
        .unwrap_or(Monitor {
            bounds: ScreenRect::new(0, 0, 1920, 1080),
            work: ScreenRect::new(0, 0, 1920, 1080),
            scale: 1.,
        })
}

/// One coordinate of a popup `len` long that starts at `at` and runs toward the end of
/// `start..end`: flipped to end at `at` when it doesn't fit, kept inside when neither fits.
fn flip_or_clamp(at: i32, len: i32, start: i32, end: i32) -> i32 {
    let place = if at + len <= end {
        at
    } else if at - len >= start {
        at - len
    } else {
        end - len
    };
    // A point off the work area (on the taskbar) still gives a place inside it.
    place.min(end - len).max(start)
}

/// A menu opened at `at` (a right-click): its top-left corner there, flipped left or up only
/// where it doesn't fit `work`, and kept inside it when neither way fits. `size` is physical.
pub(crate) fn place_at(at: (i32, i32), size: (i32, i32), work: ScreenRect) -> ScreenRect {
    let left = flip_or_clamp(at.0, size.0, work.left, work.right);
    let top = flip_or_clamp(at.1, size.1, work.top, work.bottom);
    ScreenRect::new(left, top, size.0, size.1)
}

/// A submenu beside its parent level `parent`, its first row at `row_top`: on the side the parent
/// opened to (`left`), overlapping it by `overlap`; on the other side of the parent when that
/// doesn't fit `work`, never past the levels further out. When neither fits, it takes the side with
/// more room and is kept inside, covering the parent as in Windows. Shifted up when it would run
/// past the bottom. Returns the place and whether it opens to the left.
pub(crate) fn place_beside(
    parent: ScreenRect,
    row_top: i32,
    size: (i32, i32),
    work: ScreenRect,
    left: bool,
    overlap: i32,
) -> (ScreenRect, bool) {
    let (width, height) = size;
    let right_x = parent.right - overlap;
    let left_x = parent.left + overlap - width;
    let fits_right = right_x + width <= work.right;
    let fits_left = left_x >= work.left;
    let goes_left = match (left, fits_left, fits_right) {
        (true, true, _) | (false, true, false) => true,
        (false, _, true) | (true, false, true) => false,
        // Neither side: the roomier one, kept inside the work area.
        (_, false, false) => parent.left - work.left > work.right - parent.right,
    };
    let x = if goes_left { left_x } else { right_x };
    let x = x.min(work.right - width).max(work.left);
    let y = row_top.min(work.bottom - height).max(work.top);
    (ScreenRect::new(x, y, width, height), goes_left)
}

/// [`place_beside`] for a submenu drawn in its own window's content rather than in a popup (a
/// flyout's): beside the panel `parent`, its first row at `top`, the whole of it `size`, inside
/// `room`; all in the window's logical pixels. Returns its top-left corner and whether it opens
/// to the left.
pub fn place_in_window(
    parent: Bounds<Pixels>,
    top: Pixels,
    size: Size<Pixels>,
    room: Bounds<Pixels>,
) -> (Point<Pixels>, bool) {
    let rect = |b: Bounds<Pixels>| ScreenRect {
        left: phys(f32::from(b.left()), 1.),
        top: phys(f32::from(b.top()), 1.),
        right: phys(f32::from(b.right()), 1.),
        bottom: phys(f32::from(b.bottom()), 1.),
    };
    let size = (
        f32::from(size.width).ceil() as i32,
        f32::from(size.height).ceil() as i32,
    );
    let (place, left) = place_beside(
        rect(parent),
        phys(f32::from(top), 1.),
        size,
        rect(room),
        false,
        phys(OVERLAP, 1.),
    );
    (point(px(place.left as f32), px(place.top as f32)), left)
}

/// A dropdown under `control`, `gap` below it; above when it doesn't fit below but does above.
/// Left edges line up, or right edges with `align_right`; kept inside `work`.
pub(crate) fn place_below(
    control: ScreenRect,
    size: (i32, i32),
    work: ScreenRect,
    align_right: bool,
    gap: i32,
) -> ScreenRect {
    let (width, height) = size;
    let below = control.bottom + gap;
    let above = control.top - gap - height;
    let y = if below + height <= work.bottom || above < work.top {
        below.min(work.bottom - height).max(work.top)
    } else {
        above
    };
    let x = if align_right {
        control.right - width
    } else {
        control.left
    };
    let x = x.min(work.right - width).max(work.left);
    ScreenRect::new(x, y, width, height)
}

/// A list over `control`, `gap` above it; below when it doesn't fit above but does below, else as
/// near as `work` leaves room. Left edges line up.
pub(crate) fn place_above(
    control: ScreenRect,
    size: (i32, i32),
    work: ScreenRect,
    gap: i32,
) -> ScreenRect {
    let (width, height) = size;
    let above = control.top - gap - height;
    let below = control.bottom + gap;
    let y = if above >= work.top || below + height > work.bottom {
        above.max(work.top)
    } else {
        below
    };
    let x = control.left.min(work.right - width).max(work.left);
    ScreenRect::new(x, y, width, height)
}

/// Whether a panel placed at `panel` for `anchor` opened upward. At a point: when more of it is
/// above the point than below, which is the case for a menu flipped up to fit ([`place_at`]) and
/// for one too tall to fit either way that ends up mostly above the point. By a control: when
/// it went above it ([`place_below`]). A submenu never does: it is lined up with its row.
fn opens_up(anchor: &Anchor, panel: ScreenRect) -> bool {
    match anchor {
        Anchor::At(_, y) => i64::from(panel.top) + i64::from(panel.bottom) < 2 * i64::from(*y),
        Anchor::Below { control, .. } | Anchor::Above { control } => panel.bottom <= control.top,
        Anchor::Beside { .. } => false,
    }
}

/// Where a popup goes.
pub enum Anchor {
    /// Its top-left corner at a point (a right-click), in physical screen pixels.
    At(i32, i32),
    /// Beside a row of another popup (a submenu). `row` says where the row is in that popup's
    /// window (logical pixels); `pad` is this panel's padding above its first row, so the first
    /// row lines up with it.
    Beside {
        /// The popup the row is in.
        parent: Weak<PopupState>,
        /// Where the row is now, in the parent's window.
        row: Rc<dyn Fn() -> Option<Bounds<Pixels>>>,
        /// This panel's padding above its first row.
        pad: Pixels,
    },
    /// Under a control (a dropdown), in physical screen pixels; right edges line up with
    /// `align_right`.
    Below {
        /// The control, in physical screen pixels.
        control: ScreenRect,
        /// Line up the right edges instead of the left ones.
        align_right: bool,
    },
    /// Over a control at the bottom of its window, in physical screen pixels; left edges line up.
    Above {
        /// The control, in physical screen pixels.
        control: ScreenRect,
    },
}

/// The popups of one menu (a level and its submenus). Each redraws when another moves, since a
/// submenu sits beside its parent and a parent row's chevron points where its submenu opened.
#[derive(Clone, Default)]
pub struct Group(Rc<RefCell<Vec<AnyWindowHandle>>>);

impl Group {
    /// Redraws every popup of the group, after the current update.
    pub fn refresh(&self, cx: &mut App) {
        let windows = self.0.borrow().clone();
        cx.defer(move |cx| {
            for window in windows {
                let _ = window.update(cx, |_, window, _| window.refresh());
            }
        });
    }
}

/// What a popup draws: its panel, given the tallest it may be. `None` once the menu (or this
/// level of it) is gone, and the popup closes.
pub type Content = Rc<dyn Fn(Pixels, &mut Window, &mut App) -> Option<AnyElement>>;
/// Closes the menu, for a press beside the panel (on its shadow), which counts as outside it.
pub type Dismiss = Rc<dyn Fn(&mut App)>;

/// An open popup: where it is and which way it opened.
pub struct PopupState {
    anchor: Anchor,
    /// The monitor it is on: where it opened, or where a moved popup is now.
    monitor: Cell<Monitor>,
    /// The panel in its window (logical pixels), once drawn.
    panel: Cell<Option<Bounds<Pixels>>>,
    /// The panel's place on the screen, once placed.
    placed: Cell<Option<ScreenRect>>,
    /// How often it was placed with its top elsewhere than before ([`Self::moves`]).
    moves: Cell<u32>,
    /// The window's place (the panel and the room for its shadow).
    frame: Cell<Option<ScreenRect>>,
    left: Cell<bool>,
    /// Whether it opened upward, away from where it was asked to open: set when it is first
    /// placed and kept, so a menu that grows later doesn't change its mind ([`Self::opened_up`]).
    opened_up: Cell<Option<bool>>,
    window: Cell<Option<AnyWindowHandle>>,
    group: Group,
    /// A popup opened at a point that was moved since (a drag image following the pointer).
    moved_to: Cell<Option<Moved>>,
    /// The button of a press beside the panel that was handed to the window below (see
    /// `PopupView`), whose release goes there too.
    passing: Cell<Option<MouseButton>>,
    /// Under Wayland, where the compositor places it (`popup/wayland.rs`); `None` elsewhere.
    #[cfg(target_os = "linux")]
    wayland: Option<wayland::Placement>,
}

/// Where a moved popup goes (physical screen pixels): its top-left corner at `at`, or, where it
/// doesn't fit, its far corner at `flip` (the other side of the pointer, so it never covers it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    /// Where its top-left corner goes where it fits.
    pub at: (i32, i32),
    /// Where its far corner goes where it doesn't.
    pub flip: (i32, i32),
}

/// A panel of `size` placed at `moved`, kept inside `work`.
fn place_moved(moved: Moved, size: (i32, i32), work: ScreenRect) -> ScreenRect {
    let left = if moved.at.0 + size.0 <= work.right {
        moved.at.0
    } else {
        moved.flip.0 - size.0
    };
    let top = if moved.at.1 + size.1 <= work.bottom {
        moved.at.1
    } else {
        moved.flip.1 - size.1
    };
    let left = left.clamp(work.left, (work.right - size.0).max(work.left));
    let top = top.clamp(work.top, (work.bottom - size.1).max(work.top));
    ScreenRect::new(left, top, size.0, size.1)
}

impl PopupState {
    /// Moves a popup opened at a point to `at` (physical screen pixels) on its next frame, which
    /// is asked for here.
    pub fn move_to(&self, to: Moved, cx: &mut App) {
        if self.moved_to.get() == Some(to) {
            return;
        }
        self.moved_to.set(Some(to));
        // Wayland: drawn again, it asks the compositor to put it there.
        #[cfg(target_os = "linux")]
        if self.wayland.is_some() {
            self.group.refresh(cx);
            return;
        }
        // Onto a monitor with another scale: drawn again, it gets that monitor's size.
        let monitor = monitor_at(&monitors(), to.at.0, to.at.1);
        if monitor != self.monitor.get() {
            self.monitor.set(monitor);
            self.group.refresh(cx);
            return;
        }
        // Placed already: the window moves as it is, without drawing again (a redraw racing the
        // move leaves parts of the last frame behind). A frame drawn later places it the same way.
        let (Some(panel), Some(frame), Some(window)) =
            (self.panel.get(), self.frame.get(), self.window.get())
        else {
            self.group.refresh(cx);
            return;
        };
        let Some((placed, _)) = self.target(panel.size) else {
            return;
        };
        let (dx, dy) = (
            placed.left - self.placed.get().map_or(placed.left, |p| p.left),
            placed.top - self.placed.get().map_or(placed.top, |p| p.top),
        );
        let moved = ScreenRect {
            left: frame.left + dx,
            top: frame.top + dy,
            right: frame.right + dx,
            bottom: frame.bottom + dy,
        };
        self.placed.set(Some(placed));
        self.frame.set(Some(moved));
        if let Ok(Some(hwnd)) = window.update(cx, |_, window, _| hwnd_of(window)) {
            // Not now: the window answers the move at once, while the app is busy with the event
            // that moved it.
            cx.foreground_executor()
                .spawn(async move { crate::os_popup::move_popup(hwnd, moved) })
                .detach();
        }
    }

    /// Whether it opened to the left of its parent level.
    pub const fn opens_left(&self) -> bool {
        self.left.get()
    }

    /// The popup's window, once it is open.
    pub const fn window(&self) -> Option<AnyWindowHandle> {
        self.window.get()
    }

    /// Whether it opened upward when it was first placed (`None` until then): a menu opened at a
    /// point ([`Anchor::At`]) that had to flip up to fit, or that covers the point with more of it
    /// above than below; a dropdown placed above its control. Decided once: a menu whose rows
    /// come in later and that is placed again keeps the answer, so what it draws by it (the
    /// context menu's icon row, #671) doesn't jump from one end to the other.
    pub const fn opened_up(&self) -> Option<bool> {
        self.opened_up.get()
    }

    /// How often all of its rows moved on the screen since it opened: it grew, and was placed
    /// again to fit, or to end at the point it opened up from.
    pub const fn moves(&self) -> u32 {
        self.moves.get()
    }

    /// Whether its window was placed on the screen and shown (asked to, after its first frame),
    /// for the log. Not under Wayland, where the compositor places it.
    pub const fn on_screen(&self) -> bool {
        self.frame.get().is_some()
    }

    /// The panel's place on the screen (physical pixels), once placed.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn placed(&self) -> Option<ScreenRect> {
        self.placed.get()
    }

    /// Where the panel as last drawn has its top left corner in `window`, which may be far outside
    /// it, in the logical pixels of that window.
    pub fn corner_in(&self, window: &Window) -> Option<Point<Pixels>> {
        let at = self.drawn_on_screen()?;
        Some(window_point(
            content_origin(window),
            (at.left as f32, at.top as f32),
            window.scale_factor(),
        ))
    }

    /// Where the panel as last drawn is on the screen (physical pixels): its window's place plus
    /// its place in the window.
    pub(crate) fn drawn_on_screen(&self) -> Option<ScreenRect> {
        let (frame, panel) = (self.frame.get()?, self.panel.get()?);
        let scale = self.monitor.get().scale;
        let left = frame.left + phys(f32::from(panel.origin.x), scale);
        let top = frame.top + phys(f32::from(panel.origin.y), scale);
        let size = phys_size(panel.size, scale);
        Some(ScreenRect::new(left, top, size.0, size.1))
    }

    /// The tallest the panel may be: its monitor's work area, less the room for the shadow.
    fn max_height(&self) -> Pixels {
        let monitor = self.monitor.get();
        px(monitor.work.height() as f32 / monitor.scale - SHADOW_TOP - SHADOW_BOTTOM)
    }

    /// Where the panel goes for a panel of `panel` size, and whether it opens to the left.
    fn target(&self, panel: Size<Pixels>) -> Option<(ScreenRect, bool)> {
        let monitor = self.monitor.get();
        let scale = monitor.scale;
        let size = phys_size(panel, scale);
        let work = monitor.work;
        Some(match &self.anchor {
            Anchor::At(x, y) => match self.moved_to.get() {
                Some(moved) => (place_moved(moved, size, work), false),
                None => (place_at((*x, *y), size, work), false),
            },
            Anchor::Below {
                control,
                align_right,
            } => (
                place_below(*control, size, work, *align_right, phys(DROP_GAP, scale)),
                false,
            ),
            Anchor::Above { control } => (
                place_above(*control, size, work, phys(DROP_GAP, scale)),
                false,
            ),
            Anchor::Beside { parent, row, pad } => {
                let parent = parent.upgrade()?;
                let (parent_panel, parent_frame) = (parent.placed.get()?, parent.frame.get()?);
                let row = row()?;
                let row_top = parent_frame.top
                    + phys(f32::from(row.top()), parent.monitor.get().scale)
                    - phys(f32::from(*pad), scale);
                place_beside(
                    parent_panel,
                    row_top,
                    size,
                    work,
                    parent.left.get(),
                    phys(OVERLAP, scale),
                )
            }
        })
    }

    /// After the panel was laid out at `bounds` in its window: moves the window where it goes.
    fn drawn(&self, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
        self.panel.set(Some(bounds));
        #[cfg(target_os = "linux")]
        if let Some(wayland) = &self.wayland {
            wayland.drawn(self, bounds, window, cx);
            return;
        }
        let Some((panel, left)) = self.target(bounds.size) else {
            return;
        };
        if self.opened_up.get().is_none() {
            self.opened_up.set(Some(opens_up(&self.anchor, panel)));
        }
        if self.placed.get() == Some(panel) && self.left.get() == left {
            return;
        }
        let scale = self.monitor.get().scale;
        // The panel's resting place in its window, not `bounds.origin`: a panel that slides in is
        // first drawn off that place, and a window fitted to that first frame would leave the
        // panel short of its target once the slide ends (a dropdown a few pixels too low).
        let frame = ScreenRect {
            left: panel.left - phys(SHADOW_X, scale),
            top: panel.top - phys(SHADOW_TOP, scale),
            right: panel.right + phys(SHADOW_X, scale),
            bottom: panel.bottom + phys(SHADOW_BOTTOM, scale),
        };
        if self.placed.get().is_some_and(|was| was.top != panel.top) {
            self.moves.set(self.moves.get().wrapping_add(1));
        }
        self.placed.set(Some(panel));
        self.frame.set(Some(frame));
        self.left.set(left);
        if let Some(hwnd) = hwnd_of(window) {
            // Only the panel takes the mouse: a press on the room around it for the shadow
            // reaches what is below, as beside a File Explorer menu (#600).
            let area = ScreenRect {
                left: panel.left - frame.left,
                top: panel.top - frame.top,
                right: panel.right - frame.left,
                bottom: panel.bottom - frame.top,
            };
            crate::os_popup::set_hit_area(hwnd, area);
            // An opaque X11 popup, whose room around the panel would show black.
            #[cfg(target_os = "linux")]
            crate::os_popup::cut_to_panel(hwnd, area, phys(f32::from(crate::theme::r_12()), scale));
            // Not now: the window answers the move at once, and GPUI is drawing it.
            cx.foreground_executor()
                .spawn(async move { crate::os_popup::move_popup(hwnd, frame) })
                .detach();
        }
        self.group.refresh(cx);
    }

    /// Whether `position` (in its window) is on the panel.
    fn on_panel(&self, position: Point<Pixels>) -> bool {
        self.panel.get().is_some_and(|b| b.contains(&position))
    }

    /// Where `position` (in this popup's window) is in window `main`, in its logical pixels;
    /// `None` when it is outside that window or the popup isn't placed yet.
    fn in_window(
        &self,
        position: Point<Pixels>,
        main: AnyWindowHandle,
        cx: &mut App,
    ) -> Option<Point<Pixels>> {
        let frame = self.frame.get()?;
        let scale = self.monitor.get().scale;
        let screen = (
            frame.left as f32 + f32::from(position.x) * scale,
            frame.top as f32 + f32::from(position.y) * scale,
        );
        main.update(cx, |_, window, _| {
            let at = window_point(content_origin(window), screen, window.scale_factor());
            Bounds::new(Point::default(), window.viewport_size())
                .contains(&at)
                .then_some(at)
        })
        .ok()
        .flatten()
    }
}

/// Dispatches `event` in window `main` after the current one, as if it had happened there.
fn pass_to(main: AnyWindowHandle, event: PlatformInput, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = main.update(cx, |_, window, cx| {
            let _ = window.dispatch_event(event, cx);
            window.refresh();
        });
    });
}

fn phys(logical: f32, scale: f32) -> i32 {
    (logical * scale).round() as i32
}

/// A panel of `size` (logical pixels) in the physical pixels of a monitor at `scale`, rounded up
/// so none of it is cut off.
fn phys_size(size: Size<Pixels>, scale: f32) -> (i32, i32) {
    (
        (f32::from(size.width) * scale).ceil() as i32,
        (f32::from(size.height) * scale).ceil() as i32,
    )
}

/// What a popup needs of window `owner`.
struct Owner {
    /// Its origin as GPUI has it (logical pixels), which is all Wayland tells.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only Wayland places popups by it")
    )]
    origin: Point<Pixels>,
    /// Where its content starts on the screen ([`content_origin`]).
    content: (i32, i32),
    /// Its scale.
    scale: f32,
    /// Under Wayland, the size of the output it is on (logical pixels), all a popup learns of the
    /// screen there.
    wayland_display: Option<Size<Pixels>>,
}

/// What a popup needs of window `owner` ([`Owner`]).
fn read_owner(owner: AnyWindowHandle, cx: &mut App) -> Option<Owner> {
    owner
        .update(cx, |_, window, cx| {
            // An X11 owner (its window has an id) has X11 popups, which X11 gives no monitor's
            // scale: GPUI draws every window at the owner's.
            #[cfg(target_os = "linux")]
            if hwnd_of(window).is_some() {
                crate::os_popup::owner_on_x11(window.scale_factor());
            }
            #[cfg(target_os = "linux")]
            let wayland_display = wayland::is_wayland(window).then(|| {
                window
                    .display(cx)
                    .map_or_else(|| size(px(1920.), px(1080.)), |d| d.bounds().size)
            });
            #[cfg(not(target_os = "linux"))]
            let wayland_display = {
                let _ = cx;
                None
            };
            let content = content_origin(window);
            let kept = kept_origin(window);
            // More than rounding apart: GPUI's copy is behind, and popups placed by it would land
            // elsewhere (#2180).
            if (content.0 - kept.0).abs() > 1 || (content.1 - kept.1).abs() > 1 {
                log::info!(
                    "popup owner: the system has its content at {content:?}, GPUI at {kept:?} \
                     (scale {})",
                    window.scale_factor()
                );
            }
            Owner {
                origin: window.bounds().origin,
                content,
                scale: window.scale_factor(),
                wayland_display,
            }
        })
        .ok()
}

/// The monitor a popup at `anchor` opens on. Under Wayland (`wayland_display`, the owner's
/// output) the "screen" is the owner's own pixels, and the output only bounds how tall a panel may
/// be.
fn monitor_for(
    anchor: &Anchor,
    wayland_display: Option<Size<Pixels>>,
    owner_scale: f32,
) -> Option<Monitor> {
    Some(match (wayland_display, anchor) {
        (Some(display), Anchor::At(..) | Anchor::Below { .. } | Anchor::Above { .. }) => {
            let whole = ScreenRect::new(
                0,
                0,
                phys(f32::from(display.width), owner_scale),
                phys(f32::from(display.height), owner_scale),
            );
            Monitor {
                bounds: whole,
                work: whole,
                scale: owner_scale,
            }
        }
        (_, Anchor::At(x, y)) => monitor_at(&monitors(), *x, *y),
        // A control across two monitors: the one with the edge the list lines up with, where
        // it can stay lined up, not the one its left edge happens to be on.
        (
            _,
            Anchor::Below {
                control,
                align_right,
            },
        ) => {
            let x = if *align_right {
                control.right - 1
            } else {
                control.left
            };
            monitor_at(&monitors(), x, i32::midpoint(control.top, control.bottom))
        }
        (_, Anchor::Above { control }) => monitor_at(
            &monitors(),
            control.left,
            i32::midpoint(control.top, control.bottom),
        ),
        (_, Anchor::Beside { parent, .. }) => parent.upgrade()?.monitor.get(),
    })
}

/// Opens a popup owned by window `owner`. Call it outside entity updates (from `App::defer`): the
/// popup draws its content at once, and the content reads its owner's state. `reads_owner`: the
/// content reads the state of views in `owner` (`Single::ensure`, the context menu), rather than
/// something handed to it. `None` when the window could not be made.
pub fn open(
    owner: AnyWindowHandle,
    anchor: Anchor,
    group: &Group,
    content: Content,
    dismiss: Dismiss,
    reads_owner: bool,
    cx: &mut App,
) -> Option<Rc<PopupState>> {
    let owner_is = read_owner(owner, cx)?;
    let (owner_content, owner_scale, wayland_display) =
        (owner_is.content, owner_is.scale, owner_is.wayland_display);
    // Under Wayland a submenu's popup is a child of its parent level's.
    let wayland_parent = match (wayland_display, &anchor) {
        (Some(_), Anchor::Beside { parent, .. }) => Some(parent.upgrade()?.window.get()?),
        (Some(_), Anchor::At(..) | Anchor::Below { .. } | Anchor::Above { .. }) => Some(owner),
        (None, _) => None,
    };
    #[cfg(target_os = "linux")]
    let wayland =
        wayland_parent.map(|parent| wayland::Placement::new(parent, owner_is.origin, owner_scale));
    let monitor = monitor_for(&anchor, wayland_display, owner_scale)?;
    let state = Rc::new(PopupState {
        anchor,
        monitor: Cell::new(monitor),
        panel: Cell::new(None),
        placed: Cell::new(None),
        moves: Cell::new(0),
        frame: Cell::new(None),
        left: Cell::new(false),
        opened_up: Cell::new(None),
        window: Cell::new(None),
        group: group.clone(),
        moved_to: Cell::new(None),
        passing: Cell::new(None),
        #[cfg(target_os = "linux")]
        wayland,
    });
    // Made hidden over the monitor's work area, where it gets that monitor's scale, and large
    // enough for the panel's natural size; its first frame fits and places it, and shows it.
    let work = monitor.work;
    let anchor_rect = Bounds::new(
        window_point(
            owner_content,
            (work.left as f32, work.top as f32),
            owner_scale,
        ),
        Size::default(),
    );
    let start = size(
        px((work.width() as f32 / monitor.scale).min(START_W)),
        px(work.height() as f32 / monitor.scale),
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(Point::default(), start))),
        titlebar: None,
        focus: false,
        show: false,
        // Under Wayland these are replaced before it shows (`popup/wayland.rs`), but not its
        // parent: a submenu's is its parent level.
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent: wayland_parent.unwrap_or(owner),
            anchor_rect,
            anchor: PopupAnchor::TopLeft,
            gravity: PopupGravity::BottomRight,
            constraint_adjustment: PopupConstraintAdjustment::empty(),
            offset: Point::default(),
            grab: false,
        }),
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let view_state = Rc::clone(&state);
    let handle = cx
        .open_window(options, move |_, cx| {
            cx.new(|_| PopupView {
                state: view_state,
                content,
                dismiss,
                main: owner,
                owner: reads_owner.then_some(owner),
            })
        })
        .inspect_err(|err| log::warn!("could not open a menu window: {err:#}"))
        .ok()?;
    let handle: AnyWindowHandle = handle.into();
    state.window.set(Some(handle));
    group.0.borrow_mut().push(handle);
    // It drew before its handle was known: place it again now that the group can refresh it.
    group.refresh(cx);
    Some(state)
}

/// The window of a menu with a single level (tab, sidebar and history menus, a text box's edit
/// menu, the dropdowns that are menus), kept in the owner's state next to the menu. A new menu gets
/// a new one; the window of the one before closes itself.
pub struct Single {
    serial: u64,
    owner: Option<AnyWindowHandle>,
    state: Option<Rc<PopupState>>,
    opening: bool,
    failed: bool,
    watch: Vec<gpui::Subscription>,
}

impl Default for Single {
    fn default() -> Self {
        Self::new()
    }
}

impl Single {
    /// A window slot for a new menu; the menu's window opens when it is first drawn.
    pub fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            serial: NEXT.fetch_add(1, Ordering::Relaxed),
            owner: None,
            state: None,
            opening: false,
            failed: false,
            watch: Vec::new(),
        }
    }

    /// The popup's window, once open.
    pub fn window(&self) -> Option<AnyWindowHandle> {
        self.state.as_ref()?.window()
    }

    /// The popup, once open, for a submenu beside one of its rows ([`Anchor::Beside`]).
    pub fn state(&self) -> Option<Rc<PopupState>> {
        self.state.clone()
    }

    /// Tests: where the popup's panel was placed on the screen (physical pixels), once placed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn placed(&self) -> Option<ScreenRect> {
        self.state.as_ref()?.placed()
    }

    /// Tests: where the popup's panel as last drawn is on the screen.
    #[cfg(any(test, feature = "test-support"))]
    pub fn drawn_on_screen(&self) -> Option<ScreenRect> {
        self.state.as_ref()?.drawn_on_screen()
    }

    /// The window the menu belongs to, where its rows run (`listener_in`).
    pub const fn owner(&self) -> Option<AnyWindowHandle> {
        self.owner
    }

    /// From the owner's render while the menu is open in `window`: opens its popup once, placed at
    /// `anchor`. `slot` finds this again in the owner; `content` draws the panel (given the tallest
    /// it may be) and runs in the popup; `close` closes the menu, and also runs when `window` stops
    /// being the active window or moves, as a Windows menu closes then.
    pub fn ensure<T: 'static>(
        &mut self,
        anchor: impl FnOnce() -> Anchor,
        slot: fn(&mut T) -> Option<&mut Self>,
        content: fn(&mut T, Pixels, &mut Window, &mut Context<T>) -> Option<AnyElement>,
        close: fn(&mut T, &mut Window, &mut Context<T>),
        window: &mut Window,
        cx: &mut Context<T>,
    ) {
        let serial = self.serial;
        let this = cx.weak_entity();
        let content: Content = Rc::new(move |max_h, window, cx| {
            this.update(cx, |owner, cx| {
                if slot(owner).is_some_and(|single| single.serial == serial) {
                    content(owner, max_h, window, cx)
                } else {
                    None
                }
            })
            .ok()
            .flatten()
        });
        self.open_once(anchor, slot, content, true, close, window, cx);
    }

    /// [`Self::ensure`] for a panel built elsewhere and handed over in `content`, which doesn't
    /// read the owner (a settings dropdown's list, built while the page draws).
    pub fn ensure_handed<T: 'static>(
        &mut self,
        anchor: impl FnOnce() -> Anchor,
        slot: fn(&mut T) -> Option<&mut Self>,
        content: Content,
        close: fn(&mut T, &mut Window, &mut Context<T>),
        window: &mut Window,
        cx: &mut Context<T>,
    ) {
        self.open_once(anchor, slot, content, false, close, window, cx);
    }

    /// This menu's number, different for every menu.
    pub const fn serial(&self) -> u64 {
        self.serial
    }

    fn open_once<T: 'static>(
        &mut self,
        anchor: impl FnOnce() -> Anchor,
        slot: fn(&mut T) -> Option<&mut Self>,
        content: Content,
        reads_owner: bool,
        close: fn(&mut T, &mut Window, &mut Context<T>),
        window: &mut Window,
        cx: &mut Context<T>,
    ) {
        if self.watch.is_empty() {
            self.owner = Some(window.window_handle());
            self.watch = close_with_window(window, cx, close);
        }
        if self.state.is_some() || self.opening || self.failed {
            return;
        }
        self.opening = true;
        let (serial, owner, anchor) = (self.serial, window.window_handle(), anchor());
        let this = cx.weak_entity();
        // Not now: the popup draws its content as it opens, which may read the owner.
        App::defer(cx, move |cx| {
            let dismiss: Dismiss = {
                let this = this.clone();
                Rc::new(move |cx| {
                    let _ = owner.update(cx, |_, window, cx| {
                        this.update(cx, |owner, cx| close(owner, window, cx))
                    });
                })
            };
            let state = open(
                owner,
                anchor,
                &Group::default(),
                content,
                dismiss,
                reads_owner,
                cx,
            );
            let _ = this.update(cx, |owner, cx| {
                if let Some(single) = slot(owner).filter(|single| single.serial == serial) {
                    single.opening = false;
                    single.failed = state.is_none();
                    single.state = state;
                }
                // The owner draws again and learns the popup's window: closing the menu later
                // redraws that window so it goes, even if nothing else made the owner draw in
                // between (a settings dropdown stayed open after a click beside it).
                cx.notify();
            });
        });
    }
}

/// How long a window that belongs to a menu's may hold the activation before the menu closes.
const FLASH: std::time::Duration = std::time::Duration::from_millis(150);

/// Runs `close` when `window` stops being the active window (a click in another program, on the
/// taskbar, Alt+Tab) or moves or changes size, as a Windows menu closes then. Keep the
/// subscriptions while the menu is open.
///
/// A window that belongs to `window`, as a context menu extension makes one while the menu fills
/// in, can take the activation and give it back at once: the menu closed by itself, with Arke in
/// front all along (#1707). So unless another program's window is in front, it only closes if
/// `window` isn't back in front after [`FLASH`].
pub fn close_with_window<T: 'static>(
    window: &mut Window,
    cx: &mut Context<T>,
    close: fn(&mut T, &mut Window, &mut Context<T>),
) -> Vec<gpui::Subscription> {
    let opened_at = window.bounds();
    // Dropped with the subscription: the menu is closed, and another may be open.
    let menu = Rc::new(());
    vec![
        cx.observe_window_activation(window, move |this, window, cx| {
            if window.is_window_active() {
                return;
            }
            let taken_by = crate::os_popup::in_front();
            if whose_in_front(window) == InFront::Other {
                log::info!("menu closes: in front of its window is {taken_by}");
                close(this, window, cx);
                return;
            }
            let menu = Rc::downgrade(&menu);
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(FLASH).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if menu.upgrade().is_none() {
                        return;
                    }
                    if whose_in_front(window) == InFront::This {
                        log::info!("menu stays: its window was inactive for a moment ({taken_by})");
                    } else {
                        log::info!("menu closes: in front of its window stays {taken_by}");
                        close(this, window, cx);
                    }
                });
            })
            .detach();
        }),
        // GPUI reports bounds on activation too; only a real move or resize counts.
        cx.observe_window_bounds(window, move |this, window, cx| {
            let now = window.bounds();
            if now != opened_at {
                log::info!("menu closes: its window moved from {opened_at:?} to {now:?}");
                close(this, window, cx);
            }
        }),
    ]
}

/// A popup's root view: its panel, with room around it for the shadow.
pub struct PopupView {
    state: Rc<PopupState>,
    content: Content,
    dismiss: Dismiss,
    /// The window the popup belongs to, which takes the presses beside the panel.
    main: AnyWindowHandle,
    /// The window whose views the content reads, drawn again after this popup draws.
    owner: Option<AnyWindowHandle>,
}

impl Render for PopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI takes the last window that drew a view for the window it lives in: events it emits
        // are handled there, and closing that window leaves it with none. Drawing the owner's
        // window again after this one keeps that window the views' own.
        if let Some(owner) = self.owner {
            App::defer(cx, move |cx| {
                let _ = owner.update(cx, |_, window, _| window.refresh());
            });
        }
        // Wayland: where the compositor put it, before the content asks which way it opened.
        #[cfg(target_os = "linux")]
        if let Some(wayland) = &self.state.wayland {
            wayland.learn(&self.state, window, cx);
        }
        let Some(content) = (self.content)(self.state.max_height(), window, cx) else {
            window.remove_window();
            return div().into_any_element();
        };
        let measured = Rc::clone(&self.state);
        // A press on the shadow around the panel is outside the menu, on what is below it: the
        // menu closes and the window the popup belongs to takes the press and its release, so a
        // right press there opens the menu of what is under it, as beside File Explorer's menus
        // (#600). The system lets such presses through the popup (`os_popup::set_hit_area`);
        // these are for the ones that still come here.
        let main = self.main;
        let state = Rc::clone(&self.state);
        let dismiss = Rc::clone(&self.dismiss);
        let down = move |e: &MouseDownEvent, _: &mut Window, cx: &mut App| {
            if state.on_panel(e.position) {
                return;
            }
            // A press on a menu's own row that lands here closes the whole menu (#2266): the log
            // says where the press was and where the panel is, in the popup's pixels.
            log::info!(
                "popup press beside its panel: at {:?}, panel {:?}, frame {:?}, scale {}, work {:?}",
                e.position,
                state.panel.get(),
                state.frame.get(),
                state.monitor.get().scale,
                state.monitor.get().work,
            );
            let at = state.in_window(e.position, main, cx);
            dismiss(cx);
            let Some(at) = at else {
                return;
            };
            state.passing.set(Some(e.button));
            let mut event = e.clone();
            event.position = at;
            pass_to(main, PlatformInput::MouseDown(event), cx);
        };
        let state = Rc::clone(&self.state);
        let up = move |e: &MouseUpEvent, _: &mut Window, cx: &mut App| {
            if state.passing.get() != Some(e.button) {
                return;
            }
            state.passing.set(None);
            if let Some(at) = state.in_window(e.position, main, cx) {
                let mut event = e.clone();
                event.position = at;
                pass_to(main, PlatformInput::MouseUp(event), cx);
            }
        };
        div()
            .id("popup")
            .size_full()
            // What the main window's root gives everything in it.
            .text_color(crate::theme::text())
            .ui_font()
            .text_size(crate::theme::fs_14())
            .on_any_mouse_down(down)
            .capture_any_mouse_up(up)
            .child(
                div()
                    .absolute()
                    .left(px(SHADOW_X))
                    .top(px(SHADOW_TOP))
                    // Where the panel was laid out; the window is fitted to it. (A canvas
                    // stretched over it measured twice its height.)
                    .on_children_prepainted(move |bounds, window, cx| {
                        if let Some(panel) = bounds.first() {
                            measured.drawn(*panel, window, cx);
                        }
                    })
                    .child(content),
            )
            .into_any_element()
    }
}

/// `position` in `window` (logical pixels) on the screen, in physical pixels.
pub fn to_screen(window: &Window, position: Point<Pixels>) -> (i32, i32) {
    screen_point(content_origin(window), position, window.scale_factor())
}

/// `position` (logical pixels of a window drawn at `scale`) on the screen, for a window whose
/// content starts at `origin` (physical screen pixels). Only the offset in the window is scaled:
/// the origin is already in screen pixels, which mean the same on every monitor.
fn screen_point(origin: (i32, i32), position: Point<Pixels>, scale: f32) -> (i32, i32) {
    (
        origin.0 + phys(f32::from(position.x), scale),
        origin.1 + phys(f32::from(position.y), scale),
    )
}

/// [`screen_point`] back: `screen` (physical pixels) in the window whose content starts at
/// `origin`, in its logical pixels.
fn window_point(origin: (i32, i32), screen: (f32, f32), scale: f32) -> Point<Pixels> {
    point(
        px((screen.0 - origin.0 as f32) / scale),
        px((screen.1 - origin.1 as f32) / scale),
    )
}

/// Where `window`'s content starts on the screen, in physical pixels; every conversion between a
/// window's pixels and the screen's goes through it. Asked of the system where it can tell: GPUI's
/// copy (`Window::bounds`) is kept from the window's last move message, divided by the scale the
/// window had then. When the scale changes after that message (a window moved to a monitor with
/// another scale; a maximized one is fitted to the new monitor without a move message when it is
/// already in place), or a move comes without one, turning it back into screen pixels with the
/// scale the window has now names a point elsewhere, and a menu opened on another monitor (#2180).
fn content_origin(window: &Window) -> (i32, i32) {
    system_origin(window).unwrap_or_else(|| kept_origin(window))
}

/// GPUI's copy of where `window`'s content starts, in physical pixels.
fn kept_origin(window: &Window) -> (i32, i32) {
    let origin = window.bounds().origin;
    let scale = window.scale_factor();
    (
        phys(f32::from(origin.x), scale),
        phys(f32::from(origin.y), scale),
    )
}

/// Where the system has `window`'s content on the screen (physical pixels); `None` where it isn't
/// asked (tests, and Linux, whose popups are placed as before).
#[cfg(all(
    any(windows, target_family = "wasm"),
    not(any(test, feature = "test-support"))
))]
fn system_origin(window: &Window) -> Option<(i32, i32)> {
    hwnd_of(window).and_then(crate::os_popup::client_origin)
}

#[cfg(not(all(
    any(windows, target_family = "wasm"),
    not(any(test, feature = "test-support"))
)))]
const fn system_origin(_: &Window) -> Option<(i32, i32)> {
    None
}

/// `bounds` in `window` (logical pixels) on the screen, in physical pixels.
pub fn rect_to_screen(window: &Window, bounds: Bounds<Pixels>) -> ScreenRect {
    let (left, top) = to_screen(window, bounds.origin);
    let (right, bottom) = to_screen(window, bounds.bottom_right());
    ScreenRect {
        left,
        top,
        right,
        bottom,
    }
}

/// Lets the mouse through popup `window` (a menu fading out): presses reach Arke's window below.
pub fn pass_mouse_through(window: &Window) {
    if let Some(hwnd) = hwnd_of(window) {
        crate::os_popup::pass_mouse_through(hwnd);
    }
    #[cfg(target_os = "linux")]
    if wayland::is_wayland(window) {
        wayland::pass_mouse_through(window);
    }
}

/// Like `cx.listener`, but `f` runs in window `main`, the one the popup belongs to, not in the
/// popup the event arrived in: commands focus, open dialogs and place things there. Does nothing
/// without a `main` window.
pub fn listener_in<T: 'static, E: ?Sized + 'static>(
    main: Option<AnyWindowHandle>,
    cx: &Context<T>,
    f: impl Fn(&mut T, &E, &mut Window, &mut Context<T>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let this = cx.weak_entity();
    move |event, _, cx| {
        let Some(main) = main else {
            return;
        };
        let _ = main.update(cx, |_, window, cx| {
            this.update(cx, |this, cx| f(this, event, window, cx))
        });
    }
}

fn hwnd_of(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        RawWindowHandle::Xcb(handle) => isize::try_from(handle.window.get()).ok(),
        RawWindowHandle::Xlib(handle) => isize::try_from(handle.window).ok(),
        #[cfg(target_family = "wasm")]
        RawWindowHandle::WebCanvas(handle) => Some(crate::os_popup::popup_of(handle)),
        _ => None,
    }
}

/// Whose window is in front, as seen from the window a menu belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InFront {
    /// That window itself.
    This,
    /// One that belongs to it, as the windows of context menu extensions do.
    Belongs,
    /// Any other, or none.
    Other,
}

#[cfg(not(any(test, feature = "test-support")))]
fn whose_in_front(window: &Window) -> InFront {
    hwnd_of(window).map_or(InFront::Other, crate::os_popup::whose_in_front)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_IN_FRONT: Cell<InFront> = const { Cell::new(InFront::Other) };
}

/// Tests: whose window is in front (another program's unless set).
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_in_front(front: InFront) {
    TEST_IN_FRONT.set(front);
}

#[cfg(any(test, feature = "test-support"))]
fn whose_in_front(_: &Window) -> InFront {
    TEST_IN_FRONT.get()
}

#[cfg(not(any(test, feature = "test-support")))]
fn monitors() -> Vec<Monitor> {
    crate::os_popup::monitors()
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_MONITORS: RefCell<Vec<Monitor>> = RefCell::new(vec![Monitor {
        bounds: ScreenRect::new(0, 0, 1920, 1080),
        work: ScreenRect::new(0, 0, 1920, 1040),
        scale: 1.,
    }]);
}

/// Tests: the monitors popups are placed on (one 1920x1080 monitor unless set).
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_monitors(monitors: Vec<Monitor>) {
    TEST_MONITORS.with_borrow_mut(|m| *m = monitors);
}

#[cfg(any(test, feature = "test-support"))]
fn monitors() -> Vec<Monitor> {
    TEST_MONITORS.with_borrow(Clone::clone)
}

/// Tests: the popup windows open now, oldest first.
#[cfg(any(test, feature = "test-support"))]
pub fn open_popups(cx: &App) -> Vec<gpui::WindowHandle<PopupView>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<PopupView>())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        Monitor, ScreenRect, monitor_at, place_above, place_at, place_below, place_beside,
    };

    const WORK: ScreenRect = ScreenRect::new(0, 0, 1920, 1040);

    #[test]
    fn a_menu_opens_at_the_pointer_and_flips_only_where_it_does_not_fit() {
        // Room everywhere: top-left corner at the pointer.
        assert_eq!(
            place_at((500, 300), (240, 400), WORK),
            ScreenRect::new(500, 300, 240, 400)
        );
        // Near the right edge: flipped left only.
        assert_eq!(
            place_at((1800, 300), (240, 400), WORK),
            ScreenRect::new(1560, 300, 240, 400)
        );
        // Near the bottom right corner: flipped up and left.
        assert_eq!(
            place_at((1800, 900), (240, 400), WORK),
            ScreenRect::new(1560, 500, 240, 400)
        );
        // Fits neither below nor above: kept inside the work area, bottom edge on its bottom.
        assert_eq!(
            place_at((500, 500), (240, 800), WORK),
            ScreenRect::new(500, 240, 240, 800)
        );
        // Taller than the work area: starts at its top (the level scrolls).
        assert_eq!(place_at((500, 500), (240, 1200), WORK).top, 0);
    }

    /// A menu tells whether it opened up from the point (#671): not when it hangs below it, yes
    /// when it flipped up, and, too tall for either, by which side of the point most of it is on.
    #[test]
    fn a_menu_opened_up_only_when_most_of_it_is_above_the_point() {
        let at = |x: i32, y: i32, size: (i32, i32)| {
            super::opens_up(&super::Anchor::At(x, y), place_at((x, y), size, WORK))
        };
        assert!(!at(500, 300, (240, 400)), "below the pointer");
        assert!(at(500, 900, (240, 400)), "flipped up near the bottom");
        assert!(
            at(500, 900, (240, 960)),
            "kept inside, mostly above the pointer"
        );
        assert!(
            !at(500, 100, (240, 1000)),
            "kept inside, mostly below the pointer"
        );
        let control = ScreenRect::new(300, 900, 120, 32);
        let above = place_below(control, (200, 300), WORK, false, 4);
        assert!(super::opens_up(
            &super::Anchor::Below {
                control,
                align_right: false
            },
            above
        ));
    }

    /// A list over a control at the bottom of a window hangs above it, and goes below only where
    /// that is the side with room.
    #[test]
    fn a_list_over_a_control_opens_up() {
        let control = ScreenRect::new(300, 600, 120, 32);
        let over = place_above(control, (200, 300), WORK, 4);
        assert_eq!(over, ScreenRect::new(300, 296, 200, 300));
        assert!(super::opens_up(&super::Anchor::Above { control }, over));
        // At the top of the screen: under it.
        let high = ScreenRect::new(300, 100, 120, 32);
        assert_eq!(
            place_above(high, (200, 300), WORK, 4),
            ScreenRect::new(300, 136, 200, 300)
        );
        // Near the right edge: kept on the screen.
        let right = ScreenRect::new(1880, 600, 32, 32);
        assert_eq!(place_above(right, (200, 300), WORK, 4).right, WORK.right);
    }

    #[test]
    fn a_submenu_that_does_not_fit_opens_left_of_its_own_level() {
        // Level 0 at 1200..1440, level 1 opened right of it at 1438..1678.
        let level1 = ScreenRect::new(1438, 300, 240, 400);
        assert_eq!(
            place_beside(
                ScreenRect::new(1200, 280, 240, 500),
                300,
                (240, 400),
                WORK,
                false,
                2
            ),
            (level1, false)
        );
        // Level 2 doesn't fit right of level 1: left of level 1, covering level 0 like Windows,
        // not past all levels.
        let (level2, left) = place_beside(level1, 340, (300, 300), WORK, false, 2);
        assert!(left);
        assert_eq!(level2, ScreenRect::new(1140, 340, 300, 300));
        assert_eq!(level2.right, level1.left + 2, "flush with its own level");
        // Level 3 keeps going left.
        let (level3, left) = place_beside(level2, 360, (240, 200), WORK, true, 2);
        assert!(left);
        assert_eq!(level3.right, level2.left + 2);
    }

    #[test]
    fn a_submenu_going_left_turns_right_at_the_left_edge() {
        let parent = ScreenRect::new(100, 300, 240, 400);
        let (rect, left) = place_beside(parent, 320, (240, 300), WORK, true, 2);
        assert!(!left, "no room on the left");
        assert_eq!(rect.left, parent.right - 2);
    }

    #[test]
    fn a_submenu_with_no_room_on_either_side_covers_its_parent() {
        let work = ScreenRect::new(0, 0, 600, 1040);
        let parent = ScreenRect::new(150, 100, 300, 400);
        let (rect, _) = place_beside(parent, 120, (400, 200), work, false, 2);
        assert!(
            rect.left >= work.left && rect.right <= work.right,
            "{rect:?}"
        );
    }

    /// A flyout's submenu, drawn in the window: to the right where it fits, else to the left, and
    /// shifted up to stay in the window.
    #[test]
    fn a_submenu_in_the_window_takes_the_side_with_room() {
        use gpui::{Bounds, point, px, size};
        let room = Bounds::new(point(px(8.), px(8.)), size(px(1184.), px(784.)));
        let flyout = Bounds::new(point(px(600.), px(100.)), size(px(260.), px(500.)));
        let (at, left) = super::place_in_window(flyout, px(400.), size(px(200.), px(300.)), room);
        assert!(!left);
        assert_eq!(at, point(px(858.), px(400.)), "overlapping it by 2 px");
        let flyout = Bounds::new(point(px(1000.), px(100.)), size(px(260.), px(500.)));
        let (at, left) = super::place_in_window(flyout, px(600.), size(px(200.), px(300.)), room);
        assert!(left);
        assert_eq!(
            at,
            point(px(802.), px(492.)),
            "left of it, its bottom on the room's"
        );
    }

    #[test]
    fn a_submenu_near_the_bottom_shifts_up() {
        let parent = ScreenRect::new(400, 600, 240, 400);
        let (rect, _) = place_beside(parent, 900, (240, 300), WORK, false, 2);
        assert_eq!(rect.bottom, WORK.bottom);
    }

    #[test]
    fn a_dropdown_opens_below_its_control_or_above_near_the_bottom() {
        let control = ScreenRect::new(300, 100, 120, 32);
        assert_eq!(
            place_below(control, (200, 300), WORK, false, 4),
            ScreenRect::new(300, 136, 200, 300)
        );
        assert_eq!(
            place_below(control, (200, 300), WORK, true, 4),
            ScreenRect::new(220, 136, 200, 300)
        );
        let low = ScreenRect::new(300, 900, 120, 32);
        assert_eq!(
            place_below(low, (200, 300), WORK, false, 4),
            ScreenRect::new(300, 596, 200, 300)
        );
    }

    /// Two monitors side by side: a 100% one on the left, a 150% one on the right whose taskbar
    /// takes 72 physical pixels at the bottom.
    fn two_monitors() -> Vec<Monitor> {
        vec![
            Monitor {
                bounds: ScreenRect::new(0, 0, 1920, 1080),
                work: ScreenRect::new(0, 0, 1920, 1040),
                scale: 1.,
            },
            Monitor {
                bounds: ScreenRect::new(1920, 0, 2880, 1620),
                work: ScreenRect::new(1920, 0, 2880, 1548),
                scale: 1.5,
            },
        ]
    }

    #[test]
    fn menus_stay_on_the_monitor_they_open_on() {
        let monitors = two_monitors();
        // Near the right edge of the left monitor: flipped left there, not spilled onto the right
        // one.
        let left = monitor_at(&monitors, 1850, 500);
        assert_eq!(left.scale, 1.);
        assert_eq!(place_at((1850, 500), (240, 400), left.work).right, 1850);
        // On the right monitor at 150%: a 240x400 logical menu is 360x600 physical, and near its
        // bottom it flips up above its taskbar.
        let right = monitor_at(&monitors, 4700, 1400);
        assert_eq!(right.scale, 1.5);
        let size = ((240. * right.scale) as i32, (400. * right.scale) as i32);
        let rect = place_at((4700, 1400), size, right.work);
        assert_eq!(rect, ScreenRect::new(4340, 800, 360, 600));
        assert!(rect.bottom <= 1548);
        // A submenu near the right monitor's right edge opens left of its own level.
        let level = ScreenRect::new(4400, 300, 360, 600);
        let (sub, left) = place_beside(level, 330, size, right.work, false, 3);
        assert!(left);
        assert_eq!(sub.right, level.left + 3);
        // Off every monitor (a monitor just unplugged): the nearest one.
        assert_eq!(monitor_at(&monitors, 9000, 100).scale, 1.5);
    }

    fn monitor(bounds: ScreenRect, taskbar: i32, scale: f32) -> Monitor {
        Monitor {
            bounds,
            work: ScreenRect {
                bottom: bounds.bottom - taskbar,
                ..bounds
            },
            scale,
        }
    }

    /// A 2560x1440 main monitor at 100% and a second one beside it (#2180's setup and more): to
    /// the right, to the left at negative coordinates and lower down, above, and to the left at
    /// 150%. Returns the second one with the whole list.
    fn layouts() -> Vec<(&'static str, Monitor, Vec<Monitor>)> {
        let main = monitor(ScreenRect::new(0, 0, 2560, 1440), 48, 1.);
        [
            (
                "right",
                monitor(ScreenRect::new(2560, 0, 1920, 1080), 48, 1.),
            ),
            (
                "left, lower",
                monitor(ScreenRect::new(-1920, 360, 1920, 1080), 48, 1.),
            ),
            (
                "above",
                monitor(ScreenRect::new(320, -1080, 1920, 1080), 0, 1.),
            ),
            (
                "left at 150%",
                monitor(ScreenRect::new(-2880, -200, 2880, 1620), 72, 1.5),
            ),
        ]
        .into_iter()
        .map(|(name, second)| (name, second, vec![main, second]))
        .collect()
    }

    fn overlaps(a: ScreenRect, b: ScreenRect) -> bool {
        a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
    }

    /// A menu opened at a point near any edge of either monitor, in any layout, opens on the
    /// monitor under the point, inside its work area, touching no other monitor (#2180). Near the
    /// right or bottom edge it turns back at the point rather than crossing onto the neighbor.
    #[test]
    fn a_menu_at_any_edge_of_either_monitor_stays_on_that_monitor() {
        use gpui::{px, size};
        let menu = size(px(240.), px(400.));
        for (name, _, monitors) in layouts() {
            for on in &monitors {
                let w = on.work;
                let (mid_x, mid_y) = (
                    i32::midpoint(w.left, w.right),
                    i32::midpoint(w.top, w.bottom),
                );
                let points = [
                    ("left edge", w.left, mid_y),
                    ("right edge", w.right - 1, mid_y),
                    ("top edge", mid_x, w.top),
                    ("bottom edge", mid_x, w.bottom - 1),
                    ("top left", w.left, w.top),
                    ("bottom right", w.right - 1, w.bottom - 1),
                ];
                for (edge, x, y) in points {
                    let found = monitor_at(&monitors, x, y);
                    assert_eq!(found, *on, "{name}, {edge}: the monitor under the point");
                    let rect = place_at((x, y), super::phys_size(menu, found.scale), found.work);
                    assert!(
                        rect.left >= w.left
                            && rect.right <= w.right
                            && rect.top >= w.top
                            && rect.bottom <= w.bottom,
                        "{name}, {edge}: {rect:?} inside {w:?}"
                    );
                    for other in monitors.iter().filter(|m| *m != on) {
                        assert!(
                            !overlaps(rect, other.bounds),
                            "{name}, {edge}: {rect:?} reaches {other:?}"
                        );
                    }
                    if edge == "right edge" {
                        assert_eq!(rect.right, x, "{name}: turned back at the point");
                    }
                    if edge == "bottom edge" {
                        assert_eq!(rect.bottom, y, "{name}: opened up from the point");
                    }
                }
            }
        }
    }

    /// Submenus and dropdowns near the edge two monitors share stay on the monitor their parent
    /// or control is on.
    #[test]
    fn submenus_and_dropdowns_at_a_shared_edge_stay_on_their_monitor() {
        use gpui::{px, size};
        for (name, second, monitors) in layouts() {
            let w = second.work;
            let sub = super::phys_size(size(px(240.), px(300.)), second.scale);
            // A level against the second monitor's right edge, then one against its left.
            let level = ScreenRect::new(w.right - sub.0, w.top + 10, sub.0, sub.1);
            let (rect, _) = place_beside(level, level.top, sub, w, false, 3);
            assert!(
                rect.left >= w.left && rect.right <= w.right,
                "{name}: {rect:?}"
            );
            let level = ScreenRect::new(w.left, w.top + 10, sub.0, sub.1);
            let (rect, _) = place_beside(level, level.top, sub, w, true, 3);
            assert!(
                rect.left >= w.left && rect.right <= w.right,
                "{name}: {rect:?}"
            );
            // A control in the bottom right corner of the second monitor, its list above it.
            let control = ScreenRect::new(w.right - 40, w.bottom - 30, 40, 30);
            let found = monitor_at(&monitors, control.right - 1, control.top + 15);
            assert_eq!(found, second, "{name}");
            let rect = place_below(control, sub, found.work, true, 4);
            assert!(
                rect.left >= w.left
                    && rect.right <= w.right
                    && rect.top >= w.top
                    && rect.bottom <= w.bottom,
                "{name}: {rect:?}"
            );
        }
    }

    /// A point in a window to the screen and back: only the offset in the window is scaled, the
    /// window's origin (physical, negative on a monitor left of the main one) is taken as is.
    #[test]
    fn window_points_convert_to_the_screen_and_back() {
        use gpui::{point, px};
        let at = super::screen_point((-2870, -150), point(px(100.), px(50.)), 1.5);
        assert_eq!(at, (-2720, -75));
        assert_eq!(
            super::window_point((-2870, -150), (at.0 as f32, at.1 as f32), 1.5),
            point(px(100.), px(50.))
        );
    }

    /// #2180: a window moved from a 150% main monitor onto a 100% one on its right. GPUI's copy of
    /// its origin, from a move message read at the old scale, turned back at the new scale names a
    /// point on the main monitor, where the menu then opened; the origin the system has names the
    /// monitor the window is on.
    #[test]
    fn a_menu_follows_the_window_origin_the_system_has() {
        use gpui::{point, px};
        let main = monitor(ScreenRect::new(0, 0, 3840, 2160), 72, 1.5);
        let right = monitor(ScreenRect::new(3840, 0, 1920, 1080), 48, 1.);
        let monitors = [main, right];
        let click = point(px(300.), px(400.));
        // The window's content starts at the right monitor's corner; GPUI kept 3840 / 1.5.
        let system = (3840, 0);
        let kept = (super::phys(3840. / 1.5, 1.), 0);
        let (x, y) = super::screen_point(system, click, 1.);
        assert_eq!(monitor_at(&monitors, x, y), right);
        let (x, y) = super::screen_point(kept, click, 1.);
        assert_eq!(monitor_at(&monitors, x, y), main, "how it went wrong");
    }
}
