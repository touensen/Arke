// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The picture tiles of the theme choice, the accent's round swatches, and the radio group they
//! sit in, which the welcome page's choices sit in too (`welcome/page.rs`).

use std::borrow::Cow;
use std::rc::Rc;

use gpui::{AnyElement, App, FocusHandle, div, prelude::*, px};

use super::rows::set;
use crate::a11y::A11yExt as _;
use crate::components::{SWATCH_RING, swatch_dot, swatch_ring};
use crate::keynav::{KeyStop as _, step_around};
use crate::settings::{DarkShade, Settings, ThemeMode};
use crate::theme;

/// Colors of a preview tile's mini window.
#[derive(Clone, Copy)]
pub(in crate::workspace) struct TileLook {
    pub(in crate::workspace) frame: gpui::Rgba,
    pub(in crate::workspace) paper: gpui::Rgba,
    /// Selected row label.
    ink: gpui::Rgba,
    /// Sidebar and secondary lines.
    pub(in crate::workspace) faint: gpui::Rgba,
    accent: gpui::Rgba,
}

impl TileLook {
    /// The light theme (`None`) or a dark one, whatever the current one is.
    pub(in crate::workspace) fn mode(dark: Option<DarkShade>) -> Self {
        let look = theme::mode_preview(dark.map(crate::workspace::look::dark_style));
        Self {
            frame: look.frame,
            paper: look.paper,
            ink: look.ink,
            faint: look.ink_faint,
            accent: look.accent,
        }
    }
}

/// Theme tiles: preview area width and height.
pub(super) const THEME_TILE: (f32, f32) = (120., 80.);

/// A mini window (frame, sidebar, paper with a selected row, text lines and an on switch),
/// `width` wide and as tall as the tile's preview area.
pub(super) fn mini_window(look: TileLook, width: f32) -> gpui::Div {
    let bar = |width: f32, color: gpui::Rgba| {
        div()
            .h(crate::theme::scaled_px(3.))
            .w(px(width))
            .rounded(theme::R_FULL)
            .bg(color)
    };
    div()
        .w(px(width))
        .h_full()
        .flex_none()
        .p(theme::s_6())
        .flex()
        .gap(theme::s_6())
        .bg(look.frame)
        // Sidebar.
        .child(
            div()
                .w(crate::theme::scaled_px(20.))
                .pt(theme::s_4())
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .child(bar(18., look.faint))
                .child(bar(13., look.faint))
                .child(bar(16., look.faint)),
        )
        // Paper: selected row, two text lines, and an on switch in the corner.
        .child(
            div()
                .flex_1()
                .p(theme::s_6())
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .rounded(theme::r_4())
                .bg(look.paper)
                // Selected row: the accent wash, as in the file list.
                .child(
                    div()
                        .flex()
                        .px(theme::s_4())
                        .py(theme::s_2())
                        .rounded(theme::r_4())
                        .bg(gpui::Rgba {
                            a: 0.2,
                            ..look.accent
                        })
                        .child(bar(34., look.ink)),
                )
                .child(bar(42., look.faint))
                .child(bar(28., look.faint))
                .child(
                    div().flex().justify_end().child(
                        div()
                            .w(crate::theme::scaled_px(16.))
                            .h(crate::theme::scaled_px(8.))
                            .rounded(theme::R_FULL)
                            .bg(look.accent),
                    ),
                ),
        )
}

/// What picking a tile sets, shared by its click and the arrow keys of its group; whether it is
/// read as focused (its group has the focus and it is the picked one); whether it shows the
/// ring (that, by keyboard).
pub(super) type Pick = (Apply, bool, bool);

/// Sets what a tile stands for.
pub(super) type Apply = Rc<dyn Fn(&mut Settings)>;

/// Whether a tile group has the focus, and whether by keyboard.
pub(in crate::workspace) type Held = (bool, bool);

/// What picking a tile does, when it is not a setting of its own (the welcome page's choices, held
/// until Get started).
pub(in crate::workspace) type OnPick = Rc<dyn Fn(&mut App)>;

