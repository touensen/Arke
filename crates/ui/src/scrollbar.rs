// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! List scrollbar: a thin line that widens and shows its track when the cursor approaches (or while
//! dragging), then shrinks back, like Files and Windows 11. Drag the thumb or click the track to
//! page.
//!
//! GPUI's `uniform_list` has no scrollbar, so a `canvas` is overlaid on the right (and along the
//! bottom for Details columns wider than the pane). It reads the
//! scroll position at paint time (so wheel scrolling moves it without rebuilding the view) and
//! registers mouse events during paint, the usual approach for custom GPUI elements. Not drawn when
//! content fits one page.
//!
//! Over its track the pointer is the arrow, whatever the list or text under it asks for (#2693).
//!
//! With the window maximized, a vertical bar beside the window's right edge takes the pointer up
//! to the screen's edge (#1141).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use arke_core::tags::TagColor;
use gpui::{
    Along as _, Axis, Bounds, CursorStyle, DispatchPhase, Div, Hitbox, HitboxBehavior, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, ScrollEvent, ScrollHandle, Stateful, Styled, canvas,
    div, point, px,
};

use crate::theme;

/// Hover-sensitive width (the thumb is drawn at its right edge)
fn track_w() -> gpui::Pixels {
    crate::theme::scaled_px(12.)
}
/// Thumb width: thin and widened
const THUMB_THIN: f32 = 2.;
const THUMB_WIDE: f32 = 6.;
/// Shortest thumb, along the track.
fn thumb_min_h() -> gpui::Pixels {
    crate::theme::scaled_px(24.)
}
/// Grow and shrink duration (seconds)
const GROW_SECS: f32 = crate::motion::FAST.as_secs_f32();
/// How near the window's right edge a vertical scrollbar has to end for its track to reach the
/// edge when the window is maximized ([`reach_edge`]): the paper's margin, with room to spare.
fn edge_slack() -> gpui::Pixels {
    crate::theme::scaled_px(16.)
}

/// Windows shows scrollbars all the time ("Always show scrollbars", and always on Windows 10):
/// the resting thumb is then drawn as wide as the hovered one.
static ALWAYS_SHOWN: AtomicBool = AtomicBool::new(false);

/// Records the Windows scrollbar setting (see [`always_shown`]), which the app reads at startup and
/// whenever a window is activated, like the animation setting.
pub fn set_system_setting(always_shown: bool) {
    ALWAYS_SHOWN.store(always_shown, Ordering::Relaxed);
}

/// Whether the setting makes scrollbars permanent: Windows 10 (build under 22000) has no dynamic
/// scrollbars; Windows 11 hides them unless `DynamicScrollbars` (HKCU\Control
/// Panel\Accessibility) is 0. An unreadable value means the default, dynamic.
pub const fn always_shown(build: Option<u32>, dynamic_scrollbars: Option<u32>) -> bool {
    matches!(build, Some(b) if b < 22000) || matches!(dynamic_scrollbars, Some(0))
}

/// How wide the thumb rests at the next step: 1 is fully widened, 0 the thin line.
const fn target_grow(active: bool, always_shown: bool) -> f32 {
    if active || always_shown { 1. } else { 0. }
}

/// Scrollbar state across frames, kept in the view that owns the list.
#[derive(Default)]
pub struct ScrollbarState {
    /// While dragging: cursor offset from the thumb top at press
    drag: Cell<Option<Pixels>>,
    /// Current width: 0 thin, 1 fully widened
    grow: Cell<f32>,
    /// Last paint time (to advance the animation)
    painted: Cell<Option<Instant>>,
}

