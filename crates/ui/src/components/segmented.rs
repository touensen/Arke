// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The segmented control: a recessed track with its choices side by side, the chosen one raised
//! (the view switcher, the search scope, View options' layouts and density, a conflict's choices).

use gpui::{AnyElement, App, Div, Hsla, Pixels, StyleRefinement, Window, div, prelude::*};

use crate::theme;

/// A segmented control's track: the recessed groove its segments sit in, a little apart.
///
/// The segments are the caller's own elements (their size, content, what a click does and how a
/// screen reader reads them differ from place to place), each styled with [`segment`] and given
/// with `.child(...)`.
#[derive(IntoElement, Default)]
#[must_use]
pub struct Segmented {
    children: Vec<AnyElement>,
    refine: StyleRefinement,
}

impl Segmented {
    /// An empty track.
    pub fn new() -> Self {
        Self::default()
    }

    /// The track as the `div` it draws, for what the app adds itself (an id, a group's role, a
    /// debug selector).
    pub fn into_div(self) -> Div {
        let Self { children, refine } = self;
        let mut el = div()
            .flex()
            .gap(theme::s_2())
            .p(theme::s_2())
            .rounded(theme::r_8())
            .bg(theme::segment_track())
            .children(children);
        el.style().refine(&refine);
        el
    }
}

impl Styled for Segmented {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl ParentElement for Segmented {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Segmented {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.into_div()
    }
}

/// A segment's corner radius: the track's less its padding, so the raised segment's corners run
/// parallel to the track's (outer - padding = inner). 6 px at 100%.
pub fn segment_radius() -> Pixels {
    theme::r_8() - theme::s_2()
}

/// Styles `el` as one segment of a [`Segmented`] track: rounded inside the track, raised with the
/// text color while `on` (in the regular weight: the lift says which one it is), otherwise in
/// `idle` text with a wash and the text color under the pointer and the strong wash while pressed.
/// The caller sets its size and content, and adds no hover of its own (it would replace this
/// one).
pub fn segment<E: Styled + StatefulInteractiveElement>(
    el: E,
    on: bool,
    idle: impl Into<Hsla>,
) -> E {
    let el = el.rounded(segment_radius());
    if on {
        el.bg(theme::segment_thumb())
            .shadow(theme::elev_thumb())
            .text_color(theme::text())
    } else {
        el.text_color(idle)
            .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
            .active(|s| s.bg(theme::wash_strong()))
    }
}
