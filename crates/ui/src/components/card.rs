// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The card of the settings pages and the Properties window: a heading, and a box of rows with a
//! line between them.

use gpui::{
    AnyElement, App, Div, Role, SharedString, StyleRefinement, Window, div, prelude::*, svg,
};

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;

/// Turns a card's heading into what is drawn (the settings search lighting it up).
type HeadingWrap = Box<dyn FnOnce(Div) -> AnyElement>;

/// A card: an optional heading (a title and a short description above the box), then the rows
/// given with `.child(...)` in a box on the card color, a line between each two.
///
/// The title is a heading screen readers can jump between.
#[derive(IntoElement)]
#[must_use]
pub struct Card {
    title: Option<SharedString>,
    description: Option<SharedString>,
    icon: Option<Icon>,
    wrap_heading: Option<HeadingWrap>,
    rows: Vec<AnyElement>,
    refine: StyleRefinement,
}

impl Card {
    /// A card with no heading and no rows yet.
    pub fn new() -> Self {
        Self {
            title: None,
            description: None,
            icon: None,
            wrap_heading: None,
            rows: Vec::new(),
            refine: StyleRefinement::default(),
        }
    }

    /// The title above the box.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// A line under the title saying what the card is for.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// An icon before the title, as the Properties window's cards have; the heading then sits
    /// closer to the box above it, the window's own gap doing the spacing.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Passes the heading through `wrap` before it is drawn, for what the app adds to it (the
    /// settings search lighting up the card it found).
    pub fn wrap_heading(mut self, wrap: impl FnOnce(Div) -> AnyElement + 'static) -> Self {
        self.wrap_heading = Some(Box::new(wrap));
        self
    }
}

impl Default for Card {
    fn default() -> Self {
        Self::new()
    }
}

impl Styled for Card {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl ParentElement for Card {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.rows.extend(elements);
    }
}

/// The title, as a heading screen readers can jump between.
fn title_text(title: SharedString) -> impl IntoElement {
    theme::type_card_heading(
        div()
            .id(SharedString::from(format!("card-title-{title}")))
            .a11y(Role::Heading, title.clone())
            .aria_level(2),
    )
    .child(title)
}

fn description_text(description: SharedString) -> impl IntoElement {
    theme::type_caption(div()).child(description)
}

impl RenderOnce for Card {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            title,
            description,
            icon,
            wrap_heading,
            rows,
            refine,
        } = self;
        let heading = match icon {
            Some(icon) => Some(
                div()
                    .pt(theme::s_4())
                    .pb(theme::s_8())
                    .px(theme::s_4())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        svg()
                            .path(icon.path())
                            .flex_none()
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(theme::s_2())
                            .children(title.map(title_text))
                            .children(description.map(description_text)),
                    ),
            ),
            None if title.is_some() || description.is_some() => Some(
                div()
                    .pt(theme::s_16())
                    .pb(theme::s_8())
                    .px(theme::s_4())
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .children(title.map(title_text))
                    .children(description.map(description_text)),
            ),
            None => None,
        };
        let heading = heading.map(|heading| match wrap_heading {
            Some(wrap) => wrap(heading),
            None => heading.into_any_element(),
        });
        let rows = rows.into_iter().enumerate().map(|(ix, row)| {
            div()
                .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
                .child(row)
        });
        let mut el = div().flex().flex_col().children(heading).child(
            div()
                .flex()
                .flex_col()
                .rounded(theme::r_8())
                .bg(theme::card())
                .border_1()
                .border_color(theme::line())
                .overflow_hidden()
                .children(rows),
        );
        el.style().refine(&refine);
        el
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{aria, open};

    #[gpui::test]
    fn the_title_is_a_heading(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            Card::new()
                .title("Appearance")
                .description("How Arke looks")
                .child(div().child("Dark mode"))
                .child(div().child("Accent color"))
                .into_any_element()
        });
        let aria = aria(cx, "Appearance");
        assert!(aria.contains("\"role\": \"Heading\""), "{aria}");
        assert!(aria.contains("\"level\": 2"), "{aria}");
    }
}
