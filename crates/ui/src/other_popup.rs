// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Popups on systems Arke isn't ported to yet, so the UI crate builds there. A popup's window is
//! never found (`popup::hwnd_of` answers for Windows and X11 only), so nothing here is reached
//! but the monitors, which are unknown: popups stay inside the window that opened them.

use crate::popup::{Monitor, ScreenRect};

#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
pub(crate) const fn monitors() -> Vec<Monitor> {
    Vec::new()
}

#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests say whose window is in front")
)]
pub(crate) const fn whose_in_front(_hwnd: isize) -> crate::popup::InFront {
    crate::popup::InFront::Other
}

pub(crate) const fn in_front() -> &'static str {
    "unknown"
}

pub(crate) const fn move_popup(_hwnd: isize, _frame: ScreenRect) {}

pub(crate) const fn pass_mouse_through(_hwnd: isize) {}

pub(crate) const fn set_hit_area(_hwnd: isize, _area: ScreenRect) {}
