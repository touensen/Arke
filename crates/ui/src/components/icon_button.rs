// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Icon-only buttons: the top bar's, the small ones beside a tab or a path segment or in a field
//! (the ×), and the quiet ones next to content.

use gpui::{
    AnyView, App, ClickEvent, Div, ElementId, Pixels, Rgba, SharedString, Stateful,
    StyleRefinement, Transformation, Window, div, prelude::*, radians, svg,
};

use super::{ClickHandler, TooltipBuilder};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop;
use crate::theme;

/// How big an [`IconButton`] is: a square, with the icon in its middle. Up to 24 px it has a small
/// radius ([`theme::r_4`]), from 26 px a button's ([`theme::r_8`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IconButtonSize {
    /// 20 px with a 12 px icon: a tab's pin and close buttons, the path bar's chevrons, the ×
    /// that clears a field or takes an item off a list.
    Small,
    /// [`theme::h_ctl_xs`] (24 px) with a 16 px icon: the sidebar's section and tab buttons.
    Compact,
    /// A small control's height (26 px) with a 16 px icon: beside content (the preview pane's
    /// title row), a bar's actions at half width.
    Medium,
    /// A full control's height with a 16 px icon: the top bar.
    #[default]
    Large,
}

impl IconButtonSize {
    /// The square's side, its corner radius and the icon's size.
    fn metrics(self) -> (Pixels, Pixels, Pixels) {
        match self {
            Self::Small => (theme::s_20(), theme::r_4(), theme::icon_sm()),
            Self::Compact => (theme::h_ctl_xs(), theme::r_4(), theme::icon()),
            Self::Medium => (theme::h_ctl_sm(), theme::r_8(), theme::icon()),
            Self::Large => (theme::h_ctl(), theme::r_8(), theme::icon()),
        }
    }
}

/// A button showing only an icon. It has no text, so its `label` is what screen readers read (and
/// usually what its tooltip says).
///
/// By default it has no background until the pointer is on it (a strong wash, as the top bar's
/// buttons); [`Self::quiet`] is the lighter look of buttons beside content. Pressed, either keeps
/// the strong wash and lights its icon up to the text color.
#[derive(IntoElement)]
#[must_use]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent parts of its look and behavior, each set by its own builder"
)]
pub struct IconButton {
    id: ElementId,
    icon: Icon,
    label: SharedString,
    size: IconButtonSize,
    quiet: bool,
    danger: bool,
    selected: bool,
    expanded: Option<bool>,
    disabled: bool,
    key_stop: bool,
    turn: Option<f32>,
    icon_color: Option<Rgba>,
    selector: Option<String>,
    on_click: Option<ClickHandler>,
    tooltip: Option<TooltipBuilder>,
    refine: StyleRefinement,
}

