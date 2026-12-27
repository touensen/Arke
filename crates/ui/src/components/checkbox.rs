// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A check box with its label, as in the network dialog ("Remember") and the report and uninstall
//! pages.

use gpui::{
    AnyElement, App, Div, ElementId, Role, SharedString, Stateful, StyleRefinement, Toggled,
    Window, div, prelude::*, px, svg,
};

use super::ToggleHandler;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop;
use crate::theme;

/// Whether a [`Checkbox`] is checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckState {
    /// Not checked.
    #[default]
    Unchecked,
    /// Checked.
    Checked,
    /// Some of what it stands for is checked (a select-all box with part of the list selected).
    Mixed,
}

impl From<bool> for CheckState {
    fn from(checked: bool) -> Self {
        if checked {
            Self::Checked
        } else {
            Self::Unchecked
        }
    }
}

/// A check box and its label: the box filled with the accent and a check while checked. A click
/// anywhere on it toggles it; under the pointer and while pressed the box lightens or deepens
/// (a wash, or the accent's hover and pressed fills), and one that can't be used turns gray.
///
/// Screen readers read it as a check box named `label`, with its state. Children given with
/// `.child(...)` are drawn after the box in place of the label's text (a folder's icon, name and
/// path); `label` is still its name.
#[derive(IntoElement)]
#[must_use]
pub struct Checkbox {
    id: ElementId,
    label: SharedString,
    state: CheckState,
    disabled: bool,
    key_stop: bool,
    on_toggle: Option<ToggleHandler>,
    children: Vec<AnyElement>,
    refine: StyleRefinement,
}

impl Checkbox {
    /// A check box named `label`, `state` now (a `bool` or a [`CheckState`]). `id` is also the
    /// debug selector tests find it by.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        state: impl Into<CheckState>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            state: state.into(),
            disabled: false,
            key_stop: false,
            on_toggle: None,
            children: Vec::new(),
            refine: StyleRefinement::default(),
        }
    }

    /// Grey and inert: no click, not a Tab stop, and read as unavailable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A stop of the page's Tab order ([`crate::keynav`]): Space and Enter toggle it.
    pub fn key_stop(mut self) -> Self {
        self.key_stop = true;
        self
    }

    /// What a click (or Space and Enter on a [`Self::key_stop`]) runs, with the state asked for:
    /// checked unless it is checked now (a mixed box asks to be checked).
    pub fn on_toggle(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Box::new(handler));
        self
    }
}

/// The box itself, following the pointer on the check box (its `group`) while it can be used.
/// One that can't is gray rather than faded: under Mica a faded accent lets the desktop show
/// through. For a row that is itself the check box, as a menu's.
pub fn check_box(state: CheckState, group: Option<SharedString>) -> Stateful<Div> {
    let enabled = group.is_some();
    let filled = state != CheckState::Unchecked;
    let (fill, mark) = if enabled {
        (theme::signal(), theme::on_signal())
    } else {
        (theme::fill_disabled(), theme::text_on_disabled())
    };
    div()
        // An id, so the box can tell the check box is pressed (`group_active`).
        .id("box")
        .size(theme::icon())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::r_4())
        .border_1()
        .map(|d| match state {
            CheckState::Unchecked => d.border_color(if enabled {
                theme::line_strong()
            } else {
                theme::line()
            }),
            // The gray fill is translucent: no border over it, which would darken its edge.
            CheckState::Checked | CheckState::Mixed => {
                d.bg(fill).border_color(if enabled { fill } else { theme::clear() })
            }
        })
        .map(|d| match state {
            CheckState::Unchecked => d,
            CheckState::Checked => d.child(
                svg()
                    .path(Icon::Check.path())
                    .size(theme::icon_sm())
                    .text_color(mark),
            ),
            // A short bar, as the file list's select-all box draws it.
            CheckState::Mixed => d.child(
                div()
                    .w(theme::scaled_px(8.))
                    .h(px(2.))
                    .rounded(px(1.))
                    .bg(mark),
            ),
        })
        .when_some(group, |d, group| {
            let (hover, pressed) = if filled {
                (theme::accent_hover(), theme::accent_pressed())
            } else {
                (theme::wash(), theme::wash_strong())
            };
            d.group_hover(group.clone(), move |s| {
                let s = s.bg(hover);
                if filled { s.border_color(hover) } else { s }
            })
            .group_active(group, move |s| {
                let s = s.bg(pressed);
                if filled { s.border_color(pressed) } else { s }
            })
        })
}

impl Styled for Checkbox {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl ParentElement for Checkbox {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Checkbox {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            id,
            label,
            state,
            disabled,
            key_stop,
            on_toggle,
            children,
            refine,
        } = self;
        let enabled = !disabled;
        let selector = id.to_string();
        let group = enabled.then(|| SharedString::from(format!("checkbox-{selector}")));
        let mut el = div()
            .id(id)
            .debug_selector(move || selector)
            .a11y(Role::CheckBox, label.clone())
            .aria_toggled(match state {
                CheckState::Unchecked => Toggled::False,
                CheckState::Checked => Toggled::True,
                CheckState::Mixed => Toggled::Mixed,
            })
            .a11y_disabled(disabled)
            .when(key_stop && enabled, KeyStop::key_stop)
            .when_some(group.clone(), InteractiveElement::group)
            .flex()
            .items_center()
            .gap(theme::s_8())
            .when(disabled, |d| d.text_color(theme::text_disabled()))
            .child(check_box(state, group))
            .map(|d| {
                if children.is_empty() {
                    d.child(label)
                } else {
                    d.children(children)
                }
            })
            .when(enabled, |d| {
                d.cursor_pointer().when_some(on_toggle, |d, handler| {
                    d.on_click(move |_, window, cx| {
                        handler(state != CheckState::Checked, window, cx);
                    })
                })
            });
        el.style().refine(&refine);
        el
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{aria, click, open, tab_and_press};

    /// "Remember" as the network dialog has it, turning `on` to what it is asked for.
    fn remember(on: &Rc<Cell<bool>>, disabled: bool) -> impl Fn() -> AnyElement + 'static {
        let on = Rc::clone(on);
        move || {
            let set = Rc::clone(&on);
            Checkbox::new("remember", "Remember", on.get())
                .disabled(disabled)
                .key_stop()
                .on_toggle(move |want, _, _| set.set(want))
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_toggles_it(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(false));
        let cx = open(cx, remember(&on, false));
        click(cx, "remember");
        assert!(on.get());
        click(cx, "remember");
        assert!(!on.get());
    }

    #[gpui::test]
    fn space_toggles_a_key_stop(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(false));
        let cx = open(cx, remember(&on, false));
        tab_and_press(cx, "space");
        assert!(on.get());
    }

    #[gpui::test]
    fn a_disabled_checkbox_stays_as_it_is(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(false));
        let cx = open(cx, remember(&on, true));
        click(cx, "remember");
        tab_and_press(cx, "space");
        assert!(!on.get());
    }

    #[gpui::test]
    fn screen_readers_read_the_label_and_the_state(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            Checkbox::new("all", "Select all", CheckState::Mixed).into_any_element()
        });
        let aria = aria(cx, "Select all");
        assert!(aria.contains("\"role\": \"CheckBox\""), "{aria}");
        assert!(aria.contains("\"toggled\": \"Mixed\""), "{aria}");
    }
}
