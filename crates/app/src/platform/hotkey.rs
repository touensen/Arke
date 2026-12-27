// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A key that works in every program (#293): [`Chord`], why it can fail ([`HotkeyError`]) and,
//! on Windows, registering one. The registration is dropped to give the key back.

pub(crate) use arke_platform::hotkey::{Chord, HotkeyError};

#[cfg(windows)]
pub(crate) use super::windows::hotkey::register;
