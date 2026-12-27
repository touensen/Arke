// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A dropdown (a select): its button, and the list it opens, with the chosen option checked in the
//! accent and the row the arrow keys are on.

use gpui::{
    AnimationExt as _, AnyElement, App, ClickEvent, Div, ElementId, Keystroke, Pixels, Role,
    SharedString, Stateful, StyleRefinement, Window, div, prelude::*, svg,
};

use super::ClickHandler;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop as _;
use crate::motion;
use crate::theme::{self, UiFont as _};

/// A dropdown's open list: a floating panel drawn as a menu ([`theme::r_12`], [`theme::elev_menu`],
/// no border, [`theme::menu_inset`] above and below), fading in where it is over
/// [`motion::MENU`]. Its options are [`DropdownOption`]s, given with `.child(...)`, or a caller's
/// own list of them (a `uniform_list` for a long one).
///
/// Screen readers read it as a list box named by its dropdown, with its number of options. Where
/// it is placed, what closes it and its keys are the caller's: [`step`] moves the cursor the way
/// every dropdown does.
#[derive(IntoElement)]
#[must_use]
pub struct Dropdown {
    id: ElementId,
    label: Option<SharedString>,
    count: usize,
    scrolls: bool,
    leaving: Option<ElementId>,
    children: Vec<AnyElement>,
    refine: StyleRefinement,
}

impl Dropdown {
    /// An empty list of `count` options. `id` is also the debug selector tests find it by.
    pub fn new(id: impl Into<ElementId>, count: usize) -> Self {
        Self {
            id: id.into(),
            label: None,
            count,
            scrolls: false,
            leaving: None,
            children: Vec::new(),
            refine: StyleRefinement::default(),
        }
    }

    /// The dropdown's name, for screen readers (the button's label: "Type", "Theme").
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The list scrolls once its options are taller than its `max_h` (set with `.max_h(...)`).
    pub fn scrolls(mut self, scrolls: bool) -> Self {
        self.scrolls = scrolls;
        self
    }

    /// The list was dismissed and is fading out over [`motion::EXIT`] (a
    /// [`motion::Leaving`] ghost, `id` its animation id): drawn inert, without its entrance.
    pub fn leaving(mut self, id: Option<ElementId>) -> Self {
        self.leaving = id;
        self
    }

    /// The panel as the `div` it draws, without its motion, for what the app adds itself (a press
    /// outside that closes it).
    pub fn into_div(self) -> Stateful<Div> {
        let Self {
            id,
            label,
            count,
            scrolls,
            leaving: _,
            children,
            refine,
        } = self;
        let selector = id.to_string();
        let mut el = div()
            .id(id)
            .debug_selector(move || selector)
            .map(|d| match label {
                Some(label) => d.a11y(Role::ListBox, label),
                None => d.role(Role::ListBox),
            })
            .aria_size_of_set(count)
            .occlude()
            .py(theme::menu_inset())
            .flex()
            .flex_col()
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .when(scrolls, StatefulInteractiveElement::overflow_y_scroll)
            .children(children);
        el.style().refine(&refine);
        el
    }
}

