// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's operating system layer: what the app asks of the system, without the app.
//!
//! The neutral part, built for every system: the data the app and this layer hand each other
//! ([`types`], [`menu_handler`]), what calls fail with ([`error`], [`http`]), where Arke keeps
//! its files ([`paths`]), the requests the system sends ([`takeover`], [`tray`]), and how Windows
//! Terminal reads its arguments ([`terminal`]). The user-facing text for all of it is the app's.
//! Each system's own part sits in a module of its own: `windows`, and `linux` (what is ported so
//! far).
//!
//! This crate never depends on the app (arke-app) or on GPUI: what it needs of them (settings,
//! translated words, the version, GPUI's drag and drop hooks) is passed in.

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
pub mod disc;
pub mod drive_look;
pub mod env_sync;
pub mod error;
pub mod hotkey;
pub mod http;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod locale;
pub mod memory;
pub mod menu_handler;
pub mod op_summary;
pub mod paths;
pub mod shell_new;
pub mod tag_mark;
pub mod takeover;
pub mod terminal;
pub mod tray;
pub mod types;
#[cfg(windows)]
pub mod windows;

/// Starts a named thread for `f`; a thread that can't be started is logged, and `f` dropped.
pub fn spawn_thread(name: &str, f: impl FnOnce() + Send + 'static) {
    // One copy of what starts a thread, not one for each of the callers.
    fn start(name: &str, f: Box<dyn FnOnce() + Send>) {
        if let Err(err) = std::thread::Builder::new().name(name.into()).spawn(f) {
            log::error!("failed to spawn thread {name}: {err}");
        }
    }
    start(name, Box::new(f));
}

/// The system's error code of `err` for a log line, as the Win32 number ("5"), or "none" when
/// the error didn't come from the system. For a child process that fails to start, whose message
/// says what and the log needs which.
pub fn os_code(err: &std::io::Error) -> String {
    err.raw_os_error()
        .map_or_else(|| "none".to_owned(), |code| code.to_string())
}

#[cfg(test)]
mod os_code_tests {
    use super::os_code;

    #[test]
    fn a_system_error_gives_its_code() {
        assert_eq!(os_code(&std::io::Error::from_raw_os_error(5)), "5");
        assert_eq!(os_code(&std::io::Error::other("x")), "none");
    }
}

/// A drive or a device came or went (Windows: `windows::devnotify`); sent to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveEvent {
    /// The drive is being removed or dismounted: tabs showing it should move away.
    Leaving(std::path::PathBuf),
    /// A drive letter came or went (a USB drive plugged in or pulled out): the sidebar's drive
    /// list is read again (#330).
    Changed,
    /// The shell says a drive came or went, which it does for network drives too. Most often a
    /// [`Self::Changed`] says the same, so the drives are compared with those known first (#1972).
    MayHaveChanged,
    /// A drive is being dismounted. Its letter may go with it a moment later, and no other notice
    /// need come (an image another program ejects): the drives are looked at again (#1782).
    Dismounted,
    /// A phone or other portable device came or went: the phone list is read again (#292).
    Phones,
    /// A program told the shell that icons or file types changed (a folder was given an icon, a
    /// program was installed): icons are read again (#2364).
    Icons,
    /// A folder was renamed (File Explorer, another program): tabs showing it or something
    /// under it follow it to the new path.
    Renamed {
        /// The path it had.
        from: std::path::PathBuf,
        /// The path it has now.
        to: std::path::PathBuf,
    },
    /// A folder was deleted (File Explorer, another program): tabs showing it or something under
    /// it look whether their folder is still there (#2605).
    FolderGone(std::path::PathBuf),
}
