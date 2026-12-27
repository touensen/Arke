// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Appearance: the theme (three tiles and the dark style under them), the accent's
//! swatches, the window background (material and tint in one card) and the background image,
//! then the font, the interface's size and the list's density. The page's own state is the
//! accent and image boxes, the image's thumbnail and the installed fonts.

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable as _, SharedString,
    Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::rows::{
    OptionFont, Ui, card, choice, choice_with, expander, readable, row, row_over, set, sub_row,
    sub_row_with, text_button,
};
use super::tiles::{Held, THEME_TILE, mode_tiles, pick, radio_group, swatch, swatch_size};
use super::{Browse, Page, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop as _;
use crate::settings::{
    Accent, DarkShade, Density, FileIcons, Material, Settings, SettingsStore, ThemeMode, Tint,
};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::chosen_accent;

/// Whether a tile group has the focus, and by keyboard (the picked tile shows the ring).
fn held(focus: &FocusHandle, window: &Window) -> Held {
    let focused = focus.is_focused(window);
    (focused, focused && window.last_input_was_keyboard())
}

/// The custom accent's hue strip and code are open (in `SettingsPanel::expanded`).
pub(super) const CUSTOM: &str = "accent-custom";

/// Whether `accent` is a color of the user's own rather than one of the swatches: the hue strip
/// and code are open from the start then.
pub(super) fn custom_accent(accent: Accent) -> bool {
    matches!(
        accent,
        Accent::Color(color) if !theme::ACCENT_PRESETS.iter().any(|&(_, preset)| preset == color)
    )
}

/// Theme: Light, Dark or System as tiles; which dark theme they use is the line under them.
pub(super) fn theme(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let focus = &p.panel.radios[0];
    row_over(
        Icon::Theme,
        t!("settings.theme"),
        None,
        None,
        mode_tiles(p.s, focus, held(focus, p.window), THEME_TILE),
    )
}

/// The dark themes: near-black, the gray of Arke 0.4, and pure black.
pub(super) fn dark_style_options() -> [(DarkShade, Cow<'static, str>); 3] {
    [
        (DarkShade::Black, t!("settings.theme_dark")),
        (DarkShade::Gray, t!("settings.theme_gray")),
        (DarkShade::Pure, t!("settings.theme_pure_black")),
    ]
}

/// Which dark theme Dark and System use. It can be picked with Light too (for System later), and
/// then says when it applies; pure black says what it leaves out.
pub(super) fn dark_style(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let note = if p.s.theme == ThemeMode::Light {
        Some(t!("settings.dark_style_note"))
    } else {
        (p.s.dark_shade == DarkShade::Pure).then(|| t!("settings.pure_black_note"))
    };
    sub_row_with(
        t!("settings.dark_style"),
        note,
        choice(
            "dark-style",
            &dark_style_options(),
            p.s.dark_shade,
            |st, v| st.dark_shade = v,
            p.ui,
        ),
    )
}

pub(super) fn file_icons_options() -> [(FileIcons, Cow<'static, str>); 2] {
    [
        (FileIcons::Arke, Cow::Borrowed("Arke")),
        (FileIcons::System, t!("settings.file_icons_system")),
    ]
}

/// Whose icons files, folders and drives have (#500).
pub(super) fn file_icons(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Folder,
        t!("settings.file_icons"),
        Some(t!("settings.file_icons_desc")),
        choice(
            "file-icons",
            &file_icons_options(),
            p.s.file_icons,
            |st, v| st.file_icons = v,
            p.ui,
        ),
    )
}

/// The materials of the sidebar and the top bar (Windows 11 only).
pub(super) fn material_options() -> [(Material, Cow<'static, str>); 4] {
    [
        (Material::Mica, t!("material.mica")),
        (Material::MicaAlt, t!("material.mica_alt")),
        (Material::Acrylic, t!("material.acrylic")),
        (Material::Solid, t!("material.solid")),
    ]
}

/// Whether the material is shown: on Windows 11 only. Without it the tint is the card's own row.
pub(super) fn material_shown(_: &Page<'_>) -> bool {
    theme::mica_available()
}

/// The window background card: the material of the sidebar and the top bar, with the tint as the
/// line under it (`registry.rs`).
pub(super) fn material(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Window,
        t!("settings.backdrop"),
        Some(t!("settings.backdrop_desc")),
        choice(
            "material",
            &material_options(),
            p.s.material,
            |st, v| st.material = v,
            p.ui,
        ),
    )
}

/// The background tint: the line under the material, or the card's own row where there is no
/// material (Windows 10).
pub(super) fn tint(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let control = choice(
        "tint",
        &tint_options(p.s.tint),
        p.s.tint,
        |st, v| st.tint = v,
        p.ui,
    );
    if material_shown(p) {
        sub_row(t!("settings.tint"), control)
    } else {
        card(
            Icon::Window,
            t!("settings.tint"),
            Some(t!("settings.tint_desc")),
            control,
        )
    }
}

/// The tints: none, the accent's, the file list's, a white file list, and each swatch color; a color set some other
/// way (the settings file) is listed too, so the current one always is.
pub(super) fn tint_options(current: Tint) -> Vec<(Tint, Cow<'static, str>)> {
    let mut options = vec![
        (Tint::None, t!("tint.none")),
        (Tint::Accent, t!("tint.accent")),
        // The sidebar and top bar as the file list, for whoever reads best on it (#576).
        (Tint::Paper, t!("tint.paper")),
        // The files area in pure white in the light theme, for whoever finds the near-white
        // over the material gray.
        (Tint::White, t!("tint.white")),
    ];
    options.extend(
        theme::ACCENT_PRESETS
            .iter()
            .map(|&(name, color)| (Tint::Color(color), accent_name(name))),
    );
    if let Tint::Color(color) = current
        && !options.iter().any(|(tint, _)| *tint == current)
    {
        options.push((current, Cow::Owned(Accent::hex(color))));
    }
    options
}

/// Accent: a round swatch per color and Windows' own, as one radio group, then "Custom", which
/// opens the hue strip and the code under them. The current color's name is beside the title: at
/// the end of the swatches it read as the name of the last one, "Custom" (#957).
pub(super) fn accent(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    row_over(
        Icon::Accent,
        t!("settings.accent"),
        Some(t!("settings.accent_desc")),
        Some(accent_label(p.s.accent)),
        accent_body(p, cx),
    )
}

pub(super) fn background(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let (s, page) = (p.s, p.panel);
    expander(
        "background",
        Icon::Image,
        t!("settings.background"),
        t!("settings.background_desc"),
        background_summary(s, page),
        page.expanded.contains("background"),
        background_body(s, page, p.window, cx),
        cx,
    )
}

pub(super) fn font(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    font_card(p.s, &p.panel.fonts, p.ui)
}

/// The weights ordinary text can have in the chosen font (#1408): the font's own, up to the
/// weight of emphasized text.
fn text_weights(p: &Page<'_>) -> Vec<(u16, Cow<'static, str>)> {
    p.panel
        .font_weights
        .1
        .iter()
        .filter(|(weight, _)| *weight <= theme::TEXT_WEIGHT_MAX)
        .map(|(weight, name)| {
            let name = if name.is_empty() {
                weight.to_string()
            } else {
                name.clone()
            };
            (*weight, Cow::Owned(name))
        })
        .collect()
}

/// Whether the font leaves a choice of weight.
pub(super) fn has_text_weights(p: &Page<'_>) -> bool {
    text_weights(p).len() > 1
}

pub(super) fn font_weight(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let options = text_weights(p);
    // A weight the font doesn't have is drawn in its nearest one.
    let drawn = options
        .iter()
        .map(|(weight, _)| *weight)
        .min_by_key(|weight| weight.abs_diff(p.s.font_weight))
        .unwrap_or(p.s.font_weight);
    sub_row(
        t!("settings.font_weight"),
        choice(
            "font-weight",
            &options,
            drawn,
            |st, v| st.font_weight = v,
            p.ui,
        ),
    )
}

/// The text's size alone (#329, #1413): the system's, or one chosen here.
pub(super) fn text_size(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let system = t!(
        "settings.text_size_system",
        percent = theme::system_text_size_pct()
    );
    let mut options = vec![(None, system)];
    options.extend(theme::TEXT_SIZES.map(|pct| (Some(pct), Cow::Owned(format!("{pct}%")))));
    sub_row(
        t!("settings.text_size"),
        choice(
            "text-size",
            &options,
            p.s.text_size,
            |st, v| st.text_size = v,
            p.ui,
        ),
    )
}

/// The interface's size; the list's density is a line under it (#230).
pub(super) fn ui_scale(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Density,
        t!("settings.ui_scale"),
        None,
        choice(
            "ui-scale",
            &theme::SCALES.map(|pct| (pct, Cow::Owned(format!("{pct}%")))),
            p.s.ui_scale,
            |st, v: u32| st.ui_scale = v,
            p.ui,
        ),
    )
}

/// How tightly the list's rows are packed.
pub(super) fn density_options() -> [(Density, Cow<'static, str>); 3] {
    [
        (Density::Compact, t!("density.compact")),
        (Density::Standard, t!("density.standard")),
        (Density::Comfortable, t!("density.comfortable")),
    ]
}

pub(super) fn density(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row(
        t!("settings.list_density"),
        choice(
            "density",
            &density_options(),
            p.s.density,
            |st, v| st.density = v,
            p.ui,
        ),
    )
}

/// The background image card's thumbnail.
pub(super) struct BackdropThumb {
    path: PathBuf,
    /// `None` while decoding.
    image: Option<std::sync::Arc<gpui::RenderImage>>,
    /// The file couldn't be read or decoded.
    failed: bool,
}

/// Thumbnail and preview size in the background image card.
const BACKDROP_THUMB: (f32, f32) = (160., 100.);
/// Decoded size: twice the thumbnail, for high-DPI screens.
const BACKDROP_THUMB_PX: u32 = 320;
fn slider_w() -> gpui::Pixels {
    crate::theme::scaled_px(240.)
}

/// Accent color for the hex input; defaults to Arke orange.
pub(super) fn accent_color(accent: Accent) -> u32 {
    chosen_accent(accent).unwrap_or(theme::ARKE_ACCENT)
}

/// The theme in words, for "Reset to default".
pub(super) fn theme_label(mode: ThemeMode) -> Cow<'static, str> {
    match mode {
        ThemeMode::System => t!("settings.theme_system"),
        ThemeMode::Light => t!("settings.theme_light"),
        ThemeMode::Dark => t!("settings.theme_dark"),
    }
}

/// Name of the current accent: the swatch name, or the hex value for a custom color.
pub(super) fn accent_label(accent: Accent) -> String {
    match accent {
        Accent::Arke => t!("accent.arke").into_owned(),
        Accent::Windows => t!("settings.accent_windows").into_owned(),
        Accent::Color(color) => color_label(color),
    }
}

fn color_label(color: u32) -> String {
    theme::ACCENT_PRESETS
        .iter()
        .find(|&&(_, preset)| preset == color)
        .map_or_else(
            || Accent::hex(color),
            |&(name, _)| accent_name(name).into_owned(),
        )
}

pub(super) fn tint_label(tint: Tint) -> String {
    match tint {
        Tint::None => t!("tint.none").into_owned(),
        Tint::Accent => t!("tint.accent").into_owned(),
        Tint::Paper => t!("tint.paper").into_owned(),
        Tint::White => t!("tint.white").into_owned(),
        Tint::Color(color) => color_label(color),
    }
}

/// The accent's swatches (Arke orange, each preset, Windows' own) as one radio group, "Custom"
/// beside them; the hue strip and code under them while "Custom" is open.
fn accent_body(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let (page, window) = (p.panel, p.window);
    let current = p.s.accent;
    let focus = &page.radios[1];
    let held = held(focus, window);
    let mut options: Vec<(String, Accent, gpui::Background)> = vec![(
        t!("accent.arke").into_owned(),
        Accent::Arke,
        theme::accent_default().into(),
    )];
    options.extend(theme::ACCENT_PRESETS.iter().map(|&(name, color)| {
        (
            accent_name(name).into_owned(),
            Accent::Color(color),
            theme::accent_preview(color).into(),
        )
    }));
    if let Some(system) = crate::platform::sys::system_accent() {
        // Two-toned: Windows' own color, not one more swatch of the same.
        let color = theme::accent_preview(system);
        options.push((
            t!("settings.accent_windows").into_owned(),
            Accent::Windows,
            gpui::linear_gradient(
                135.,
                gpui::linear_color_stop(color, 0.49),
                gpui::linear_color_stop(theme::blend(color, theme::card(), 0.5), 0.51),
            ),
        ));
    }
    let mut picks = Vec::new();
    let mut at = None;
    let swatches = options
        .into_iter()
        .enumerate()
        .map(|(ix, (label, accent, fill))| {
            let selected = current == accent;
            if selected {
                at = Some(ix);
            }
            let pick = pick(move |st| st.accent = accent, held, selected);
            picks.push(Rc::clone(&pick.0));
            swatch(("accent", ix), label, selected, fill, &pick)
        })
        .collect();
    let swatches = radio_group(
        "accent-swatches",
        t!("settings.accent"),
        focus,
        picks,
        at,
        swatches,
    );
    let open = page.expanded.contains(CUSTOM);
    div()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(theme::s_8())
                .child(swatches)
                .child(custom_swatch(open, custom_accent(current), cx)),
        )
        .when(open, |d| {
            d.child(custom_editor(&page.accent_input, window, cx))
        })
        .into_any_element()
}