impl Styled for Dropdown {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl ParentElement for Dropdown {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Dropdown {
    fn render(mut self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let leaving = self.leaving.take();
        let panel = self.into_div();
        if !motion::enabled() {
            return panel.into_any_element();
        }
        match leaving {
            Some(id) => motion::leave(panel, id, 0., 0.),
            None => panel
                .with_animation("dropdown-appear", motion::menu_enter(), motion::fade_in)
                .into_any_element(),
        }
    }
}

/// Narrowest a dropdown's button and its list are.
pub fn min_w() -> Pixels {
    theme::width_for_text(148.)
}

/// Tallest a dropdown's list is; a longer one scrolls.
pub fn max_h() -> Pixels {
    theme::scaled_px(340.)
}

/// The button of a dropdown in a row or a form, with the chosen option's text `value` on it (in
/// `font` when that option has its own); `open` while its list is. A Tab stop, read as a combo box
/// named by the row or the field's label ([`crate::a11y::label_scope`]). What opens the list is the
/// caller's: a click, [`opens`]'s keys and a screen reader's "expand". Made narrower than its text,
/// the text ends in "…"; a screen reader still reads it whole.
pub fn dropdown_button(
    id: &'static str,
    value: impl Into<SharedString>,
    font: Option<SharedString>,
    open: bool,
) -> Stateful<Div> {
    let value = value.into();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_combo(value.clone(), open)
        .key_stop()
        .h(theme::h_ctl())
        .min_w(min_w())
        .pl(theme::s_12())
        .pr(theme::s_8())
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_12())
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line_strong())
        .cursor_pointer()
        .when(open, |d| d.bg(theme::wash_strong()))
        .when(!open, |d| {
            d.bg(theme::wash()).hover(|s| s.bg(theme::wash_strong()))
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .when_some(font, Styled::font_family)
                .child(value),
        )
        .child(
            svg()
                .path(Icon::ChevronRight.path())
                .flex_none()
                .size(theme::icon_sm())
                .text_color(theme::text_subtle())
                .with_transformation(gpui::Transformation::rotate(gpui::radians(
                    std::f32::consts::FRAC_PI_2,
                ))),
        )
}

/// Whether `stroke` opens a closed dropdown's list: Alt+Down or F4, as a Windows combo box.
pub fn opens(stroke: &Keystroke) -> bool {
    let mods = stroke.modifiers;
    match stroke.key.as_str() {
        "down" => mods.alt && !mods.control && !mods.shift && !mods.platform,
        "f4" => !mods.modified(),
        _ => false,
    }
}

/// Where the cursor of a list of `count` options goes from `at` on `key` ("up", "down", "home",
/// "end"), staying on the list; `None` for any other key. A closed dropdown's button moves its
/// choice the same way.
pub fn step(at: usize, count: usize, key: &str) -> Option<usize> {
    let last = count.saturating_sub(1);
    match key {
        "up" => Some(at.saturating_sub(1)),
        "down" => Some((at + 1).min(last)),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

/// One option of a [`Dropdown`]: a check in the accent on the chosen one (in bold), a light wash
/// under the pointer, the strong one on the row the arrow keys are on and while pressed. Rows are
/// a menu's height ([`theme::h_ctl_md`]), inset from the list's sides with a menu row's corners.
///
/// Screen readers read it as an option named `label`, selected when chosen, with its place in the
/// list.
#[derive(IntoElement)]
#[must_use]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent states a row may be in"
)]
pub struct DropdownOption {
    id: ElementId,
    label: SharedString,
    content: Option<AnyElement>,
    selected: bool,
    highlighted: bool,
    focused: bool,
    disabled: bool,
    position: Option<(usize, usize)>,
    selector: Option<String>,
    on_click: Option<ClickHandler>,
    refine: StyleRefinement,
}

impl DropdownOption {
    /// An option reading `label`. `id` is also its debug selector unless [`Self::selector`] says
    /// otherwise.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            content: None,
            selected: false,
            highlighted: false,
            focused: false,
            disabled: false,
            position: None,
            selector: None,
            on_click: None,
            refine: StyleRefinement::default(),
        }
    }

    /// The chosen option: checked, in bold, and read as selected.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// The row the arrow keys are on: the strong wash.
    pub fn highlighted(mut self, highlighted: bool) -> Self {
        self.highlighted = highlighted;
        self
    }

    /// The row the arrow keys are on while the list has the keyboard: read as the focused one.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// It can't be chosen now: grey, its check too, and a click does nothing.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Its place in the list: `ix` of `count`.
    pub fn position(mut self, ix: usize, count: usize) -> Self {
        self.position = Some((ix, count));
        self
    }

    /// What the row shows after the check, when it is more than its label (a font's name and a
    /// sample, both in that font); `label` stays its name for screen readers.
    pub fn content(mut self, content: impl IntoElement) -> Self {
        self.content = Some(content.into_any_element());
        self
    }

    /// The debug selector tests find it by, when it isn't the id.
    pub fn selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
        self
    }

    /// What a click runs (choosing the option; the caller closes the list).
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl Styled for DropdownOption {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for DropdownOption {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            id,
            label,
            content,
            selected,
            highlighted,
            focused,
            disabled,
            position,
            selector,
            on_click,
            refine,
        } = self;
        let on_click = on_click.filter(|_| !disabled);
        let selector = selector.unwrap_or_else(|| id.to_string());
        let mut el = div()
            .id(id)
            .debug_selector(move || selector)
            .a11y(Role::ListBoxOption, label.clone())
            .a11y_disabled(disabled)
            .aria_selected(selected)
            .when_some(position, |d, (ix, count)| {
                d.aria_position_in_set(ix).aria_size_of_set(count)
            })
            .when(focused, StatefulInteractiveElement::aria_active_descendant)
            // A fixed height, so a long list scrolls by whole rows.
            .flex_none()
            .h(theme::h_ctl_md())
            .mx(theme::menu_inset())
            .pl(theme::s_8())
            .pr(theme::s_16())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .whitespace_nowrap()
            .when(selected, |d| d.font_weight(theme::FW_STRONG))
            .when(highlighted, |d| d.bg(theme::wash_strong()))
            .map(|d| {
                if disabled {
                    d.text_color(theme::text_disabled())
                } else {
                    d.cursor_pointer()
                        .hover(|s| s.bg(theme::wash()))
                        .active(|s| s.bg(theme::wash_strong()))
                }
            })
            .child(
                // The column is kept on every row, so the labels line up.
                svg()
                    .path(Icon::Check.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(match (selected, disabled) {
                        (true, false) => theme::signal(),
                        (true, true) => theme::text_disabled(),
                        (false, _) => theme::clear(),
                    }),
            )
            .map(|d| match content {
                Some(content) => d.child(content),
                None => d.child(div().min_w_0().truncate().child(label)),
            })
            .when_some(on_click, |d, handler| {
                d.on_click(move |event, window, cx| handler(event, window, cx))
            });
        el.style().refine(&refine);
        el
    }
}