/// [`Pick`] for a tile setting `apply`, picked or not, in a group `held` as given.
pub(super) fn pick(
    apply: impl Fn(&mut Settings) + 'static,
    (focused, keys): Held,
    selected: bool,
) -> Pick {
    (Rc::new(apply), focused && selected, keys && selected)
}

/// Tiles of one choice (theme, accent, tint), as a Windows radio group: one tab stop, the arrows
/// pick the previous or next tile (round from the last to the first), Home and End the first and
/// last, and a screen reader reads the picked tile as focused (#322).
pub(super) fn radio_group(
    id: &'static str,
    label: Cow<'static, str>,
    focus: &FocusHandle,
    picks: Vec<Apply>,
    selected: Option<usize>,
    tiles: Vec<AnyElement>,
) -> gpui::Stateful<gpui::Div> {
    let picks = picks
        .into_iter()
        .map(|apply| -> OnPick { Rc::new(move |cx: &mut App| set(cx, |s| apply(s))) })
        .collect();
    radio_group_with(id, label, focus, picks, selected, tiles)
}

/// [`radio_group`] whose tiles do `picks` instead of setting a setting each.
pub(in crate::workspace) fn radio_group_with(
    id: &'static str,
    label: Cow<'static, str>,
    focus: &FocusHandle,
    picks: Vec<OnPick>,
    selected: Option<usize>,
    tiles: Vec<AnyElement>,
) -> gpui::Stateful<gpui::Div> {
    let count = picks.len();
    div()
        .id(id)
        .a11y(gpui::Role::RadioGroup, label.into_owned())
        .track_focus(focus)
        .key_stop_plain()
        .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
            if event.keystroke.modifiers.modified() || count == 0 {
                return;
            }
            let at = selected.unwrap_or(0);
            let to = match event.keystroke.key.as_str() {
                // None picked yet (a custom color): the first.
                "left" | "up" | "right" | "down" if selected.is_none() => 0,
                "left" | "up" => step_around(Some(at), count, false),
                "right" | "down" => step_around(Some(at), count, true),
                "home" => 0,
                "end" => count - 1,
                _ => return,
            };
            cx.stop_propagation();
            picks[to](cx);
        })
        .flex()
        .flex_wrap()
        .gap(theme::s_8())
        .children(tiles)
}

/// Tile shared by the theme, accent and tint options: `preview` on top (`size` is its width and
/// height), the label below, an accent border when selected.
fn tile(
    id: (&'static str, usize),
    label: String,
    selected: bool,
    size: (f32, f32),
    preview: AnyElement,
    (apply, claim, ring): &Pick,
) -> AnyElement {
    let apply = Rc::clone(apply);
    let on_pick: OnPick = Rc::new(move |cx: &mut App| {
        let apply = Rc::clone(&apply);
        set(cx, move |s| apply(s));
    });
    tile_with(id, label, selected, size, preview, (*claim, *ring), on_pick)
}

/// [`tile`] that does `on_pick` when picked; `(claim, ring)`: read as focused, and showing the
/// keyboard ring (see [`Pick`]).
fn tile_with(
    id: (&'static str, usize),
    label: String,
    selected: bool,
    (width, height): (f32, f32),
    preview: AnyElement,
    (claim, ring): (bool, bool),
    on_pick: OnPick,
) -> AnyElement {
    let tile = div()
        .id(id)
        .debug_selector(move || format!("{}-{}", id.0, id.1))
        .a11y_lazy(gpui::Role::RadioButton, || label.clone())
        .aria_toggled(crate::a11y::toggled(selected))
        .when(
            claim,
            gpui::StatefulInteractiveElement::aria_active_descendant,
        )
        .w(px(width))
        .flex()
        .flex_col()
        .rounded(theme::r_8())
        .border_2()
        .overflow_hidden()
        .cursor_pointer()
        .when(selected, |d| d.border_color(theme::signal()))
        .when(!selected, |d| {
            d.border_color(theme::line())
                .hover(|s| s.border_color(theme::line_strong()))
        })
        .child(div().h(px(height)).flex().overflow_hidden().child(preview))
        .child(
            div()
                .h(theme::h_ctl_sm())
                .px(theme::s_6())
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::fs_12())
                .when(selected, |d| d.font_weight(theme::FW_STRONG))
                .when(!selected, |d| d.text_color(theme::text_muted()))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(label),
                ),
        )
        .on_click(move |_, _, cx| on_pick(cx));
    // The keyboard ring: outside the tile, whose preview covers its inside, and in the text color,
    // as the accent already marks the picked tile. The frame is always there (clear when not
    // shown) and its room is taken back with a negative margin, so nothing moves.
    let room = px(4.);
    div()
        .m(-room)
        .p(px(2.))
        .rounded(theme::r_8() + room)
        .border_2()
        .border_color(if ring { theme::text() } else { theme::clear() })
        .child(tile)
        .into_any_element()
}

