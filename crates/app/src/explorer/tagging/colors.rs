// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The colors a tag can have, as a row of swatches: the set, and one of the user's own from a
//! strip of hues.

use std::rc::Rc;

use arke_core::tags::TagColor;
use gpui::{App, FocusHandle, KeyDownEvent, Pixels, Window, div, prelude::*};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::components::{hue_strip, hues, swatch_dot, swatch_ring};
use crate::keynav::KeyStop as _;
use crate::settings::Accent;
use crate::theme;

/// What a click on the row asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// This color.
    Color(TagColor),
    /// The strip of hues, or away with it.
    Hues,
}

pub(crate) type OnPick = Rc<dyn Fn(Pick, &mut Window, &mut App)>;

/// How large a swatch is: nine of them side by side in the list's width.
fn dot() -> Pixels {
    theme::s_16()
}

fn custom_look(rgb: u32) -> gpui::Rgba {
    theme::tag(TagColor::Custom(rgb))
}

/// What a color is called.
pub(in crate::explorer) fn color_name(color: TagColor) -> String {
    match color {
        TagColor::Red => t!("accent.red"),
        TagColor::Orange => t!("tag.orange"),
        TagColor::Yellow => t!("tag.yellow"),
        TagColor::Green => t!("accent.green"),
        TagColor::Teal => t!("accent.teal"),
        TagColor::Blue => t!("accent.blue"),
        TagColor::Purple => t!("accent.purple"),
        TagColor::Gray => t!("tag.gray"),
        TagColor::Custom(rgb) => return Accent::hex(rgb),
    }
    .into_owned()
}

/// The swatches with `picked` ringed, and the strip of hues under them while `strip`. `focus`:
/// one Tab stop, along which the arrows pick (not in a menu, whose keys are its own).
pub(crate) fn color_row(
    picked: TagColor,
    strip: bool,
    focus: Option<&FocusHandle>,
    window: &Window,
    pick: &OnPick,
) -> impl IntoElement + use<> {
    let own = matches!(picked, TagColor::Custom(_));
    let held = focus.is_some_and(|focus| focus.is_focused(window));
    let swatches = TagColor::SET.into_iter().enumerate().map(|(ix, color)| {
        let on_pick = Rc::clone(pick);
        let name = color_name(color);
        let el = swatch_dot(dot(), theme::tag(color))
            .id(("tag-color", ix))
            .debug_selector(move || format!("tag-color-{ix}"))
            .a11y_lazy(gpui::Role::RadioButton, || name.clone())
            .aria_toggled(crate::a11y::toggled(color == picked))
            .when(
                held && color == picked,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .tooltip(crate::workspace::tooltip(name))
            .on_click(move |_, window, cx| on_pick(Pick::Color(color), window, cx));
        swatch_ring(color == picked, el.into_any_element())
    });
    let on_pick = Rc::clone(pick);
    let on_expand = Rc::clone(pick);
    let custom = swatch_dot(dot(), hues(custom_look))
        .id("tag-color-custom")
        .debug_selector(|| "tag-color-custom".to_owned())
        .a11y_button(t!("settings.custom"))
        .aria_expanded(strip)
        .a11y_on_expand(move |want, window, cx| {
            if want != strip {
                on_expand(Pick::Hues, window, cx);
            }
        })
        .tooltip(crate::workspace::tooltip(t!("settings.custom")))
        .on_click(move |_, window, cx| on_pick(Pick::Hues, window, cx));
    let row = div()
        .id("tag-colors")
        .a11y(gpui::Role::RadioGroup, t!("tag.color"))
        .flex()
        .justify_between()
        .rounded(theme::r_8())
        .when_some(focus, |d, focus| {
            let on_pick = Rc::clone(pick);
            d.track_focus(focus)
                .key_stop()
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if let Some(color) = step(picked, &event.keystroke) {
                        cx.stop_propagation();
                        on_pick(Pick::Color(color), window, cx);
                    }
                })
        })
        .children(swatches)
        .child(swatch_ring(own, custom.into_any_element()));
    let on_pick = Rc::clone(pick);
    div()
        .flex()
        .flex_col()
        .gap(theme::s_6())
        .child(row)
        .when(strip, |d| {
            d.child(
                hue_strip("tag-hue", custom_look, move |rgb, window, cx| {
                    on_pick(Pick::Color(TagColor::Custom(rgb)), window, cx);
                })
                .debug_selector(|| "tag-hues".to_owned())
                .mx(theme::s_4()),
            )
        })
}

/// The color of the set an arrow key goes to from `at`.
fn step(at: TagColor, key: &gpui::Keystroke) -> Option<TagColor> {
    if key.modifiers.modified() {
        return None;
    }
    let count = TagColor::SET.len();
    let now = TagColor::SET.iter().position(|color| *color == at);
    let to = match key.key.as_str() {
        "right" | "down" => now.map_or(0, |ix| (ix + 1) % count),
        "left" | "up" => now.map_or(count - 1, |ix| (ix + count - 1) % count),
        _ => return None,
    };
    TagColor::SET.get(to).copied()
}