/// "Custom": opens and closes the hue strip and code under the swatches; ringed while the accent
/// is a color of the user's own.
fn custom_swatch(open: bool, picked: bool, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let label = t!("settings.custom").into_owned();
    let hues = crate::components::hues(theme::accent_preview);
    let dot = crate::components::swatch_dot(swatch_size(), hues)
        .id(CUSTOM)
        .debug_selector(|| CUSTOM.to_owned())
        .a11y(gpui::Role::Button, label.clone())
        .a11y_open_close(open, cx.entity().downgrade(), |this, _, cx| {
            this.toggle_card(CUSTOM, cx);
        })
        .key_stop()
        .tooltip(crate::workspace::tooltip(label))
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_card(CUSTOM, cx)));
    crate::components::swatch_ring(picked, dot.into_any_element()).into_any_element()
}

/// The custom accent: the hue strip and the `#RRGGBB` code.
fn custom_editor(input: &Entity<TextInput>, window: &Window, cx: &App) -> AnyElement {
    // A short code beside the strip: a field at a small button's height and text size.
    let code = crate::components::field(input, window, cx)
        .debug_selector(|| "accent-code".to_owned())
        .w(crate::theme::width_for_text(96.))
        .h(theme::h_ctl_sm())
        .text_size(theme::fs_12());
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme::s_12())
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(t!("settings.custom").into_owned()),
        )
        .child(hue_strip())
        .child(code)
        .into_any_element()
}

