// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The notification area icon of the resident Arke (Windows: `platform/src/windows/tray.rs`): what
//! it can ask of Arke ([`TrayCommand`]) and the calls that show it and keep its menu current.

pub(crate) use arke_platform::tray::TrayCommand;

// Showing or hiding the icon, the menu's "Open folders in Arke" check mark and update entry, and
// taking the icon away before Arke quits
#[cfg(not(windows))]
pub(crate) use super::port::tray::{remove, set_takeover, set_update, set_visible};
#[cfg(windows)]
pub(crate) use super::windows::tray::{remove, set_takeover, set_update, set_visible};

// A notification of the system's (a title and a line of text), shown from the icon
#[cfg(not(windows))]
pub(crate) use super::unported::tray::notify;
#[cfg(windows)]
pub(crate) use super::windows::tray::notify;

#[cfg(not(windows))]
pub(crate) use super::port::tray::install;

/// Hands GPUI the activation token that came with the click on the icon (Wayland), before the
/// window it asks for is opened or raised.
#[cfg(target_os = "linux")]
pub(crate) use super::port::tray::apply_activation_token;
/// Hands GPUI the activation token that came with the click on the icon: none here.
#[cfg(not(target_os = "linux"))]
pub(crate) fn apply_activation_token(_cx: &mut gpui::App) {}

/// Whether the desktop has a place for the icon: on Linux, a StatusNotifierWatcher (stock GNOME
/// has none). Asks the system: not on the UI thread.
#[cfg(target_os = "linux")]
pub(crate) use super::port::tray::available;
/// Whether the desktop has a place for the icon: always, where the system has one.
#[cfg(not(target_os = "linux"))]
pub(crate) const fn available() -> bool {
    true
}

/// Sets up the command receiver (once); the icon is shown separately with [`set_visible`]. UI
/// thread.
#[cfg(windows)]
pub(crate) fn install() -> Option<flume::Receiver<TrayCommand>> {
    super::windows::tray::install(labels, !crate::update::installed_by_setup())
}

/// The menu's words in the current language; `update` is the version of an update found.
#[cfg(windows)]
fn labels(update: Option<&str>) -> super::windows::tray::Labels {
    use rust_i18n::t;
    super::windows::tray::Labels {
        open: t!("tray.open").into_owned(),
        takeover: t!("tray.takeover").into_owned(),
        quit: t!("tray.quit").into_owned(),
        update: update.map(|version| t!("tray.update", version = version).into_owned()),
    }
}
