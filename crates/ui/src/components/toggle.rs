// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! An icon button that stays pressed while its setting is on: the top bar's preview pane, split
//! view, synchronized browsing and compare buttons.

use gpui::{
    AnyView, App, Div, ElementId, SharedString, Stateful, StyleRefinement, Window, div, prelude::*,
    svg,
};

use super::{ToggleHandler, TooltipBuilder};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop;
use crate::theme;

/// An icon button that is off or on: a wash and the text color while on, a subtle icon while off
/// (a light wash under the pointer, the strong one while pressed). Screen readers read it as a
/// toggle button named `label`, with its state.
#[derive(IntoElement)]
#[must_use]
pub struct Toggle {
    id: ElementId,
    icon: Icon,
    label: SharedString,
    on: bool,
    disabled: bool,
    key_stop: bool,
    selector: Option<String>,
    handler: Option<ToggleHandler>,
    tooltip: Option<TooltipBuilder>,
    refine: StyleRefinement,
}

impl Toggle {
    /// A toggle showing `icon`, read as `label`, now `on` or off.
    pub fn new(
        id: impl Into<ElementId>,
        icon: Icon,
        label: impl Into<SharedString>,
        on: bool,
    ) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            on,
            disabled: false,
            key_stop: false,
            selector: None,
            handler: None,
            tooltip: None,
            refine: StyleRefinement::default(),
        }
    }

    /// Greyed out and inert: no hover, no click, not a Tab stop, and read as unavailable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A stop of the page's Tab order ([`crate::keynav`]): Space and Enter toggle it.
    pub fn key_stop(mut self) -> Self {
        self.key_stop = true;
        self
    }

    /// The debug selector tests find it by, when it isn't the id.
    pub fn selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
        self
    }

    /// What a click (or Space and Enter on a [`Self::key_stop`]) runs, with the state asked for.
    pub fn on_toggle(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.handler = Some(Box::new(handler));
        self
    }

    /// The tooltip shown while the pointer rests on it, built by the caller.
    pub fn tooltip(mut self, build: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(build));
        self
    }

    /// The toggle as the `div` it draws, for what the app adds itself (a tooltip below it, a
    /// toolbar's key handling). A click handler added to it runs even while disabled.
    pub fn into_div(self) -> Stateful<Div> {
        let Self {
            id,
            icon,
            label,
            on,
            disabled,
            key_stop,
            selector,
            handler,
            tooltip,
            refine,
        } = self;
        let enabled = !disabled;
        let selector = selector.unwrap_or_else(|| id.to_string());
        let mut el = div()
            .id(id)
            .debug_selector(move || selector)
            .a11y_toggle(label, on)
            .a11y_disabled(disabled)
            .when(key_stop && enabled, KeyStop::key_stop)
            .h(theme::h_ctl_sm())
            .px(theme::s_6())
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::r_8())
            .when(on, |d| d.bg(theme::wash_strong()))
            .when(enabled, |d| {
                d.cursor_pointer()
                    // Pressed, it shows the wash it will keep once on.
                    .when(!on, |d| {
                        d.hover(|s| s.bg(theme::wash()))
                            .active(|s| s.bg(theme::wash_strong()))
                    })
                    .when_some(handler, |d, handler| {
                        d.on_click(move |_, window, cx| handler(!on, window, cx))
                    })
            })
            .child(
                svg()
                    .path(icon.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(if disabled {
                        theme::text_disabled()
                    } else if on {
                        theme::text()
                    } else {
                        theme::text_subtle()
                    }),
            )
            .when_some(tooltip, |d, build| {
                d.tooltip(move |window, cx| build(window, cx))
            });
        el.style().refine(&refine);
        el
    }
}

impl Styled for Toggle {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Toggle {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.into_div()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{aria, click, open};

    /// A toggle that turns `on` to what it is asked for, unless `disabled`.
    fn toggle(on: &Rc<Cell<bool>>, disabled: bool) -> impl Fn() -> gpui::AnyElement + 'static {
        let on = Rc::clone(on);
        move || {
            let set = Rc::clone(&on);
            Toggle::new("split", Icon::Split, "Split view", on.get())
                .disabled(disabled)
                .on_toggle(move |want, _, _| set.set(want))
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_asks_for_the_other_state(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(false));
        let cx = open(cx, toggle(&on, false));
        click(cx, "split");
        assert!(on.get());
        click(cx, "split");
        assert!(!on.get());
    }

    #[gpui::test]
    fn a_disabled_toggle_ignores_clicks(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(false));
        let cx = open(cx, toggle(&on, true));
        click(cx, "split");
        assert!(!on.get());
    }

    #[gpui::test]
    fn screen_readers_read_it_as_a_pressed_button(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(true));
        let cx = open(cx, toggle(&on, false));
        let aria = aria(cx, "Split view");
        assert!(aria.contains("\"role\": \"Button\""), "{aria}");
        assert!(aria.contains("\"toggled\": \"True\""), "{aria}");
    }
}