/// Font: every installed font, with the default first.
fn font_card(s: &Settings, fonts: &std::rc::Rc<Vec<SharedString>>, ui: &Ui) -> AnyElement {
    let mut options: Vec<(usize, Cow<'static, str>)> = vec![(0, t!("settings.font_default"))];
    options.extend(
        fonts
            .iter()
            .enumerate()
            .map(|(ix, name)| (ix + 1, Cow::Owned(name.to_string()))),
    );
    // Fonts still loading, or the font was removed: show the configured name anyway.
    let mut current = fonts
        .iter()
        .position(|name| name.as_ref() == s.font)
        .map_or(0, |ix| ix + 1);
    if current == 0 && !s.font.is_empty() {
        current = options.len();
        options.push((current, Cow::Owned(s.font.clone())));
    }
    // Each option is drawn in its own font; "Default" in the default UI font.
    let names: std::rc::Rc<Vec<SharedString>> = std::rc::Rc::new(
        options
            .iter()
            .enumerate()
            .map(|(ix, (_, name))| {
                if ix == 0 {
                    theme::default_ui_font()
                } else {
                    SharedString::from(name.to_string())
                }
            })
            .collect(),
    );
    let font_of: OptionFont = {
        let names = Rc::clone(&names);
        std::rc::Rc::new(move |ix: usize| names.get(ix).cloned())
    };
    // Live sample under the name, in the chosen font.
    let sample = div()
        .text_size(theme::fs_13())
        .text_color(theme::text_muted())
        .when_some(names.get(current).cloned(), gpui::Styled::font_family)
        .child(t!("settings.font_sample").into_owned())
        .into_any_element();
    let fonts = Rc::clone(fonts);
    row(
        Icon::Font,
        t!("settings.font").into_owned().into(),
        Some(sample),
        choice_with(
            "font",
            &options,
            current,
            move |ix: usize, cx| {
                let fonts = Rc::clone(&fonts);
                set(cx, move |st| {
                    // The weight was chosen among the other font's.
                    st.font_weight = Settings::default().font_weight;
                    if ix == 0 {
                        st.font.clear();
                    } else if let Some(name) = fonts.get(ix - 1) {
                        st.font = name.to_string();
                    }
                });
            },
            Some(font_of),
            ui,
        ),
    )
}

/// Right side of the background image header: a small thumbnail and the file name.
fn background_summary(s: &Settings, page: &SettingsPanel) -> AnyElement {
    let name = s
        .background_image
        .as_ref()
        .and_then(|p| p.file_name())
        .map_or_else(
            || t!("settings.background_none").into_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
    let image = page.backdrop.as_ref().and_then(|t| t.image.clone());
    div()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .children(image.map(|image| {
            div()
                .w(crate::theme::scaled_px(32.))
                .h(crate::theme::scaled_px(20.))
                .flex_none()
                .rounded(theme::r_4())
                .overflow_hidden()
                .border_1()
                .border_color(theme::line())
                .child(
                    gpui::img(image)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Cover),
                )
        }))
        .child(
            div()
                .max_w(crate::theme::width_for_text(220.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(name),
        )
        .into_any_element()
}

/// Background image: thumbnail of the chosen file with Browse and Clear (or paste a path and
/// press Enter), then opacity with a live preview of the file list paper. Can also be set from an
/// image's context menu.
#[expect(
    clippy::too_many_lines,
    reason = "The card's two parts (choosing the image, then how strongly it shows) are kept together"
)]
fn background_body(
    s: &Settings,
    page: &SettingsPanel,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let (thumb_w, thumb_h) = BACKDROP_THUMB;
    let input = &page.image_input;
    let field = crate::components::field(input, window, cx).w_full();
    let thumb = page.backdrop.as_ref();
    let image = thumb.and_then(|t| t.image.clone());
    // Thumbnail, or what stands in for it: nothing chosen, still decoding, or unreadable.
    let placeholder = |icon: Icon, text: Option<String>| {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::s_4())
            .bg(theme::wash())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(
                svg()
                    .path(icon.path())
                    .size(theme::s_20())
                    .text_color(theme::text_disabled()),
            )
            .children(text)
            .into_any_element()
    };
    let thumbnail = match (s.background_image.is_some(), &image, thumb) {
        (false, _, _) => placeholder(
            Icon::Image,
            Some(t!("settings.background_none").into_owned()),
        ),
        (true, Some(image), _) => gpui::img(Arc::clone(image))
            .size_full()
            .object_fit(gpui::ObjectFit::Cover)
            .into_any_element(),
        (true, None, Some(t)) if t.failed => placeholder(
            Icon::Close,
            Some(t!("settings.background_unreadable").into_owned()),
        ),
        (true, None, _) => placeholder(Icon::Image, None),
    };
    let frame = |child: AnyElement| {
        div()
            .w(px(thumb_w))
            .h(px(thumb_h))
            .flex_none()
            .rounded(theme::r_8())
            .overflow_hidden()
            .border_1()
            .border_color(theme::line_strong())
            .child(child)
    };
    let browse = text_button(
        "background-browse",
        t!("settings.browse"),
        cx.listener(|_, _: &ClickEvent, _, cx| {
            cx.emit(SettingsEvent::Browse(Browse::BackgroundImage));
        }),
    );
    let chooser = div()
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(frame(thumbnail))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(field)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(browse)
                        .when(s.background_image.is_some(), |d| {
                            d.child(text_button(
                                "background-clear",
                                t!("settings.background_clear"),
                                |_, _, cx| set(cx, |st| st.background_image = None),
                            ))
                        }),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(readable(t!("settings.background_hint").into_owned())),
                ),
        );
    let opacity = s.background_opacity.min(100);
    // Live preview: the file list paper with the image at this opacity under a few rows.
    let preview = {
        let line = |width: f32, color: gpui::Rgba| {
            div()
                .h(crate::theme::scaled_px(4.))
                .w(px(width))
                .rounded(theme::R_FULL)
                .bg(color)
        };
        let row = |selected: bool, width: f32| {
            div()
                .h(crate::theme::scaled_px(16.))
                .px(theme::s_6())
                .flex()
                .items_center()
                .gap(theme::s_6())
                .rounded(theme::r_4())
                .when(selected, |d| d.bg(theme::selection()))
                .child(
                    div()
                        .size(crate::theme::scaled_px(8.))
                        .rounded(theme::r_4())
                        .bg(theme::text_disabled()),
                )
                .child(line(
                    width,
                    if selected {
                        theme::text_muted()
                    } else {
                        theme::text_disabled()
                    },
                ))
        };
        div()
            .size_full()
            .relative()
            .bg(theme::surface())
            .children(image.map(|image| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .opacity(f32::from(opacity) / 100.)
                    .child(
                        gpui::img(image)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
            }))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .p(theme::s_8())
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(row(false, 70.))
                    .child(row(true, 52.))
                    .child(row(false, 84.))
                    .child(row(false, 60.))
                    .child(row(false, 76.)),
            )
            .into_any_element()
    };
    let strength = div()
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(frame(preview))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(t!("settings.background_opacity").into_owned())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_12())
                        .child(opacity_slider(opacity, Rc::clone(&page.slider_drag)))
                        .child(
                            div()
                                .w(crate::theme::width_for_text(40.))
                                .text_color(theme::text_muted())
                                .child(format!("{opacity}%")),
                        ),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(t!("settings.background_preview").into_owned()),
                ),
        );
    div()
        .flex()
        .flex_col()
        .gap(theme::s_16())
        .child(chooser)
        .child(div().h(px(1.)).bg(theme::line()))
        .child(strength)
        .into_any_element()
}

