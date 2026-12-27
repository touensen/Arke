// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The notification area icon on Linux (`arke_platform::linux::tray`): a StatusNotifierItem with
//! its menu, for the desktops that show them. `platform/tray.rs` has what shared code needs of it.

use arke_platform::linux::tray as icon;
use rust_i18n::t;

use crate::platform::tray::TrayCommand;

pub(crate) use icon::{available, remove, set_takeover, set_update, set_visible};

/// The icon as a PNG, for a desktop that has none of Arke's in its icon theme (a portable
/// copy, an install not yet run through the icon cache).
const ICON: &[u8] = include_bytes!("../../../assets/brand/arke-96.png");

/// Sets up the command receiver (once); the icon is shown separately with [`set_visible`].
pub(crate) fn install() -> Option<flume::Receiver<TrayCommand>> {
    icon::install(labels, ICON)
}

/// Gives GPUI the activation token the desktop sent with the click being handled, for the window
/// it opens or brings to the front: on Wayland a window raised without one stays where it is
/// (GNOME only says it is ready).
pub(crate) fn apply_activation_token(cx: &mut gpui::App) {
    if let Some(token) = icon::take_activation_token() {
        cx.set_activation_token(token);
    }
}

/// The menu's words in the current language; `update` is the version of an update found.
fn labels(update: Option<&str>) -> icon::Labels {
    icon::Labels {
        open: t!("tray.open").into_owned(),
        takeover: t!("tray.takeover").into_owned(),
        quit: t!("tray.quit").into_owned(),
        update: update.map(|version| t!("tray.update", version = version).into_owned()),
    }
}
