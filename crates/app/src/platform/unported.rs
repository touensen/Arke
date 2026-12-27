// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Systems Arke isn't ported to yet: stand-ins with the names and signatures the facades give on
//! Windows, so the app builds there and the shared code stays honest. Nothing here works; a port
//! replaces this module with one of its own beside `windows.rs`.
//!
//! Each stand-in gives the most honest answer that does no harm: a query finds nothing (an empty
//! list, `None`, `false`), a setting or a start does nothing, an action the user asked for fails
//! as unsupported, and a system preference (the locale, the double-click time) is a neutral
//! default. A type whose values only the system makes (a drop's virtual files, a resident's
//! listener, a video player) has none here: it is an enum without variants.

use std::path::{Path, PathBuf};
#[cfg(not(target_os = "linux"))]
use std::sync::Arc;
#[cfg(not(target_os = "linux"))]
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::platform::error::PlatformError;
use crate::platform::types::OpProgress;

#[cfg(not(target_os = "linux"))] // Ported: `linux/shell.rs`.
pub(crate) mod shell;
pub(crate) mod sys;

#[cfg(not(target_os = "linux"))]
pub(crate) use shell::SystemShell;

/// The files a drop or the clipboard stands for that aren't on disk yet: never read here
/// ([`sys::take_virtual_drop`] finds none), so there is no value of this type, and none of its
/// methods runs.
pub(crate) enum VirtualDrop {}

/// What [`VirtualDrop::extract`] wrote, as Windows reports it.
pub(crate) struct Extraction {
    /// The items written at the top of the stage folder.
    pub(crate) top: Vec<PathBuf>,
    /// Stopped by the user.
    pub(crate) cancelled: bool,
    /// Why writing stopped early, if it did.
    pub(crate) failed: Option<PlatformError>,
}

impl VirtualDrop {
    /// What the files are (a name, or how many), for the progress center.
    pub(crate) fn subject(&self) -> Option<(String, usize)> {
        match *self {}
    }

    /// Writes the files into `stage`.
    pub(crate) fn extract(self, _stage: &Path, _progress: &OpProgress) -> Extraction {
        match self {}
    }

    /// Whether the files are written into `dest` itself.
    pub(crate) fn goes_straight_in(&self, _dest: &Path) -> bool {
        match *self {}
    }

    /// Writes the files straight into `dest`.
    pub(crate) fn extract_into(self, _dest: &Path, _progress: &OpProgress) -> Extraction {
        match self {}
    }

    /// What tells the files' program how the drop or paste went.
    pub(crate) fn feedback(&mut self) -> Option<Feedback> {
        match *self {}
    }
}

/// What tells the program a drop's or paste's virtual files came from how it went: never made
/// here, as no such files are read.
pub(crate) enum Feedback {}

impl Feedback {
    /// Tells the program its files were copied.
    pub(crate) fn copied(self) {
        match self {}
    }
}

/// A ring of textures a video host draws frames into, as GPUI has it on Windows. Nothing draws
/// one here: no video plays (`Shell::open_video` finds no player), so none is made.
#[cfg(not(target_os = "linux"))] // Ported: `linux/video.rs`.
#[derive(Clone, Debug)]
pub(crate) struct SharedTexture {
    /// Names the ring.
    pub(crate) id: u64,
    /// The ring's textures, as handles valid in this process.
    pub(crate) handles: Arc<[u64]>,
    /// Which of them holds the frame to draw.
    pub(crate) current: Arc<AtomicUsize>,
    /// The textures' width in pixels.
    pub(crate) width: u32,
    /// The textures' height in pixels.
    pub(crate) height: u32,
}

#[cfg(not(target_os = "linux"))]
impl SharedTexture {
    /// The texture holding the frame to draw (the tests ask; nothing draws one here).
    #[cfg(test)]
    pub(crate) fn current_index(&self) -> usize {
        self.current.load(Ordering::Acquire)
    }
}

#[cfg(not(target_os = "linux"))]
impl PartialEq for SharedTexture {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && Arc::ptr_eq(&self.current, &other.current)
            && self.handles == other.handles
            && (self.width, self.height) == (other.width, other.height)
    }
}

#[cfg(not(target_os = "linux"))]
impl Eq for SharedTexture {}

/// "Open folders in Arke": no file manager to stand in for here, so nothing is registered,
/// watched or hooked, and nothing calls Arke to open a folder.
pub(crate) mod takeover {
    use std::path::PathBuf;

    use gpui::App;
    #[cfg(not(target_os = "linux"))]
    use gpui::Entity;

    use crate::platform::takeover::OpenRequest;
    #[cfg(not(target_os = "linux"))]
    use crate::settings::SettingsStore;

    /// The watcher for the system file manager's new windows: there is none to watch.
    pub(crate) enum Watcher {}

    impl Watcher {
        /// Never starts: there is no file manager to take windows over from.
        pub(crate) fn start(_tx: flume::Sender<OpenRequest>) -> Option<Self> {
            None
        }
    }

    /// The hook on the system's "open the file manager" key: there is none to hook.
    pub(crate) enum KeyHook {}

    impl KeyHook {
        /// Never starts: no key skips a registration here.
        pub(crate) fn start(_tx: flume::Sender<()>) -> Option<Self> {
            None
        }
    }

    /// What follows whether the "open the file manager" key skips the registration: nothing to
    /// follow here.
    pub(crate) enum DirectLaunchWatch {}

    impl DirectLaunchWatch {
        /// Never starts: no key skips a registration here.
        pub(crate) fn start(_tx: flume::Sender<()>) -> Option<Self> {
            None
        }
    }

    /// Whether the "open the file manager" key skips the registration: no such key here.
    pub(crate) fn key_skips_handler() -> bool {
        false
    }