/// Opacity slider, 0 to 100 %. Press anywhere on it to jump there, drag to adjust; the setting
/// (and the list behind) follows while dragging.
fn opacity_slider(value: u8, dragging: std::rc::Rc<std::cell::Cell<bool>>) -> AnyElement {
    let value = value.min(100);
    let track = crate::slider::slider(
        f32::from(value) / 100.,
        dragging,
        // 0 to 1 in, 0 to 100 out: the cast can't truncate.
        std::rc::Rc::new(|fraction: f32, _: &mut Window, cx: &mut App| {
            set_backdrop_opacity((fraction * 100.).round() as u8, cx);
        }),
    )
    .w(slider_w());
    // A tab stop of its own: Left and Right move it by 5, Page Up and Page Down by 20, Home and
    // End to either end, as a Windows slider (#322).
    div()
        .id("backdrop-opacity")
        .a11y(
            gpui::Role::Slider,
            t!("settings.background_opacity").into_owned(),
        )
        .a11y_node(move |node| {
            node.set_numeric_value(f64::from(value));
            node.set_min_numeric_value(0.);
            node.set_max_numeric_value(100.);
            node.set_numeric_value_step(5.);
        })
        .key_stop()
        .rounded(theme::r_8())
        .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
            if event.keystroke.modifiers.modified() {
                return;
            }
            let to = match event.keystroke.key.as_str() {
                "left" | "down" => value.saturating_sub(5),
                "right" | "up" => value.saturating_add(5).min(100),
                "pagedown" => value.saturating_sub(20),
                "pageup" => value.saturating_add(20).min(100),
                "home" => 0,
                "end" => 100,
                _ => return,
            };
            cx.stop_propagation();
            set_backdrop_opacity(to, cx);
        })
        .child(track)
        .into_any_element()
}

