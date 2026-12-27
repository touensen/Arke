// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke answering for the desktop's file manager on the session bus: the
//! `org.freedesktop.FileManager1` interface (`file_manager.rs` is Arke asking it), which
//! browsers' "Show in folder", mail programs and the desktops' own tools call. The app takes the
//! name only while "Open folders in Arke" is on, and gets each call as an [`Asked`].

use std::path::PathBuf;

use zbus::blocking::Connection;
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::names::BusName;

/// The bus name a file manager answers on.
pub const NAME: &str = "org.freedesktop.FileManager1";

/// Where its object is.
const OBJECT: &str = "/org/freedesktop/FileManager1";

/// What a caller asked the file manager to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// `ShowFolders`: each folder, open.
    ShowFolders(Vec<PathBuf>),
    /// `ShowItems`: each item in its folder, selected.
    ShowItems(Vec<PathBuf>),
    /// `ShowItemProperties`: the items' properties.
    ShowItemProperties(Vec<PathBuf>),
}

/// A call, with what its caller passed for the window it opens to take the focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// What to show.
    pub call: Call,
    /// The caller's startup id: an xdg-activation token on Wayland, a startup notification id on
    /// X11; `None` when it passed none.
    pub startup_id: Option<String>,
}

/// The object on the bus.
struct FileManager {
    deliver: Box<dyn Fn(Asked) + Send + Sync>,
}

impl FileManager {
    /// Hands a call for the local ones of `uris` on; a call that names none is refused.
    fn pass(
        &self,
        uris: &[String],
        startup_id: String,
        call: fn(Vec<PathBuf>) -> Call,
    ) -> zbus::fdo::Result<()> {
        let paths: Vec<PathBuf> = uris.iter().filter_map(|uri| path_of(uri)).collect();
        if paths.is_empty() {
            log::info!("file manager bus: nothing local among {} URIs", uris.len());
            return Err(zbus::fdo::Error::InvalidArgs(
                "no local files among the URIs".to_owned(),
            ));
        }
        (self.deliver)(Asked {
            call: call(paths),
            startup_id: Some(startup_id).filter(|id| !id.is_empty()),
        });
        Ok(())
    }
}

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    /// Opens each folder.
    fn show_folders(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        self.pass(&uris, startup_id, Call::ShowFolders)
    }

    /// Opens each item's folder with the item selected.
    fn show_items(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        self.pass(&uris, startup_id, Call::ShowItems)
    }

    /// Shows the items' properties.
    fn show_item_properties(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        self.pass(&uris, startup_id, Call::ShowItemProperties)
    }
}

/// Arke's file manager object on a session bus connection of its own; it answers once the
/// connection owns [`NAME`] ([`Self::own`]).
pub struct Service {
    bus: Connection,
}

impl Service {
    /// Serves the object, handing each call to `deliver` on the bus's thread (which should only
    /// queue it). The name isn't taken yet. Connects to the bus: not for the UI thread.
    pub fn start(deliver: impl Fn(Asked) + Send + Sync + 'static) -> zbus::Result<Self> {
        let bus = Connection::session()?;
        bus.object_server().at(
            OBJECT,
            FileManager {
                deliver: Box::new(deliver),
            },
        )?;
        Ok(Self { bus })
    }

    /// Takes the name; whether Arke has it now or waits for it. `passing_on`: for an Arke that
    /// only passes calls on to the resident one, which gives the name up to it, and doesn't wait
    /// for it when another program has it. Otherwise it is taken from an Arke passing calls on,
    /// and with another file manager running the request waits in the bus's queue: the name
    /// comes to Arke when that one quits.
    pub fn own(&self, passing_on: bool) -> zbus::Result<bool> {
        let flags = if passing_on {
            RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue
        } else {
            RequestNameFlags::ReplaceExisting.into()
        };
        let reply = self.bus.request_name_with_flags(NAME, flags)?;
        log::info!("file manager bus: asked for the name: {reply}");
        Ok(matches!(
            reply,
            RequestNameReply::PrimaryOwner
                | RequestNameReply::AlreadyOwner
                | RequestNameReply::InQueue
        ))
    }

    /// Gives the name up (or leaves the queue for it); `false` when it didn't have it.
    pub fn release(&self) -> zbus::Result<bool> {
        self.bus.release_name(NAME)
    }
}

/// The process that answers for the file manager now; `None` when none does (a call would start
/// the one whose activation file the bus finds first). Asks the session bus: not for the UI
/// thread.
pub fn owner_pid() -> zbus::Result<Option<u32>> {
    let bus = Connection::session()?;
    let dbus = zbus::blocking::fdo::DBusProxy::new(&bus)?;
    match dbus.get_name_owner(BusName::try_from(NAME)?) {
        Ok(owner) => Ok(Some(
            dbus.get_connection_unix_process_id(BusName::from(&owner))?,
        )),
        Err(zbus::fdo::Error::NameHasNoOwner(_)) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Asks the session bus to read its activation files again, after one was added or removed
/// (`folder_handler.rs`): dbus-daemon notices by itself, dbus-broker only when asked.
pub fn reload_bus_config() -> zbus::Result<()> {
    let bus = Connection::session()?;
    zbus::blocking::fdo::DBusProxy::new(&bus)?.reload_config()?;
    Ok(())
}

/// The path a call names: a `file://` URI's, or a plain absolute path as some callers pass.
fn path_of(uri: &str) -> Option<PathBuf> {
    if uri.starts_with('/') {
        return Some(PathBuf::from(uri));
    }
    super::uri::path_of_uri(uri)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::file_manager::file_uri;
    use crate::linux::uri::path_of_uri as uri_path;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    #[test]
    fn file_uris_give_their_paths() {
        assert_eq!(
            uri_path("file:///home/a/b.txt"),
            Some(PathBuf::from("/home/a/b.txt"))
        );
        assert_eq!(
            uri_path("FILE://localhost/tmp/a%20b/%E6%96%87"),
            Some(PathBuf::from("/tmp/a b/文"))
        );
        assert_eq!(uri_path("file:///"), Some(PathBuf::from("/")));
        // Other hosts and schemes name no local path.
        assert_eq!(uri_path("file://server/share"), None);
        assert_eq!(uri_path("smb://server/share"), None);
        assert_eq!(uri_path("/plain/path"), None);
    }

    #[test]
    fn paths_come_back_from_their_uris() {
        for path in ["/tmp/a b/#1%/文件", "/x/(1)+y@z", "/"] {
            let path = Path::new(path);
            assert_eq!(uri_path(&file_uri(path)).as_deref(), Some(path));
        }
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/p/\xff"));
        assert_eq!(uri_path(&file_uri(odd)).as_deref(), Some(odd));
    }

    #[test]
    fn calls_take_plain_paths_too() {
        assert_eq!(path_of("/etc/hosts"), Some(PathBuf::from("/etc/hosts")));
        assert_eq!(
            path_of("file:///etc/hosts"),
            Some(PathBuf::from("/etc/hosts"))
        );
        assert_eq!(path_of("https://example.com/"), None);
    }
}
