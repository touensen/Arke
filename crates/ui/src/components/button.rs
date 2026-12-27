// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Text buttons: the small outlined and filled buttons of settings rows, cards and bars, the
//! larger ones of dialogs, the quiet ones of the context bar and the subtle ones of lists.

use gpui::{
    AnyView, App, ClickEvent, Div, ElementId, FocusHandle, Pixels, Rgba, SharedString, Stateful,
    StyleRefinement, Window, div, prelude::*, svg,
};

use super::{ClickHandler, TooltipBuilder};
use crate::a11y::{self, A11yExt as _};
use crate::assets::Icon;
use crate::keynav::KeyStop;
use crate::theme;

/// How a [`Button`] looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Filled with the accent: the action a card or dialog suggests (Install, OK, Connect).
    Primary,
    /// Outlined: every other action (Cancel, Reset, Browse, Remove).
    #[default]
    Standard,
    /// A light grey fill and no outline, darker under the pointer: actions of equal weight that
    /// share the width of a narrow card (the Shelf's Copy and Move).
    Soft,
    /// Muted text and a 12 px icon, no outline or fill until the pointer is on it, then the
    /// strong wash: a small action inside a list or a panel (Cancel and Undo in the operations
    /// list). Always [`theme::h_ctl_xs`] high, whatever its size, with a
    /// small radius ([`theme::r_4`]) and little padding, so a row of them lines up with the text
    /// around it.
    Subtle,
    /// Muted text and a 16 px icon, no outline or fill until the pointer is on it, then a light
    /// wash: an action in a bar that shouldn't compete with what the bar is about (the context
    /// bar's and the Recycle Bin's commands, the welcome guide's Skip).
    Quiet,
    /// [`Self::Quiet`] that turns to the danger color under the pointer: a bar's Delete. A red
    /// label sitting in a bar all the time would draw the eye to the one button you least want
    /// to hit by accident.
    QuietDanger,
    /// Filled in the danger color: the OK of a dialog that deletes or removes.
    Danger,
    /// Outlined in the danger color: opens something destructive without shouting next to the
    /// other cards ("Remove Arke from this PC").
    DangerOutline,
}

impl ButtonVariant {
    /// Whether the button is filled (its text is in the color drawn on the accent).
    const fn filled(self) -> bool {
        matches!(self, Self::Primary | Self::Danger)
    }
}

/// How big a [`Button`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    /// [`theme::h_ctl_sm`] high with 12 px text: buttons in settings rows, cards and bars.
    #[default]
    Small,
    /// [`theme::h_ctl`] high (a text box's height) with 14 px text: a dialog's buttons, an empty
    /// state's.
    Regular,
}

/// A text button, with an optional icon before the text.
///
/// The common case is `Button::new(id, label).on_click(...)`: a small outlined button, as in the
/// settings rows. Screen readers read it as a button named by its text. An icon alone is an
/// [`super::IconButton`].
///
/// Every variant has the same states: a wash under the pointer and the strong one while pressed
/// (a filled one takes [`theme::accent_hover`] and [`theme::accent_pressed`], or the danger
/// color's), gray when disabled ([`theme::fill_disabled`] for a filled one), and the keyboard
/// ring ([`theme::focus_ring`]) while it has the focus from the keyboard.
#[derive(IntoElement)]
#[must_use]
pub struct Button {
    id: ElementId,
    label: SharedString,
    lead: Option<Lead>,
    variant: ButtonVariant,
    size: ButtonSize,
    disabled: bool,
    key_stop: bool,
    focus: Option<FocusHandle>,
    in_row: bool,
    selector: Option<String>,
    on_click: Option<ClickHandler>,
    tooltip: Option<TooltipBuilder>,
    refine: StyleRefinement,
}

