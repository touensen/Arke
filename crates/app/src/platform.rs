// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The platform layer: what the rest of Arke asks of the operating system, under names that don't
//! say which one.
//!
//! Three kinds of seams:
//! - [`crate::shell::Shell`], for everything tests replace with a fake (file operations, the shell
//!   menu, places, icons...). [`SystemShell`] is the real one.
//! - [`sys`], for system queries tests don't need to replace (the UI language, double-click time,
//!   drive roots...): plain functions, built once per operating system with the same signatures.
//! - Facades for the larger pieces shared code drives, with their neutral types and the
//!   functions re-exported per operating system the same way: [`takeover`] ("Open folders in
//!   Arke"), [`tray`] (the notification area icon), [`http`] (update checks and downloads) and
//!   [`context_menu`] (the system's menu, read in the menu host process).
//!
//! Where the code is: the operating system's own code lives in the arke-platform crate
//! (`crates/platform`), which never depends on the app: its neutral types ([`types`], [`error`],
//! [`menu_handler`], [`paths`]) and, per system, a module of its own (`arke_platform::windows`).
//! What stays here is the glue that needs the app: the `Shell` impl, the facades, and the parts
//! of each system that use settings, the instance protocol, remote places, translated text or
//! GPUI (`windows.rs` and `windows/`). What the crate needs of the app is passed in (the
//! User-Agent, translated labels, settings read on demand, GPUI's drag and drop hooks). The
//! user-facing text for the crate's errors and failures is in `shell.rs`.
//!
//! Only Windows is implemented. Modules that exist only there (the uninstaller, the legacy tools)
//! are declared on Windows alone and call `crate::platform::windows` directly. On other systems
//! the facades take stand-ins by the same names from `unported.rs`, which find nothing, do
//! nothing or fail as unsupported, so the app builds there. Linux's port (`linux.rs`) replaces
//! them one by one and passes on the rest, and so does the browser's (`web.rs`), for the Arke on
//! its website.

// Read in the menu host (`shell_host.rs`), which only Windows has.
#[cfg(windows)]
pub(crate) mod context_menu;
pub(crate) mod hotkey;
pub(crate) mod http;
pub(crate) mod sys;
pub(crate) mod takeover;
pub(crate) mod tray;
// The neutral parts, from the arke-platform crate.
pub(crate) use arke_platform::{
    disc, drive_look, error, menu_handler, paths, shell_new, tag_mark, types,
};
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(windows))]
#[cfg_attr(
    target_os = "linux",
    expect(
        dead_code,
        unused_imports,
        reason = "Linux's port replaces some of the stand-ins with its own"
    )
)]
mod unported;
#[cfg(target_family = "wasm")]
mod web;
#[cfg(windows)]
pub(crate) mod windows;
/// Where the facades take their names from on systems other than Windows: Linux's port and the
/// browser's, which pass on the stand-ins for what they don't have, and the stand-ins themselves
/// elsewhere.
#[cfg(target_os = "linux")]
use linux as port;
#[cfg(not(any(windows, target_os = "linux", target_family = "wasm")))]
use unported as port;
#[cfg(target_family = "wasm")]
use web as port;

/// The operating system's [`crate::shell::Shell`].
#[cfg(not(windows))]
pub(crate) use port::SystemShell;
#[cfg(windows)]
pub(crate) use windows::WinShell as SystemShell;

/// Files a drop or the clipboard stands for that aren't on disk yet (an Outlook attachment, a
/// browser image, files in a zip folder, #206), read from their source while the drop is handled
/// and written out on a background thread (`platform/src/windows/virtual_drop.rs`).
#[cfg(not(windows))]
pub(crate) use port::VirtualDrop;
#[cfg(windows)]
pub(crate) use windows::virtual_drop::VirtualDrop;

/// The helper processes that ask other programs for their marks on files (#743).
#[cfg(windows)]
pub(crate) use windows::overlay_host;

#[cfg(windows)]
pub(crate) use gpui::SharedTexture;
/// A ring of textures a video host draws frames into and shares with Arke, which GPUI draws as a
/// surface (Windows: Direct3D 11 textures, `gpui::SharedTexture`).
#[cfg(not(windows))]
pub(crate) use port::SharedTexture;

/// The system's handle to dropped or copied data, which a [`VirtualDrop`] is taken from
/// (Windows: an `IDataObject`). Only the fake shell of the tests holds one.
#[cfg(all(windows, test))]
pub(crate) use ::windows::Win32::System::Com::IDataObject as DropData;

pub(crate) use arke_platform::{DriveEvent, os_code, spawn_thread};

/// What a drop of files dragged in from another program does to them, which its cursor shows
/// ([`sys::show_drop_effect`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropEffect {
    Copy,
    Move,
    /// Shortcuts to them are made.
    Link,
}