    /// What [`key_skips_handler`] read: nothing here.
    pub(crate) fn key_skips_handler_details() -> String {
        "no such key here".to_owned()
    }

    /// Whether the "open the file manager" key is to open Arke: nothing follows it here.
    pub(crate) fn set_key_wanted(_wanted: bool) {}

    /// Passes the system's calls on to the resident Arke: none come here, so it returns at once.
    #[cfg(not(target_os = "linux"))] // Ported: `linux/takeover.rs`.
    pub(crate) fn forward_until_idle() {}

    /// Whether `arg` is how the system starts Arke to answer its calls: never here.
    #[cfg(not(target_os = "linux"))] // Ported: `linux/takeover.rs`.
    pub(crate) fn is_server_start_arg(_arg: &str) -> bool {
        false
    }

    /// Answers the system's calls while resident: there are none to register for, so the
    /// receiver says it didn't work.
    #[cfg(not(target_os = "linux"))] // Ported: `linux/takeover.rs`.
    pub(crate) fn serve() -> flume::Receiver<bool> {
        let (tx, rx) = flume::bounded(1);
        let _ = tx.send(false);
        rx
    }

    /// The stand-in window that collects what a "Show in folder" caller selects: never made
    /// here, so there is no value of this type.
    pub(crate) enum ShowInFolder {}

    impl ShowInFolder {
        /// Waits until the window's lifetime is over.
        pub(crate) fn wait(self) {
            match self {}
        }
    }

    /// Catches a "Show in folder" caller's selection: no caller sends one here.
    pub(crate) fn catch_show_in_folder(
        _folder: PathBuf,
        _deliver: impl FnOnce(PathBuf, Vec<PathBuf>) + Send + 'static,
    ) -> Option<ShowInFolder> {
        None
    }

    /// What Settings shows about programs run as administrator.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct AdminProgramsStatus {
        /// Programs running as administrator miss this Arke, and "Fix" would change that.
        pub(crate) missing: bool,
        /// A job runs (an approval prompt may be up).
        pub(crate) busy: bool,
    }

    impl AdminProgramsStatus {
        /// Whether the setting's row says that programs running as administrator still open the
        /// system's file manager: only while the setting is on.
        pub(crate) const fn shows_line(self, setting_on: bool) -> bool {
            setting_on && self.missing
        }
    }

    /// What Settings shows about programs run as administrator: nothing is missing here.
    pub(crate) fn admin_programs_status(_cx: &App) -> AdminProgramsStatus {
        AdminProgramsStatus::default()
    }

    /// "Fix" for programs run as administrator: never shown here, nothing to do.
    pub(crate) fn fix_admin_programs(_cx: &mut App) {}

    /// Who handles folders now, for a bug report: no registration to describe here.
    #[cfg(not(target_os = "linux"))] // Ported: `linux/takeover.rs`.
    pub(crate) fn describe_registration() -> Vec<String> {
        Vec::new()
    }

    /// Keeps the registration in step with the setting: there is none to keep here.
    #[cfg(not(target_os = "linux"))] // Ported: `linux/takeover.rs`.
    pub(crate) fn follow_registration(
        _store: &Entity<SettingsStore>,
        _resident: bool,
        _cx: &mut App,
    ) {
    }

    /// `arke --restore-explorer`: nothing was registered here, so nothing is left to undo.
    #[cfg(not(target_os = "linux"))] // Ported: `linux/takeover.rs`.
    pub(crate) fn restore_cli() -> bool {
        true
    }

    /// Whether this process may change how the system opens folders: there is nothing to change.
    #[cfg(not(target_os = "linux"))] // Ported: `linux/takeover.rs`.
    pub(crate) fn registration_allowed() -> bool {
        false
    }
}

/// The notification area icon: not made here, so there is nothing to show or update.
pub(crate) mod tray {
    use crate::platform::tray::TrayCommand;

    /// Sets up the command receiver: `None`, there is no icon to send commands.
    pub(crate) fn install() -> Option<flume::Receiver<TrayCommand>> {
        None
    }

    /// Shows or hides the icon: there is none, so it never shows.
    pub(crate) fn set_visible(_visible: bool) -> bool {
        false
    }

    /// The menu's "Open folders in Arke" check mark: no menu here.
    pub(crate) fn set_takeover(_on: bool) {}

    /// The menu's update entry: no menu here.
    pub(crate) fn set_update(_version: Option<String>) {}

    /// Takes the icon away: there is none.
    pub(crate) fn remove() {}

    /// Shows a notification: none here.
    pub(crate) fn notify(_title: &str, _text: &str) {}
}

/// HTTPS GETs: Arke has no HTTP stack of its own, and the system's isn't wired up here, so every
/// request fails.
#[cfg(not(target_os = "linux"))] // Ported: `linux/http.rs`.
pub(crate) mod http {
    use crate::platform::http::HttpError;

    /// Why every request fails here.
    fn unsupported() -> HttpError {
        HttpError::System("HTTP is not supported on this system yet".to_owned())
    }

    /// GETs `url` as text: fails, see the module.
    pub(crate) fn get_text(_url: &str, _headers: &[&str]) -> Result<String, HttpError> {
        Err(unsupported())
    }

    /// GETs `url` as text through `proxy`: fails, see the module.
    pub(crate) fn get_text_via(
        _url: &str,
        _headers: &[&str],
        _proxy: Option<&str>,
    ) -> Result<String, HttpError> {
        Err(unsupported())
    }

    /// GETs `url` into `file` through `proxy`: fails, see the module.
    pub(crate) fn get_resumed_via(
        _url: &str,
        _file: &mut std::fs::File,
        _progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
        _proxy: Option<&str>,
    ) -> Result<(), HttpError> {
        Err(unsupported())
    }
}