impl ScrollbarState {
    /// Step toward wide or thin; returns the current width (0-1) and whether to keep painting.
    fn step(&self, wide: bool) -> (f32, bool) {
        let target = target_grow(wide, ALWAYS_SHOWN.load(Ordering::Relaxed));
        let now = Instant::now();
        let elapsed = self
            .painted
            .replace(Some(now))
            .map_or(0., |last| now.duration_since(last).as_secs_f32());
        let current = self.grow.get();
        let next = if !crate::motion::enabled() {
            target
        } else if current < target {
            (current + elapsed / GROW_SECS).min(target)
        } else {
            (current - elapsed / GROW_SECS).max(target)
        };
        self.grow.set(next);
        let moving = (next - target).abs() > f32::EPSILON;
        if !moving {
            // Settled: don't count the idle gap next time it moves.
            self.painted.set(None);
        }
        (next, moving)
    }
}

/// A scrollbar's state, shared between its owner and the element that draws it.
pub type ScrollbarDrag = Rc<ScrollbarState>;

/// Whether a view `viewport` long that scrolls by `max` at most needs a scrollbar. By less than
/// half a pixel it doesn't scroll at all: that is what adding up scaled widths leaves over
/// (with the interface at 90 %, a list that fits kept its bar) (#2210).
fn scrolls(max: Pixels, viewport: Pixels) -> bool {
    max >= px(0.5) && viewport > px(0.)
}

/// Thumb start and length along `axis` in the track, and the scroll range; `None` when no
/// scrolling is needed.
fn thumb(
    track: Bounds<Pixels>,
    handle: &ScrollHandle,
    axis: Axis,
) -> Option<(Pixels, Pixels, Pixels)> {
    let max = handle.max_offset().along(axis);
    let viewport = handle.bounds().size.along(axis);
    if !scrolls(max, viewport) {
        return None;
    }
    let room = track.size.along(axis);
    let length = (room * (viewport / (viewport + max)))
        .max(thumb_min_h())
        .min(room);
    let progress = (-handle.offset().along(axis) / max).clamp(0., 1.);
    let start = track.origin.along(axis) + (room - length) * progress;
    Some((start, length, max))
}

/// Scroll offset that puts the thumb's start at `start` (window coordinates).
fn scroll_to(
    track: Bounds<Pixels>,
    handle: &ScrollHandle,
    axis: Axis,
    (length, max): (Pixels, Pixels),
    start: Pixels,
) {
    let room = track.size.along(axis) - length;
    let progress = if room > px(0.) {
        ((start - track.origin.along(axis)) / room).clamp(0., 1.)
    } else {
        0.
    };
    let offset = handle.offset();
    handle.set_offset(offset.apply_along(axis, |_| -(max * progress)));
}

/// Scrollbar overlaid on the right of a list. Place it in a `relative()` container after the list;
/// its edge can be moved (`right`) to sit in a gutter beside the rows.
pub fn scrollbar(handle: ScrollHandle, drag: ScrollbarDrag) -> gpui::Canvas<Hitbox> {
    bar(handle, drag, Axis::Vertical)
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(track_w())
}