/// Settings › Appearance's theme tiles: Light, Dark and System. Which dark theme Dark and System
/// use is a line of its own under them (`appearance::dark_style`), and the tiles show it.
pub(super) fn mode_tiles(
    s: &Settings,
    focus: &FocusHandle,
    held: Held,
    (width, height): (f32, f32),
) -> AnyElement {
    let window = |dark: Option<DarkShade>| mini_window(TileLook::mode(dark), width);
    // The dark half shows the right side of the same window, so the two halves line up.
    let half = width / 2.;
    let system = div()
        .flex()
        .child(
            div()
                .w(px(half))
                .h_full()
                .overflow_hidden()
                .child(window(None)),
        )
        .child(
            div()
                .w(px(half))
                .h_full()
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(-half))
                        .child(window(Some(s.dark_shade))),
                ),
        )
        .into_any_element();
    let options = [
        (
            ThemeMode::Light,
            t!("settings.theme_light"),
            window(None).into_any_element(),
        ),
        (
            ThemeMode::Dark,
            t!("settings.theme_dark"),
            window(Some(s.dark_shade)).into_any_element(),
        ),
        (ThemeMode::System, t!("settings.theme_system"), system),
    ];
    let mut picks = Vec::new();
    let mut at = None;
    let tiles = options
        .into_iter()
        .enumerate()
        .map(|(ix, (mode, label, preview))| {
            let selected = s.theme == mode;
            if selected {
                at = Some(ix);
            }
            let pick = pick(move |st| st.theme = mode, held, selected);
            picks.push(Rc::clone(&pick.0));
            tile(
                ("theme", ix),
                label.into_owned(),
                selected,
                (width, height),
                preview,
                &pick,
            )
        })
        .collect();
    radio_group("theme-tiles", t!("settings.theme"), focus, picks, at, tiles).into_any_element()
}

/// A swatch's width and height.
pub(super) fn swatch_size() -> gpui::Pixels {
    theme::scaled_px(26.)
}

/// A round swatch of a color choice (the accent's): `fill` inside a hairline, the picked one
/// ringed. Its name is its tooltip and what a screen reader reads; while its group has the
/// keyboard the picked one is read as focused, and by keyboard it shows a second ring outside.
pub(super) fn swatch(
    id: (&'static str, usize),
    label: String,
    selected: bool,
    fill: gpui::Background,
    (apply, claim, ring): &Pick,
) -> AnyElement {
    let apply = Rc::clone(apply);
    let dot = swatch_dot(swatch_size(), fill)
        .id(id)
        .debug_selector(move || format!("{}-{}", id.0, id.1))
        .a11y_lazy(gpui::Role::RadioButton, || label.clone())
        .aria_toggled(crate::a11y::toggled(selected))
        .when(
            *claim,
            gpui::StatefulInteractiveElement::aria_active_descendant,
        )
        .tooltip(crate::workspace::tooltip(label))
        .on_click(move |_, _, cx| {
            let apply = Rc::clone(&apply);
            set(cx, move |s| apply(s));
        });
    // The keyboard's ring outside the picked one's, its room taken back with a negative margin
    // as the tiles' is, so nothing moves.
    let room = px(2. * SWATCH_RING);
    div()
        .flex_none()
        .m(-room)
        .p(px(SWATCH_RING))
        .rounded(theme::R_FULL)
        .border_2()
        .border_color(if *ring { theme::text() } else { theme::clear() })
        .child(swatch_ring(selected, dot.into_any_element()))
        .into_any_element()
}
