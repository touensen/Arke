// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The ring around the picked one of a row of round color swatches.

use gpui::{AnyElement, Background, Div, Pixels, div, prelude::*, px};

use crate::theme;

/// The room between a swatch and the ring of the picked one, and that ring's width.
pub const SWATCH_RING: f32 = 2.;

/// The ring around a picked swatch, in the text color as the swatch itself is the color: always
/// there, clear when not `picked`, so nothing moves as the choice does.
pub fn swatch_ring(picked: bool, dot: AnyElement) -> Div {
    div()
        .flex_none()
        .p(px(SWATCH_RING))
        .rounded(theme::R_FULL)
        .border_2()
        .border_color(if picked {
            theme::text()
        } else {
            theme::clear()
        })
        .child(dot)
}

/// A swatch's round dot, `size` across: `fill` inside a hairline.
pub fn swatch_dot(size: Pixels, fill: impl Into<Background>) -> Div {
    div()
        .size(size)
        .flex_none()
        .rounded(theme::R_FULL)
        .border_1()
        .border_color(theme::line_strong())
        .bg(fill.into())
        .cursor_pointer()
}

/// What stands for a color of the user's own: hues, as the strip it opens. `look`: as for
/// [`super::hue_strip()`].
pub fn hues(look: impl Fn(u32) -> gpui::Rgba) -> Background {
    gpui::linear_gradient(
        135.,
        gpui::linear_color_stop(look(theme::accent_from_hue(30.)), 0.),
        gpui::linear_color_stop(look(theme::accent_from_hue(270.)), 1.),
    )
}
