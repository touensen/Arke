// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A link: a few words that open something (a page, a web site, another dialog), in the accent.

use gpui::{
    App, ClickEvent, Div, ElementId, Role, SharedString, Stateful, StyleRefinement, Window, div,
    prelude::*,
};

use super::ClickHandler;
use crate::a11y::A11yExt as _;
use crate::keynav::KeyStop;
use crate::theme;

/// A link: text in the accent ([`theme::signal`]), underlined under the pointer, in the size of
/// the text around it (set one with `.text_size(...)`). Screen readers read it as a link named
/// by its text.
///
/// For a command that acts on what is shown, use a [`super::Button`]: a link goes somewhere.
#[derive(IntoElement)]
#[must_use]
pub struct Link {
    id: ElementId,
    label: SharedString,
    key_stop: bool,
    on_click: Option<ClickHandler>,
    refine: StyleRefinement,
}

impl Link {
    /// A link reading `label`. `id` is also the debug selector tests find it by.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            key_stop: false,
            on_click: None,
            refine: StyleRefinement::default(),
        }
    }

    /// A stop of the page's Tab order ([`crate::keynav`]): Space and Enter open it, and the ring
    /// shows when it has the keyboard.
    pub fn key_stop(mut self) -> Self {
        self.key_stop = true;
        self
    }

    /// What a click (or Space and Enter on a [`Self::key_stop`]) runs.
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// The link as the `div` it draws, for what the app adds itself (a tooltip).
    pub fn into_div(self) -> Stateful<Div> {
        let Self {
            id,
            label,
            key_stop,
            on_click,
            refine,
        } = self;
        let selector = id.to_string();
        let mut el = div()
            .id(id)
            .debug_selector(move || selector)
            .a11y(Role::Link, label.clone())
            .when(key_stop, KeyStop::key_stop)
            .flex_none()
            .cursor_pointer()
            .text_color(theme::signal())
            .hover(Styled::underline)
            .when_some(on_click, |d, handler| {
                d.on_click(move |event, window, cx| handler(event, window, cx))
            })
            .child(label);
        el.style().refine(&refine);
        el
    }
}

impl Styled for Link {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Link {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.into_div()
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{Count, aria, click, open, tab_and_press};

    fn counted(count: &Count) -> impl Fn() -> gpui::AnyElement + 'static {
        let count = count.clone();
        move || {
            let count = count.clone();
            Link::new("licenses", "Licenses")
                .key_stop()
                .on_click(move |_, _, _| count.hit())
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_opens_it(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count));
        click(cx, "licenses");
        assert_eq!(count.get(), 1);
    }

    #[gpui::test]
    fn enter_opens_a_key_stop(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count));
        tab_and_press(cx, "enter");
        assert_eq!(count.get(), 1);
    }

    #[gpui::test]
    fn screen_readers_read_a_link_by_its_text(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count));
        assert!(aria(cx, "Licenses").contains("\"role\": \"Link\""));
    }
}
