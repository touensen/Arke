// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! arke-ui: Arke's design system and the GPUI widgets built on it. The theme's tokens and colors,
//! the icons, motion, scrollbars, splitters, sliders, popups, the text input, the shared controls
//! (`components`), the window's title bar and frame (`chrome`) and the accessibility and keyboard
//! helpers.
//!
//! Nothing here knows about folders, tabs or settings files: the app hands in what a widget needs
//! (the system's animation and scrollbar settings, the edit menu's labels in the user's language)
//! and listens to what it reports. The system is called only to place popups on the right monitor
//! (`win_popup`, `linux_popup`, `web_popup`).

// Tests may unwrap and panic.
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]

pub mod a11y;
pub mod assets;
pub mod chrome;
pub mod components;
pub mod file_art;
pub mod keynav;
#[cfg(target_os = "linux")]
mod linux_popup;
pub mod motion;
#[cfg(not(any(windows, target_os = "linux", target_family = "wasm")))]
mod other_popup;
pub mod place_art;
pub mod popup;
pub mod press;
pub mod reorder;
pub mod scrollbar;
pub mod slider;
pub mod splitter;
pub mod text_input;
pub mod theme;
#[cfg(target_family = "wasm")]
mod web_popup;
#[cfg(windows)]
mod win_popup;
// What popups ask of the system, by the same names on each.
#[cfg(target_os = "linux")]
use linux_popup as os_popup;
#[cfg(not(any(windows, target_os = "linux", target_family = "wasm")))]
use other_popup as os_popup;
#[cfg(target_family = "wasm")]
use web_popup as os_popup;
#[cfg(windows)]
use win_popup as os_popup;
