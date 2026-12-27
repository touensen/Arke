// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The photo wall's scrubber (#289): while the wall is scrolled, or the pointer comes near its
//! right edge, the years show along the scrollbar, each where the scrollbar's thumb stands when
//! that year comes to the top, and a bubble beside the thumb says which month (or day) is at the
//! top of the screen. Drag the scrollbar to scrub through time; the bubble follows.
//!
//! It only draws: the scrollbar under it takes the pointer, and the jump list in the bar over the
//! wall is the way to a month by keyboard or screen reader. Like the scrollbar, it is a `canvas`
//! that reads the scroll position when it paints, so a scroll moves it without the view being
//! built again; it asks for frames only while it is showing or fading.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Hsla, Pixels, Rgba, ScrollHandle, SharedString, Styled as _, TextAlign, TextRun,
    Window, canvas, point, px, size,
};

use super::super::photos::Laid;
use crate::theme;

/// How long the marks stay after the wall stops moving.
const LINGER: Duration = Duration::from_millis(1200);

/// How wide the area is that brings the marks up when the pointer is in it, from the right edge.
fn zone_w() -> Pixels {
    theme::scaled_px(72.)
}

/// How far the marks keep from the right edge: the scrollbar's track and a gap.
fn edge() -> Pixels {
    theme::scaled_px(20.)
}

/// The scrubber's state across frames, kept with the wall.
#[derive(Default)]
pub(crate) struct ScrubberState {
    /// The scroll offset last painted, to tell when the wall moves.
    top: Cell<f32>,
    /// When it last moved.
    moved: Cell<Option<Instant>>,
    /// How far shown: 0 hidden, 1 shown.
    shown: Cell<f32>,
    /// When it was last painted, to step the fade.
    painted: Cell<Option<Instant>>,
}

impl ScrubberState {
    /// Steps the fade toward shown or hidden; how far shown, and whether to keep painting.
    fn step(&self, wanted: bool, now: Instant) -> (f32, bool) {
        let target = if wanted { 1. } else { 0. };
        let elapsed = self
            .painted
            .replace(Some(now))
            .map_or(0., |last| now.duration_since(last).as_secs_f32());
        let current = self.shown.get();
        let step = elapsed / crate::motion::FAST.as_secs_f32();
        let next = if !crate::motion::enabled() {
            target
        } else if current < target {
            (current + step).min(target)
        } else {
            (current - step).max(target)
        };
        self.shown.set(next);
        let fading = (next - target).abs() > f32::EPSILON;
        if !fading {
            self.painted.set(None);
        }
        (next, fading)
    }
}

/// The scrubber over the wall's right edge, for the wall `laid` scrolled by `handle`. Place it
/// in the `relative()` box with the wall and its scrollbar, after them.
pub(super) fn scrubber(
    laid: Rc<Laid>,
    handle: ScrollHandle,
    state: Rc<ScrubberState>,
) -> impl gpui::IntoElement {
    canvas(
        |bounds, _, _| bounds,
        move |_, track: Bounds<Pixels>, window, cx| {
            paint(&laid, &handle, &state, track, window, cx);
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .right_0()
    .w(theme::scaled_px(240.))
}

fn paint(
    laid: &Laid,
    handle: &ScrollHandle,
    state: &ScrubberState,
    track: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let max = f32::from(handle.max_offset().y);
    let viewport = f32::from(handle.bounds().size.height);
    let Some(timeline) = laid.timeline.as_ref() else {
        return;
    };
    if max <= 0. || viewport <= 0. {
        return;
    }
    let now = Instant::now();
    let top = -f32::from(handle.offset().y);
    if (top - state.top.get()).abs() > 0.5 {
        state.top.set(top);
        state.moved.set(Some(now));
    }
    let zone = Bounds::new(
        point(track.right() - zone_w(), track.top()),
        size(zone_w(), track.size.height),
    );
    let lingering = state
        .moved
        .get()
        .is_some_and(|at| now.saturating_duration_since(at) < LINGER);
    let (shown, fading) = state.step(lingering || zone.contains(&window.mouse_position()), now);
    if fading || lingering {
        window.request_animation_frame();
    }
    if shown <= 0. {
        return;
    }

    // Where the scrollbar's thumb stands (its middle) when the wall is scrolled to `y`, as
    // `scrollbar.rs` draws it.
    let room = f32::from(track.size.height);
    let thumb = (room * (viewport / (viewport + max)))
        .max(f32::from(theme::scaled_px(24.)))
        .min(room);
    let at =
        |y: f32| f32::from(track.top()) + (room - thumb) * (y.clamp(0., max) / max) + thumb / 2.;

    let first = laid.wall.first_at(top).unwrap_or(0);
    let label = laid
        .run_labels
        .get(timeline.run_at(first))
        .cloned()
        .unwrap_or_default();
    let bubble = theme::height_for_text(28., 1., 13.);
    let year_h = theme::height_for_text(20., 1., 12.);
    let bubble_h = f32::from(bubble);
    let here = at(top);
    let right = track.right() - edge();

    let mut last: Option<f32> = None;
    let gap = f32::from(year_h);
    for (year, y) in &laid.year_marks {
        let cy = at(*y);
        // Not under the bubble, and not crowding the one above.
        if (cy - here).abs() < bubble_h || last.is_some_and(|l| cy - l < gap) {
            continue;
        }
        last = Some(cy);
        pill(
            year.clone(),
            Pill {
                right,
                middle: cy,
                height: year_h,
                strong: false,
                shown,
            },
            window,
            cx,
        );
    }
    pill(
        label,
        Pill {
            right,
            middle: here,
            height: bubble,
            strong: true,
            shown,
        },
        window,
        cx,
    );
}

/// Where and how a label is drawn: its right edge, its middle, its height, the bubble's look or
/// a year's, and how far it has faded in.
struct Pill {
    right: Pixels,
    middle: f32,
    height: Pixels,
    strong: bool,
    shown: f32,
}

/// A label in a rounded box, right-aligned at `pill.right`, centered on `pill.middle`.
fn pill(text: SharedString, pill: Pill, window: &mut Window, cx: &mut App) {
    let fade = |c: Rgba| Rgba {
        a: c.a * pill.shown,
        ..c
    };
    let (font_size, weight, ink) = if pill.strong {
        (theme::fs_14(), theme::FW_STRONG, theme::text())
    } else {
        (
            theme::fs_12(),
            gpui::FontWeight::NORMAL,
            theme::text_muted(),
        )
    };
    let run = TextRun {
        len: text.len(),
        font: theme::ui_font_at(weight),
        color: Hsla::from(fade(ink)),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text, font_size, &[run], None);
    let pad = if pill.strong {
        theme::s_12()
    } else {
        theme::s_8()
    };
    let width = line.width + pad * 2.;
    let origin = point(pill.right - width, px(pill.middle) - pill.height / 2.);
    let bounds = Bounds::new(origin, size(width, pill.height));
    window.paint_quad(gpui::quad(
        bounds,
        pill.height / 2.,
        fade(theme::overlay()),
        px(1.),
        fade(theme::line()),
        gpui::BorderStyle::Solid,
    ));
    let line_h = font_size * 1.3;
    let _ = line.paint(
        point(origin.x + pad, px(pill.middle) - line_h / 2.),
        line_h,
        TextAlign::Left,
        None,
        window,
        cx,
    );
}