impl IconButton {
    /// A button showing `icon`, read by screen readers as `label`.
    pub fn new(id: impl Into<ElementId>, icon: Icon, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            size: IconButtonSize::default(),
            quiet: false,
            danger: false,
            selected: false,
            expanded: None,
            disabled: false,
            key_stop: false,
            turn: None,
            icon_color: None,
            selector: None,
            on_click: None,
            tooltip: None,
            refine: StyleRefinement::default(),
        }
    }

    /// How big it is (a full control's height by default).
    pub fn size(mut self, size: IconButtonSize) -> Self {
        self.size = size;
        self
    }

    /// A light wash under the pointer, and the icon lights up to the text color: for buttons next
    /// to content, where the top bar's stronger wash would be heavy.
    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    /// While `danger`, it deletes or removes something: its icon turns to the danger color under
    /// the pointer only, as a quiet [`super::ButtonVariant::QuietDanger`] button's text does.
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    /// Drawn pressed: the strong wash stays and the icon takes the text color (a path bar chevron
    /// while its menu is open).
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// It opens something (a menu) that is now `open`, as screen readers are told.
    pub fn expanded(mut self, open: bool) -> Self {
        self.expanded = Some(open);
        self
    }

    /// Greyed out and inert: no hover, no click, not a Tab stop, and read as unavailable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A stop of the page's Tab order ([`crate::keynav`]): Space and Enter press it.
    pub fn key_stop(mut self) -> Self {
        self.key_stop = true;
        self
    }

    /// Turns the icon by `radians` (a chevron pointing down or left).
    pub fn turn(mut self, radians: f32) -> Self {
        self.turn = Some(radians);
        self
    }

    /// The icon's color at rest, instead of the muted text color (a tab's subtler buttons, a
    /// status color).
    pub fn icon_color(mut self, color: Rgba) -> Self {
        self.icon_color = Some(color);
        self
    }

    /// The debug selector tests find it by, when it isn't the id.
    pub fn selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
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

    /// The tooltip shown while the pointer rests on it, built by the caller.
    pub fn tooltip(mut self, build: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(build));
        self
    }

    /// The button as the `div` it draws, for what the app adds itself (a tooltip below it, a
    /// toolbar's key handling). A click handler added to it runs even while disabled.
    pub fn into_div(self) -> Stateful<Div> {
        let Self {
            id,
            icon,
            label,
            size,
            quiet,
            danger,
            selected,
            expanded,
            disabled,
            key_stop,
            turn,
            icon_color,
            selector,
            on_click,
            tooltip,
            refine,
        } = self;
        let enabled = !disabled;
        let (side, radius, icon_size) = size.metrics();
        let selector = selector.unwrap_or_else(|| id.to_string());
        // The icon follows the button's pointer state: it lights up while the button is pressed,
        // and a quiet one's under the pointer too; a danger one's turns red instead.
        let group = enabled.then(|| SharedString::from(format!("icon-button-{selector}")));
        let lit = if danger {
            theme::danger()
        } else {
            theme::text()
        };
        let color = if disabled {
            theme::text_disabled()
        } else if selected {
            theme::text()
        } else {
            icon_color.unwrap_or_else(theme::text_muted)
        };
        let mut el = div()
            .id(id)
            .debug_selector(move || selector)
            .a11y_button(label)
            .a11y_disabled(disabled)
            .when_some(expanded, StatefulInteractiveElement::aria_expanded)
            .when(key_stop && enabled, KeyStop::key_stop)
            .when_some(group.clone(), InteractiveElement::group)
            .size(side)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(radius)
            .focus_visible(|s| s.shadow(theme::focus_ring()))
            .when(selected, |d| d.bg(theme::wash_strong()))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| {
                        s.bg(if quiet {
                            theme::wash()
                        } else {
                            theme::wash_strong()
                        })
                    })
                    .active(|s| s.bg(theme::wash_strong()))
                    .when_some(on_click, |d, handler| {
                        d.on_click(move |event, window, cx| handler(event, window, cx))
                    })
            })
            .child(
                svg()
                    .path(icon.path())
                    .flex_none()
                    .size(icon_size)
                    .text_color(color)
                    .when_some(turn, |s, turn| {
                        s.with_transformation(Transformation::rotate(radians(turn)))
                    })
                    // An id, so the icon can tell its button is pressed (`group_active`).
                    .id("icon")
                    .when_some(group.clone().filter(|_| quiet || danger), |s, group| {
                        s.group_hover(group, move |s| s.text_color(lit))
                    })
                    .when_some(group, |s, group| {
                        s.group_active(group, move |s| s.text_color(lit))
                    }),
            )
            .when_some(tooltip, |d, build| {
                d.tooltip(move |window, cx| build(window, cx))
            });
        el.style().refine(&refine);
        el
    }
}

impl Styled for IconButton {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for IconButton {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.into_div()
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{Count, aria, click, open};

    fn counted(count: &Count, disabled: bool) -> impl Fn() -> gpui::AnyElement + 'static {
        let count = count.clone();
        move || {
            let count = count.clone();
            IconButton::new("refresh", Icon::Refresh, "Refresh")
                .disabled(disabled)
                .on_click(move |_, _, _| count.hit())
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_runs_the_handler(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, false));
        click(cx, "refresh");
        assert_eq!(count.get(), 1);
    }

    #[gpui::test]
    fn a_disabled_icon_button_ignores_clicks(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, true));
        click(cx, "refresh");
        assert_eq!(count.get(), 0);
    }

    #[gpui::test]
    fn screen_readers_read_its_label_and_whether_it_is_open(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            IconButton::new("chevron", Icon::ChevronRight, "Subfolders of Users")
                .size(IconButtonSize::Small)
                .expanded(true)
                .into_any_element()
        });
        let aria = aria(cx, "Subfolders of Users");
        assert!(aria.contains("\"role\": \"Button\""), "{aria}");
        assert!(aria.contains("\"expanded\": true"), "{aria}");
    }
}