impl Button {
    /// A button reading `label`. `id` is its element id, and the debug selector tests find it by.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            lead: None,
            variant: ButtonVariant::default(),
            size: ButtonSize::default(),
            disabled: false,
            key_stop: false,
            focus: None,
            in_row: false,
            selector: None,
            on_click: None,
            tooltip: None,
            refine: StyleRefinement::default(),
        }
    }

    /// How it looks (outlined by default).
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// How big it is (small by default).
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// An icon before the text.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.lead = Some(Lead::Icon(icon));
        self
    }

    /// The UAC shield before the text: what the button runs asks for administrator permission,
    /// as Windows marks such buttons ([`uac_shield`]).
    pub fn uac_shield(mut self) -> Self {
        self.lead = Some(Lead::UacShield);
        self
    }

    /// Greyed out and inert: no hover, no click, not a Tab stop, and read as unavailable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A stop of the page's Tab order ([`crate::keynav`]): Space and Enter press it, and a ring
    /// shows when it has the keyboard. Settings pages and their dialogs use this.
    pub fn key_stop(mut self) -> Self {
        self.key_stop = true;
        self
    }

    /// Uses `focus` as its focus handle, so the caller can give it the keyboard (a dialog that
    /// opens with the keyboard on its action). While disabled it keeps the keyboard it has, but
    /// Tab passes it by.
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Sits in a settings row: screen readers read the row's title with the text ("What's new,
    /// View"), as the text alone doesn't say what it acts on (see
    /// [`crate::a11y::A11yExt::a11y_row_button`]).
    pub fn in_row(mut self) -> Self {
        self.in_row = true;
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

    /// A [`ButtonVariant::Subtle`] button's padding before its icon: a row of them lines its
    /// icons up with what is above when it starts this much further left.
    pub fn subtle_padding() -> Pixels {
        theme::s_6()
    }

    /// The button as the `div` it draws, for what the app adds itself (a tooltip below it, a
    /// toolbar's key handling). A click handler added to it runs even while disabled.
    pub fn into_div(self) -> Stateful<Div> {
        let Self {
            id,
            label,
            lead,
            variant: style,
            size,
            disabled,
            key_stop,
            focus,
            in_row,
            selector,
            on_click,
            tooltip,
            refine,
        } = self;
        let enabled = !disabled;
        let selector = selector.unwrap_or_else(|| id.to_string());
        let look = Look::of(style, size, disabled);
        // The icon lights up with the text under the pointer.
        let icon = match lead {
            Some(Lead::Icon(icon)) => Some(icon),
            _ => None,
        };
        let uac = lead == Some(Lead::UacShield);
        let group = icon.map(|_| SharedString::from(format!("button-{selector}")));
        let mut el = div().id(id).debug_selector(move || selector);
        el = if in_row {
            // One node edit per element (see `a11y`): the row's name and the disabled state in one.
            let text = label.clone();
            el.a11y_button(label.clone()).a11y_node(move |node| {
                a11y::name_row_button(node, &text);
                if disabled {
                    node.set_disabled();
                }
            })
        } else {
            el.a11y_button(label.clone()).a11y_disabled(disabled)
        };
        // A little less room before an icon, so the icon and the text look centered; a subtle
        // button's padding is small already.
        let pad = if lead.is_some() && style != ButtonVariant::Subtle {
            look.pad - theme::s_4()
        } else {
            look.pad
        };
        let mut el = el
            .when(key_stop && enabled, KeyStop::key_stop)
            // Disabled with the keyboard on it (a Fix that starts a prompt): it keeps the
            // keyboard, out of Tab's way, rather than leaving nothing focused (#795).
            .when(key_stop && !enabled, |d| d.tab_index(0).tab_stop(false))
            // GPUI makes its own handles Tab stops each frame, not a caller's: the same here.
            // Disabled, it still holds the keyboard it has (out of Tab's way), as above.
            .when_some(focus, |d, focus| {
                d.track_focus(&focus.tab_stop(key_stop && enabled))
            })
            .when_some(group.clone(), InteractiveElement::group)
            .h(look.height)
            .px(pad)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(look.gap)
            .rounded(look.radius)
            .whitespace_nowrap()
            .text_size(look.text_size)
            .text_color(look.text)
            .focus_visible(|s| s.shadow(theme::focus_ring()))
            .map(|d| match (style, enabled) {
                // A filled button that can't be used turns gray rather than fading: a faded
                // accent lets Mica show through and still reads as the one to press.
                (ButtonVariant::Primary | ButtonVariant::Danger, false) => {
                    d.bg(theme::fill_disabled())
                }
                (ButtonVariant::Primary, true) => d.bg(theme::signal()),
                (ButtonVariant::Danger, true) => d.bg(theme::danger()),
                (ButtonVariant::Standard, true) => d.border_1().border_color(theme::line_strong()),
                (ButtonVariant::DangerOutline, true) => d.border_1().border_color(theme::danger()),
                // An outline that can't be used keeps its shape, fainter.
                (ButtonVariant::Standard | ButtonVariant::DangerOutline, false) => {
                    d.border_1().border_color(theme::line())
                }
                (ButtonVariant::Soft, _) => d.bg(theme::wash()),
                (ButtonVariant::Subtle | ButtonVariant::Quiet | ButtonVariant::QuietDanger, _) => d,
            })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(look.hover).text_color(look.hover_text))
                    .active(move |s| s.bg(look.pressed))
                    .when_some(on_click, |d, handler| {
                        d.on_click(move |event, window, cx| handler(event, window, cx))
                    })
            })
            .children(icon.map(|icon| {
                svg()
                    .path(icon.path())
                    .flex_none()
                    .size(look.icon_size)
                    .text_color(look.icon_color)
                    .when_some(group.filter(|_| enabled && !style.filled()), |s, group| {
                        s.group_hover(group, move |s| s.text_color(look.hover_text))
                    })
            }))
            .when(uac, |d| d.child(uac_shield(look.icon_size)))
            .child(div().min_w_0().truncate().child(label))
            .when_some(tooltip, |d, build| {
                d.tooltip(move |window, cx| build(window, cx))
            });
        el.style().refine(&refine);
        el
    }
}

