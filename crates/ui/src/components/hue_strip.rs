// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A strip of hues to pick a color of one's own from (the accent's, a tag's).

use std::rc::Rc;

use gpui::{App, Div, SharedString, Window, div, prelude::*};

use crate::theme;

/// Hue strip step in degrees and number of steps.
const STEP: f32 = 10.;
const STEPS: usize = 36;

/// The hues round the circle side by side, as wide as its caller makes it; `pick` gets the color
/// clicked. `look` is how a color is drawn, as it depends on what it is for.
pub fn hue_strip(
    id: impl Into<SharedString>,
    look: impl Fn(u32) -> gpui::Rgba,
    pick: impl Fn(u32, &mut Window, &mut App) + 'static,
) -> Div {
    let (id, pick) = (id.into(), Rc::new(pick));
    div()
        .flex()
        .h(theme::s_16())
        .rounded(theme::R_FULL)
        .overflow_hidden()
        .children((0..STEPS).map(|ix| {
            let color = theme::accent_from_hue(ix as f32 * STEP);
            let pick = Rc::clone(&pick);
            div()
                .id((id.clone(), ix))
                .flex_1()
                .h_full()
                .bg(look(color))
                .cursor_pointer()
                .on_click(move |_, window, cx| pick(color, window, cx))
        }))
}