/// Marks beside [`scrollbar`], for items of the list worth finding: how far down it each is, as a
/// part of the whole from top to bottom, and the color of the tag it is marked for. Place it after
/// the scrollbar, in the same container. Nothing while the list doesn't scroll.
pub fn marks(handle: ScrollHandle, places: Rc<Vec<(f32, TagColor)>>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |track: Bounds<Pixels>, (), window, _| {
            if thumb(track, &handle, Axis::Vertical).is_none() {
                return;
            }
            let size = gpui::size(theme::s_4(), theme::s_2());
            let room = track.size.height - size.height;
            let mut last = None;
            for (down, color) in places.iter() {
                let y = track.origin.y + room * down.clamp(0., 1.);
                // Of those on the same pixels one is seen.
                if last.is_some_and(|last: Pixels| (y - last).abs() < px(1.)) {
                    continue;
                }
                last = Some(y);
                let mark = Bounds::new(point(track.origin.x, y), size);
                window.paint_quad(
                    gpui::fill(mark, theme::tag(*color)).corner_radii(size.height / 2.),
                );
            }
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .right_0()
    .w(track_w())
}

/// Sideways scrollbar along the bottom of a list whose rows are wider than it (Details columns),
/// stopping short of the vertical scrollbar's corner. Place it in a `relative()` container after
/// the list.
pub fn hscrollbar(handle: ScrollHandle, drag: ScrollbarDrag) -> impl IntoElement {
    bar(handle, drag, Axis::Horizontal)
        .absolute()
        .left_0()
        .right(track_w())
        .bottom_0()
        .h(track_w())
}

/// A scroll area inside a scrolling page (the report text in Settings), with its scrollbar.
///
/// GPUI hands a wheel event to every scroll area under the pointer, so the page would move along
/// with the inner area. Here the wheel stops at the inner area while it still moves, and reaches the
/// page only once the inner area is at its end, like a browser. `inner` must track `handle`.
pub fn nested(inner: Stateful<Div>, handle: &ScrollHandle, drag: ScrollbarDrag) -> Div {
    // The inner offset before this event, recorded in the capture phase, which runs before any
    // scroll area applies the event.
    let before = Rc::new(Cell::new(px(0.)));
    let clamped = |h: &ScrollHandle| h.offset().y.clamp(-h.max_offset().y, px(0.));
    let (h, b) = (handle.clone(), Rc::clone(&before));
    let record = canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let (h, b) = (h.clone(), Rc::clone(&b));
            window.on_mouse_event(move |_: &ScrollEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    b.set(clamped(&h));
                }
            });
        },
    )
    // No hitbox, so it doesn't take the pointer from the text.
    .absolute()
    .size_full();
    let h = handle.clone();
    // Runs after the area has applied the event: a div adds this listener before its own scroll
    // handler, and GPUI runs bubble listeners last-added first.
    let inner = inner.on_scroll(move |e: &ScrollEvent, _, cx| {
        // Sideways swipes stay with the window (back and forward).
        if e.delta.pixel_delta(px(1.)).y != px(0.) && clamped(&h) != before.get() {
            cx.stop_propagation();
        }
    });
    div()
        .relative()
        .child(inner)
        .child(record)
        .child(scrollbar(handle.clone(), drag))
}

/// The thumb as drawn `width` thick, its hit area across the track, and the rail behind it, for a
/// thumb at `start` and `length` long along `axis`.
fn parts(
    axis: Axis,
    track: Bounds<Pixels>,
    (start, length): (Pixels, Pixels),
    width: Pixels,
) -> (Bounds<Pixels>, Bounds<Pixels>, Bounds<Pixels>) {
    match axis {
        Axis::Vertical => {
            let right = track.origin.x + track.size.width - px(2.);
            (
                Bounds::new(point(right - width, start), gpui::size(width, length)),
                Bounds::new(
                    point(track.origin.x, start),
                    gpui::size(track.size.width, length),
                ),
                Bounds::new(
                    point(right - px(THUMB_WIDE) - px(2.), track.origin.y),
                    gpui::size(
                        px(THUMB_WIDE) + crate::theme::scaled_px(4.),
                        track.size.height,
                    ),
                ),
            )
        }
        Axis::Horizontal => {
            let bottom = track.origin.y + track.size.height - px(2.);
            (
                Bounds::new(point(start, bottom - width), gpui::size(length, width)),
                Bounds::new(
                    point(start, track.origin.y),
                    gpui::size(length, track.size.height),
                ),
                Bounds::new(
                    point(track.origin.x, bottom - px(THUMB_WIDE) - px(2.)),
                    gpui::size(
                        track.size.width,
                        px(THUMB_WIDE) + crate::theme::scaled_px(4.),
                    ),
                ),
            )
        }
    }
}