/// The UAC shield, `size` square: its blue and gold quarters on a light edge, so it stays
/// readable on an accent fill as on the card. Its colors are Windows', the same in every theme.
pub fn uac_shield(size: Pixels) -> impl IntoElement {
    let layer = |icon: Icon, color: Rgba| {
        svg()
            .absolute()
            .inset_0()
            .size(size)
            .path(icon.path())
            .text_color(color)
    };
    div()
        .relative()
        .flex_none()
        .size(size)
        .child(layer(Icon::UacShieldBase, theme::uac_edge()))
        .child(layer(Icon::UacShieldBlue, theme::uac_blue()))
        .child(layer(Icon::UacShieldGold, theme::uac_gold()))
}

/// What a [`Button`] shows before its text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lead {
    /// An icon in the text's color.
    Icon(Icon),
    /// The UAC shield, in its own colors.
    UacShield,
}

/// What a [`Button`] looks like, from its variant, size and state.
#[derive(Clone, Copy)]
struct Look {
    height: Pixels,
    /// Padding at each end.
    pad: Pixels,
    text_size: Pixels,
    radius: Pixels,
    /// Between the icon and the text.
    gap: Pixels,
    icon_size: Pixels,
    /// The text's color at rest, and under the pointer.
    text: Rgba,
    hover_text: Rgba,
    /// The icon's color at rest (it takes `hover_text` under the pointer).
    icon_color: Rgba,
    /// The fill under the pointer, and while pressed.
    hover: Rgba,
    pressed: Rgba,
}

impl Look {
    fn of(style: ButtonVariant, size: ButtonSize, disabled: bool) -> Self {
        let subtle = style == ButtonVariant::Subtle;
        let (height, pad, text_size) = match (subtle, size) {
            (true, _) => (theme::h_ctl_xs(), Button::subtle_padding(), theme::fs_12()),
            (false, ButtonSize::Small) => (theme::h_ctl_sm(), theme::s_12(), theme::fs_12()),
            (false, ButtonSize::Regular) => (theme::h_ctl(), theme::s_16(), theme::fs_14()),
        };
        let (radius, gap, icon_size) = if subtle {
            (theme::r_4(), theme::s_4(), theme::icon_sm())
        } else {
            (theme::r_8(), theme::s_6(), theme::icon())
        };
        let (text, hover_text) = match style {
            _ if disabled && style.filled() => {
                (theme::text_on_disabled(), theme::text_on_disabled())
            }
            _ if disabled => (theme::text_disabled(), theme::text_disabled()),
            ButtonVariant::Primary | ButtonVariant::Danger => {
                (theme::on_signal(), theme::on_signal())
            }
            ButtonVariant::Standard | ButtonVariant::Soft => (theme::text(), theme::text()),
            ButtonVariant::DangerOutline => (theme::danger(), theme::danger()),
            ButtonVariant::Subtle | ButtonVariant::Quiet => (theme::text_muted(), theme::text()),
            ButtonVariant::QuietDanger => (theme::text_muted(), theme::danger()),
        };
        // Beside text in the text color, an icon sits a step quieter, as in menus.
        let icon_color =
            if !disabled && matches!(style, ButtonVariant::Standard | ButtonVariant::Soft) {
                theme::text_muted()
            } else {
                text
            };
        let (hover, pressed) = match style {
            ButtonVariant::Primary => (theme::accent_hover(), theme::accent_pressed()),
            ButtonVariant::Danger => (theme::danger_hover(), theme::danger_pressed()),
            ButtonVariant::Standard | ButtonVariant::Quiet | ButtonVariant::QuietDanger => {
                (theme::wash(), theme::wash_strong())
            }
            // They hover at the strong wash already: pressing keeps it.
            ButtonVariant::Subtle | ButtonVariant::Soft => {
                (theme::wash_strong(), theme::wash_strong())
            }
            ButtonVariant::DangerOutline => (theme::danger_surface(), theme::danger_surface()),
        };
        Self {
            height,
            pad,
            text_size,
            radius,
            gap,
            icon_size,
            text,
            hover_text,
            icon_color,
            hover,
            pressed,
        }
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.into_div()
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{Count, aria, click, open, tab_and_press};

    fn counted(count: &Count, disabled: bool) -> impl Fn() -> gpui::AnyElement + 'static {
        let count = count.clone();
        move || {
            let count = count.clone();
            Button::new("save", "Save")
                .disabled(disabled)
                .key_stop()
                .on_click(move |_, _, _| count.hit())
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_runs_the_handler(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, false));
        click(cx, "save");
        assert_eq!(count.get(), 1);
    }