/// The hairline between groups of a [`Dropdown`]'s options ("Any type" and the types).
pub fn dropdown_divider() -> Div {
    div()
        .flex_none()
        .h(gpui::px(1.))
        .my(theme::s_2())
        .mx(theme::s_12())
        .bg(theme::line())
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{Count, aria, click, open};

    fn list(count: &Count) -> impl Fn() -> AnyElement + 'static {
        let count = count.clone();
        move || {
            let count = count.clone();
            Dropdown::new("theme-list", 2)
                .label("Theme")
                .child(
                    DropdownOption::new("theme-light", "Light")
                        .position(0, 2)
                        .selected(true),
                )
                .child(
                    DropdownOption::new("theme-dark", "Dark")
                        .position(1, 2)
                        .highlighted(true)
                        .on_click(move |_, _, _| count.hit()),
                )
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_chooses_the_option(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, list(&count));
        click(cx, "theme-dark");
        assert_eq!(count.get(), 1);
    }

    #[gpui::test]
    fn screen_readers_read_the_options_and_the_chosen_one(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, list(&count));
        let light = aria(cx, "Light");
        assert!(light.contains("\"role\": \"ListBoxOption\""), "{light}");
        assert!(light.contains("\"selected\": true"), "{light}");
        let list = aria(cx, "Theme");
        assert!(list.contains("\"role\": \"ListBox\""), "{list}");
    }

    /// A greyed out option is still read, as disabled, and a click on it does nothing.
    #[gpui::test]
    fn a_disabled_option_cant_be_chosen(cx: &mut TestAppContext) {
        let count = Count::default();
        let clicked = count.clone();
        let cx = open(cx, move || {
            let clicked = clicked.clone();
            Dropdown::new("theme-list", 1)
                .child(
                    DropdownOption::new("theme-dark", "Dark")
                        .disabled(true)
                        .on_click(move |_, _, _| clicked.hit()),
                )
                .into_any_element()
        });
        click(cx, "theme-dark");
        assert_eq!(count.get(), 0);
        let dark = aria(cx, "Dark");
        assert!(dark.contains("\"disabled\": true"), "{dark}");
    }

    /// Options are a menu row's height, whatever they show.
    #[gpui::test]
    fn options_are_a_menu_rows_height(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, list(&count));
        for id in ["theme-light", "theme-dark"] {
            let h = cx.debug_bounds(id).unwrap().size.height;
            assert!(f32::from(h - theme::h_ctl_md()).abs() < 0.5, "{id}: {h:?}");
        }
    }

    #[test]
    fn the_arrows_stay_on_the_list() {
        assert_eq!(step(0, 3, "up"), Some(0));
        assert_eq!(step(0, 3, "down"), Some(1));
        assert_eq!(step(2, 3, "down"), Some(2));
        assert_eq!(step(1, 3, "home"), Some(0));
        assert_eq!(step(0, 3, "end"), Some(2));
        assert_eq!(step(0, 0, "end"), Some(0));
        assert_eq!(step(1, 3, "a"), None);
    }
}
