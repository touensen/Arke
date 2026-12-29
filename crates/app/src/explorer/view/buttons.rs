// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Buttons drawn with the pane's look that other views use too: the ghost icon buttons, the
//! window's caption buttons and the bars' vertical divider.

use gpui::{App, ClickEvent, SharedString, Window, WindowControlArea, div, prelude::*, px, svg};

use super::super::toolbar::ToolbarStop as _;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::chrome::ChromeExt as _;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

pub(crate) fn vertical_divider() -> impl IntoElement {
    div()
        .w(px(1.))
        .h(theme::s_16())
        .mx(theme::s_4())
        .flex_none()
        .bg(theme::line())
}

/// One segment of the view switcher's segmented toggle: a folder's, and the Recycle Bin's
/// (#1042).
pub(crate) fn view_segment(
    id: &'static str,
    icon: Icon,
    active: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(crate::theme::scaled_px(28.))
        .h(super::super::viewopts::segment_h())
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .map(|d| crate::components::segment(d, active, theme::text_subtle()))
        .toolbar_button(id, on_click)
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon())
                .text_color(if active {
                    theme::text()
                } else {
                    theme::text_subtle()
                }),
        )
        .a11y_lazy(gpui::Role::RadioButton, || tip.to_string())
        .aria_toggled(crate::a11y::toggled(active))
        .tooltip_below(tip.to_string())
}

/// Top bar icon button: no background until hover.
pub(crate) fn ghost_button(
    id: &'static str,
    icon: Icon,
    enabled: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    ghost_button_turned(id, icon, 0., enabled, tip, on_click)
}

/// [`ghost_button`] that tells the key doing the same (`keys`, as UI Automation's
/// AcceleratorKey), for a button Quick Look's keys also reach (#795).
pub(crate) fn ghost_button_keyed(
    id: &'static str,
    icon: Icon,
    enabled: bool,
    tip: impl std::fmt::Display,
    keys: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let tip = SharedString::from(tip.to_string());
    crate::components::IconButton::new(id, icon, tip.clone())
        .disabled(!enabled)
        .into_div()
        .aria_keyshortcuts(keys)
        .when(enabled, |d| d.toolbar_button(id, on_click))
        .tooltip_below(tip)
}

/// [`ghost_button`] with its icon rotated by `turn` radians (a chevron pointing up or down).
pub(crate) fn ghost_button_turned(
    id: &'static str,
    icon: Icon,
    turn: f32,
    enabled: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    ghost_button_inked(id, icon, turn, None, enabled, tip, on_click)
}

/// [`ghost_button`] with its icon in the accent color while `signal` (the refresh button just
/// after a refresh landed, with animations off: #612).
pub(crate) fn ghost_button_signal(
    id: &'static str,
    icon: Icon,
    signal: bool,
    enabled: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let ink = (signal && enabled).then(theme::signal);
    ghost_button_inked(id, icon, 0., ink, enabled, tip, on_click)
}

/// [`ghost_button_turned`], its icon drawn in `ink` instead of the muted text color. The top
/// bar's icon button ([`crate::components::IconButton`] at its full size), with the toolbar's
/// keys and its tooltip below it.
fn ghost_button_inked(
    id: &'static str,
    icon: Icon,
    turn: f32,
    ink: Option<gpui::Rgba>,
    enabled: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let tip = SharedString::from(tip.to_string());
    crate::components::IconButton::new(id, icon, tip.clone())
        .disabled(!enabled)
        .turn(turn)
        .when_some(ink, crate::components::IconButton::icon_color)
        .into_div()
        .when(enabled, |d| d.toolbar_button(id, on_click))
        .tooltip_below(tip)
}

/// Window buttons styled like the other icon buttons (rounded, same stroke), not imitating Windows.
/// On Windows clicks are still handled by the system (`WindowControlArea`), so maximize gets the
/// Windows 11 snap layouts menu; elsewhere `chrome::ChromeExt::caption_area` handles them. Maximized, they also take the screen edge above them and Close the corner
/// (`caption.rs`).
pub(crate) fn caption_buttons(window: &Window) -> impl IntoElement {
    caption_group(window).pl(theme::s_8())
}

/// [`caption_buttons`] without the space before them (the title row makes that space a drag
/// area).
pub(in crate::explorer) fn caption_group(window: &Window) -> gpui::Div {
    let maximized = window.is_maximized();
    let gap = theme::s_2();
    let button = |id: &'static str, icon: Icon, area: WindowControlArea, close: bool| {
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_button(match area {
                WindowControlArea::Min => t!("window.minimize"),
                WindowControlArea::Max if maximized => t!("window.restore"),
                WindowControlArea::Max => t!("window.maximize"),
                _ => t!("window.close"),
            })
            // The system handles the mouse here; a screen reader's Enter comes this way (#322).
            .a11y_on_click(move |window, _| match area {
                WindowControlArea::Min => window.minimize_window(),
                WindowControlArea::Max if maximized => {
                    if let Some(hwnd) = super::super::Explorer::owner_from(window) {
                        crate::platform::sys::restore_window(hwnd);
                    }
                }
                WindowControlArea::Max => window.zoom_window(),
                _ => window.remove_window(),
            })
            .group(id)
            .size(theme::h_ctl())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .map(|button| {
                #[cfg(target_family = "wasm")]
                let button = button.on_click(move |_, _, _| crate::web::caption(area));
                #[cfg(not(target_family = "wasm"))]
                let button = button.caption_area(area);
                button
            })
            .when(!close, |d| d.hover(|s| s.bg(theme::wash_strong())))
            .when(close, |d| d.hover(|s| s.bg(theme::danger())))
            .child(crate::caption::edge_hit(area, close, gap))
            .child(
                svg()
                    .path(icon.path())
                    .size(theme::icon())
                    .text_color(if close && crate::caption::close_edge_hovered() {
                        theme::on_signal()
                    } else {
                        theme::text_muted()
                    })
                    .when(close, |d| {
                        d.group_hover(id, |s| s.text_color(theme::on_signal()))
                    }),
            )
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(gap)
        .child(button(
            "win-min",
            Icon::WinMin,
            WindowControlArea::Min,
            false,
        ))
        .child(button(
            "win-max",
            if maximized {
                Icon::WinRestore
            } else {
                Icon::WinMax
            },
            WindowControlArea::Max,
            false,
        ))
        .child(button(
            "win-close",
            Icon::WinClose,
            WindowControlArea::Close,
            true,
        ))
}