    #[gpui::test]
    fn a_disabled_button_ignores_clicks_and_keys(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, true));
        click(cx, "save");
        tab_and_press(cx, "space");
        assert_eq!(count.get(), 0);
    }

    #[gpui::test]
    fn space_and_enter_press_a_key_stop(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, false));
        tab_and_press(cx, "space");
        assert_eq!(count.get(), 1);
        tab_and_press(cx, "enter");
        assert_eq!(count.get(), 2);
    }

    #[gpui::test]
    fn screen_readers_read_a_button_by_its_text(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            Button::new("ok", "Connect")
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Regular)
                .into_any_element()
        });
        assert!(aria(cx, "Connect").contains("\"role\": \"Button\""));
    }

    #[gpui::test]
    fn a_row_button_is_read_with_the_row_title(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            gpui::div()
                .child(crate::a11y::label_scope("What's new".into()))
                .child(Button::new("view", "View").in_row())
                .child(crate::a11y::end_label_scope())
                .into_any_element()
        });
        assert!(aria(cx, "What's new, View").contains("\"role\": \"Button\""));
    }

    fn near(a: Pixels, b: Pixels) -> bool {
        f32::from(a - b).abs() < 0.5
    }

    /// Every variant is its size's height whatever it shows (an outline or none, an icon, enabled
    /// or not), a subtle button is always the extra-small height, an icon button is a square of
    /// its size, and a text box is as high as a dialog's buttons.
    #[gpui::test]
    fn buttons_of_a_size_line_up(cx: &mut TestAppContext) {
        use crate::components::{IconButton, IconButtonSize, field_frame};
        let cx = open(cx, || {
            let labelled = |id: &'static str, variant: ButtonVariant| {
                Button::new(id, "Label").variant(variant)
            };
            gpui::div()
                .flex()
                .flex_col()
                .items_start()
                .child(labelled("primary", ButtonVariant::Primary))
                .child(labelled("standard", ButtonVariant::Standard).icon(Icon::Copy))
                .child(labelled("quiet", ButtonVariant::QuietDanger).icon(Icon::Copy))
                .child(labelled("disabled", ButtonVariant::Primary).disabled(true))
                .child(labelled("regular", ButtonVariant::Standard).size(ButtonSize::Regular))
                .child(
                    labelled("subtle", ButtonVariant::Subtle)
                        .icon(Icon::Copy)
                        .size(ButtonSize::Regular),
                )
                .child(
                    IconButton::new("icon", Icon::More, "More")
                        .size(IconButtonSize::Medium)
                        .quiet(),
                )
                .child(IconButton::new("compact", Icon::More, "More").size(IconButtonSize::Compact))
                .child(
                    field_frame(false)
                        .w(theme::scaled_px(100.))
                        .debug_selector(|| "field".to_owned()),
                )
                .into_any_element()
        });
        let bounds = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} is drawn"))
        };
        for id in ["primary", "standard", "quiet", "disabled"] {
            let h = bounds(cx, id).size.height;
            assert!(near(h, theme::h_ctl_sm()), "{id}: {h:?}");
        }
        let regular = bounds(cx, "regular").size.height;
        assert!(near(regular, theme::h_ctl()), "{regular:?}");
        let field = bounds(cx, "field").size.height;
        assert!(near(field, regular), "{field:?} / {regular:?}");
        let subtle = bounds(cx, "subtle").size.height;
        assert!(near(subtle, theme::h_ctl_xs()), "{subtle:?}");
        for (id, side) in [("icon", theme::h_ctl_sm()), ("compact", theme::h_ctl_xs())] {
            let square = bounds(cx, id).size;
            assert!(
                near(square.width, side) && near(square.height, side),
                "{id}: {square:?}"
            );
        }
    }
}