/// How far right of a vertical scrollbar's `track` the pointer still takes it: with the window
/// `maximized` and the track ending within [`edge_slack`] of the window's right edge
/// (`window_w`), up to that edge, which is the screen's. The pointer flung against the screen's
/// edge then grabs the thumb (Fitts's law, #1141), as the tabs reach its top edge (#1095).
/// Nothing for a sideways bar, a restored window, or a bar with something beside it (the preview
/// pane).
fn reach_edge(track: Bounds<Pixels>, axis: Axis, maximized: bool, window_w: Pixels) -> Pixels {
    let gap = window_w - (track.origin.x + track.size.width);
    if matches!(axis, Axis::Vertical) && maximized && gap > px(0.) && gap <= edge_slack() {
        gap
    } else {
        px(0.)
    }
}

/// `bounds` widened by `reach` to the right.
fn widened(bounds: Bounds<Pixels>, reach: Pixels) -> Bounds<Pixels> {
    Bounds::new(
        bounds.origin,
        gpui::size(bounds.size.width + reach, bounds.size.height),
    )
}

fn bar(handle: ScrollHandle, drag: ScrollbarDrag, axis: Axis) -> gpui::Canvas<Hitbox> {
    canvas(
        // Where the pointer takes the bar: the track, and maximized up to the screen's edge.
        move |track, window, _| {
            let reach = reach_edge(
                track,
                axis,
                window.is_maximized(),
                window.viewport_size().width,
            );
            window.insert_hitbox(widened(track, reach), HitboxBehavior::Normal)
        },
        move |track, hitbox: Hitbox, window, _| {
            let Some((start, length, max)) = thumb(track, &handle, axis) else {
                drag.drag.set(None);
                return;
            };
            let hot = hitbox.bounds;
            let reach = hot.size.width - track.size.width;
            let mouse = window.mouse_position();
            let dragging = drag.drag.get().is_some();
            let active = dragging || hot.contains(&mouse);
            // The bar is over what it scrolls, whose cursor (a text's I-beam) isn't for it; a
            // drag of the thumb keeps the arrow wherever the pointer goes.
            window.set_cursor_style(CursorStyle::Arrow, &hitbox);
            if dragging {
                window.set_window_cursor_style(CursorStyle::Arrow);
            }
            let (grow, moving) = drag.step(active);
            if moving {
                window.request_animation_frame();
            }
            // Thumb hugs the outer edge (right, or bottom when sideways) and grows from a thin
            // line; the hit area is always the full track.
            let width = px(THUMB_THIN + (THUMB_WIDE - THUMB_THIN) * grow);
            let (thumb_bounds, hit_bounds, rail) = parts(axis, track, (start, length), width);
            let hit_bounds = widened(hit_bounds, reach);
            if grow > 0. {
                let rail_color: Hsla = theme::blend(theme::clear(), theme::wash(), grow).into();
                let thickness = rail.size.along(axis.invert());
                window.paint_quad(gpui::fill(rail, rail_color).corner_radii(thickness / 2.));
            }
            let color: Hsla = theme::blend(theme::line_strong(), theme::text_subtle(), grow).into();
            window.paint_quad(gpui::fill(thumb_bounds, color).corner_radii(width / 2.));

            // Press on the thumb starts a drag; on the track pages toward the cursor.
            let (h, d) = (handle.clone(), Rc::clone(&drag));
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !hot.contains(&e.position)
                {
                    return;
                }
                cx.stop_propagation();
                let at = e.position.along(axis);
                if hit_bounds.contains(&e.position) {
                    d.drag.set(Some(at - start));
                } else {
                    let page = h.bounds().size.along(axis);
                    let offset = h.offset();
                    let dir = if at < start { 1. } else { -1. };
                    let to = (offset.along(axis) + page * dir).clamp(-max, px(0.));
                    h.set_offset(offset.apply_along(axis, |_| to));
                }
                window.refresh();
            });
            let (h, d) = (handle.clone(), Rc::clone(&drag));
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                match d.drag.get() {
                    Some(grab) if e.pressed_button == Some(MouseButton::Left) => {
                        scroll_to(
                            track,
                            &h,
                            axis,
                            (length, max),
                            e.position.along(axis) - grab,
                        );
                        cx.stop_propagation();
                        window.refresh();
                    }
                    Some(_) => d.drag.set(None),
                    // Darken the thumb while hovering the track.
                    None if hot.contains(&e.position) != active => window.refresh(),
                    None => {}
                }
            });
            let d = drag;
            window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && d.drag.take().is_some() {
                    cx.stop_propagation();
                    window.refresh();
                }
            });
        },
    )
}