fn set_backdrop_opacity(value: u8, cx: &mut App) {
    if SettingsStore::global(cx)
        .read(cx)
        .settings
        .background_opacity
        != value
    {
        set(cx, |st| st.background_opacity = value);
    }
}

/// Swatch name, shown as the hover tooltip.
fn accent_name(name: &str) -> Cow<'static, str> {
    match name {
        "blue" => t!("accent.blue"),
        "indigo" => t!("accent.indigo"),
        "purple" => t!("accent.purple"),
        "pink" => t!("accent.pink"),
        "red" => t!("accent.red"),
        "amber" => t!("accent.amber"),
        "green" => t!("accent.green"),
        "teal" => t!("accent.teal"),
        _ => t!("accent.graphite"),
    }
}

/// Hue strip: 36 cells, click to pick that hue.
fn hue_strip() -> impl IntoElement {
    crate::components::hue_strip("accent-hue", theme::accent_preview, |color, _, cx| {
        set(cx, |s| s.accent = Accent::Color(color));
    })
    .w(theme::scaled_px(288.))
}

impl SettingsPanel {
    /// Decodes the background image card's thumbnail on a background thread whenever the image
    /// changes (Browse, the path field, the image context menu).
    pub(super) fn sync_backdrop_thumb(&mut self, cx: &mut Context<Self>) {
        let wanted = SettingsStore::global(cx)
            .read(cx)
            .settings
            .background_image
            .clone();
        if self.backdrop.as_ref().map(|t| &t.path) == wanted.as_ref() {
            return;
        }
        // Free the old thumbnail's texture, not just the reference.
        if let Some(old) = self.backdrop.take().and_then(|t| t.image) {
            crate::media::drop_image_later(old, cx);
        }
        let Some(path) = wanted else {
            return;
        };
        self.backdrop = Some(BackdropThumb {
            path: path.clone(),
            image: None,
            failed: false,
        });
        let fs = Arc::clone(&self.fs);
        let (tx, rx) = flume::bounded(1);
        let source = path.clone();
        crate::explorer::spawn_thread("backdrop-thumb", move || {
            let thumb = fs
                .read(&source, arke_core::filetype::MAX_THUMBNAIL_SOURCE)
                .ok()
                .and_then(|bytes| {
                    arke_core::thumbs::decode_thumbnail(&bytes, BACKDROP_THUMB_PX).ok()
                });
            let _ = tx.send(thumb);
        });
        cx.spawn(async move |this, cx| {
            let Ok(thumb) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let image = thumb.and_then(crate::media::to_render_image);
                match this.backdrop.as_mut().filter(|t| t.path == path) {
                    Some(thumb) => {
                        thumb.failed = image.is_none();
                        thumb.image = image;
                    }
                    // Changed again while decoding.
                    None => {
                        if let Some(image) = image {
                            crate::media::drop_image_later(image, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Hex input: a full six-digit value applies as soon as it is typed or pasted. Enter and Esc return to the page.
    pub(super) fn on_accent_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).committed_text();
        // While typing only accept six digits, otherwise the third digit would apply as #RGB. Shorthand needs Enter.
        let complete = text.trim().trim_start_matches('#').len() == 6;
        if (complete || *event == InputEvent::Confirm)
            && let Some(color) = Accent::parse_hex(&text)
        {
            set(cx, |s| {
                if accent_color(s.accent) != color {
                    s.accent = Accent::Color(color);
                }
            });
        }
        if matches!(event, InputEvent::Confirm | InputEvent::Cancel) {
            window.focus(&self.focus, cx);
            self.sync_accent_input(window, cx);
        }
    }

    pub(super) fn on_image_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *event == InputEvent::Changed {
            return;
        }
        if *event == InputEvent::Confirm {
            // Paths pasted from Explorer's "Copy as path" are quoted.
            let text = input.read(cx).committed_text();
            let text = text.trim().trim_matches('"').trim();
            let path = (!text.is_empty()).then(|| PathBuf::from(text));
            set(cx, |s| s.background_image = path);
        }
        window.focus(&self.focus, cx);
        self.sync_accent_input(window, cx);
    }

    /// Keeps the hex input in sync when the accent changes elsewhere (swatches, hue strip). Left
    /// alone while focused. Runs whenever the settings change.
    pub(super) fn sync_accent_input(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Settings changed: the background image may be a new one.
        self.sync_backdrop_thumb(cx);
        // Same for the background image path, which the clear button and image context menu can change.
        let image = self.image_input.clone();
        if !image.focus_handle(cx).is_focused(window) {
            let text = SettingsStore::global(cx)
                .read(cx)
                .settings
                .background_image
                .as_ref()
                .map_or_default(|p| p.display().to_string());
            image.update(cx, |input, cx| {
                if input.text() != text {
                    input.set_text(text, cx);
                }
            });
        }
        let input = self.accent_input.clone();
        if input.focus_handle(cx).is_focused(window) {
            return;
        }
        let text = Accent::hex(accent_color(
            SettingsStore::global(cx).read(cx).settings.accent,
        ));
        input.update(cx, |input, cx| {
            if input.text() != text {
                input.set_text(text, cx);
            }
        });
    }
}