#[cfg(test)]
mod tests {
    use gpui::{Axis, Bounds, point, px, size};

    use super::{always_shown, edge_slack, reach_edge, scrolls, target_grow, widened};

    /// What rounding leaves over at 90 % is no scrolling; a pixel is (#2210).
    #[test]
    fn a_rounding_error_needs_no_scrollbar() {
        assert!(!scrolls(px(0.), px(500.)));
        assert!(!scrolls(px(0.000_06), px(500.)));
        assert!(!scrolls(px(-3.), px(500.)));
        assert!(scrolls(px(1.), px(500.)));
        assert!(!scrolls(px(40.), px(0.)), "not laid out yet");
    }

    /// Maximized, a vertical bar a margin away from the window's right edge reaches it (#1141);
    /// restored, sideways, or with something between it and the edge, it keeps its track.
    #[test]
    fn a_maximized_windows_scrollbar_reaches_the_screen_edge() {
        let track = Bounds::new(point(px(988.), px(100.)), size(px(12.), px(500.)));
        let window_w = px(1004.);
        let reach = reach_edge(track, Axis::Vertical, true, window_w);
        assert_eq!(reach, px(4.), "up to the edge");
        let hot = widened(track, reach);
        assert!(hot.contains(&point(px(1003.5), px(300.))), "the last pixel");
        assert_eq!(hot.origin, track.origin);
        assert_eq!(hot.size.height, track.size.height, "no taller");
        assert_eq!(reach_edge(track, Axis::Vertical, false, window_w), px(0.));
        assert_eq!(reach_edge(track, Axis::Horizontal, true, window_w), px(0.));
        assert_eq!(
            reach_edge(track, Axis::Vertical, true, px(1000.)),
            px(0.),
            "already at the edge"
        );
        let far = px(1000.) + edge_slack() + px(1.);
        assert_eq!(
            reach_edge(track, Axis::Vertical, true, far),
            px(0.),
            "the preview pane beside it"
        );
    }

    /// Windows 10 has no dynamic scrollbars; Windows 11 follows "Always show scrollbars"
    /// (`DynamicScrollbars` = 0), and a missing value keeps the dynamic default.
    #[test]
    fn the_windows_setting_decides_whether_scrollbars_rest_wide() {
        assert!(always_shown(Some(19045), None), "Windows 10");
        assert!(
            always_shown(Some(19045), Some(1)),
            "Windows 10, value ignored"
        );
        assert!(
            always_shown(Some(26100), Some(0)),
            "Windows 11, always show"
        );
        assert!(!always_shown(Some(26100), Some(1)), "Windows 11, dynamic");
        assert!(!always_shown(Some(26100), None), "Windows 11, no value");
        assert!(!always_shown(None, None), "unknown version, dynamic");
    }

    /// The thumb grows to full width on hover, and rests there when scrollbars are always shown.
    #[test]
    fn the_resting_thumb_is_wide_only_when_scrollbars_are_always_shown() {
        assert!((target_grow(false, false) - 0.).abs() < f32::EPSILON);
        assert!((target_grow(true, false) - 1.).abs() < f32::EPSILON);
        assert!((target_grow(false, true) - 1.).abs() < f32::EPSILON);
        assert!((target_grow(true, true) - 1.).abs() < f32::EPSILON);
    }
}
