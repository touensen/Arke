// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Phones and other portable devices (#292), as remote locations `mtp://<device>/<path>`.
//!
//! Windows talks to them through Windows Portable Devices (WPD), its own MTP driver stack and
//! API (`wpd.rs`); nothing third-party. A device has no file paths: every object has an id the
//! device hands out, and folders have to be listed to learn their children's ids. The backend
//! keeps the ids it has seen by path, so a path resolves without listing every folder above it
//! each time.
//!
//! Writing (#737) goes as far as the device says it may, never further: each storage says whether
//! it is read-only, and the device which commands it has ([`Access`]). What it can't do isn't
//! offered, and is refused before anything is written. Nothing here depends on the device being a
//! phone: an e-book reader, a camera or a player says the same things the same way.
//!
//! A copy between a device's folders goes by way of the PC, though MTP has a command for it: the
//! phone makes the copy, but Windows' driver doesn't add it to a folder it has listed, so it
//! stayed out of sight until the phone was plugged in again (seen on a Pixel 8 Pro). A move, a new
//! file and a new folder do show up.
//!
//! MTP does one thing at a time and is slow; a phone with its screen locked refuses access
//! ([`RemoteError::Locked`]), and an Android phone shares its files only in "File transfer" mode.
//! An iPhone shows its photos (DCIM) only, read-only.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::time::SystemTime;

use arke_core::{Entry, EntryKind};
use parking_lot::Mutex;

use crate::error::{RemoteError, RemoteResult};
use crate::hub::TransferSink;

/// A device connected now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Its key: the host of its `mtp://` locations (see [`device_key`]).
    pub key: String,
    /// The name it gives itself ("Pixel 7").
    pub name: String,
}

/// One file or folder on a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    /// File name (what the phone shows).
    pub name: String,
    /// A folder (or a storage, which the device root lists).
    pub is_folder: bool,
    /// Size in bytes; 0 for folders.
    pub size: u64,
    /// Last change, when the device says.
    pub modified: Option<SystemTime>,
}

impl Object {
    /// As a directory entry.
    pub fn entry(&self) -> Entry {
        Entry::new(
            self.name.as_str(),
            if self.is_folder {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            if self.is_folder { 0 } else { self.size },
            self.modified,
            0,
        )
    }
}

/// What a storage lets be done, by its own word (WPD's storage access capability).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageAccess {
    /// Anything can be changed.
    ReadWrite,
    /// Nothing can be changed (a locked memory card).
    ReadOnly,
    /// Items can be deleted, nothing written (an iPhone's photos, many cameras).
    ReadOnlyDeletable,
}

impl StorageAccess {
    /// From the value the device gives (0, 1, 2). One that gives none is taken at its commands'
    /// word: MTP has every storage say it, so a missing one is the driver's, not a refusal.
    pub const fn from_code(code: Option<u32>) -> Self {
        match code {
            Some(1) => Self::ReadOnly,
            Some(2) => Self::ReadOnlyDeletable,
            _ => Self::ReadWrite,
        }
    }
}

/// The commands a device has, of those that change what is on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one per command, as the device lists them"
)]
pub struct Commands {
    /// Creates a file with its content.
    pub create_files: bool,
    /// Creates an object without content (a folder).
    pub create_folders: bool,
    /// Deletes objects.
    pub delete: bool,
    /// Sets an object's properties: its file name, for a rename.
    pub set_properties: bool,
    /// Moves objects between its folders itself.
    pub moves: bool,
}

/// What can be done in one storage of a device, from what it says ([`Access::of`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one per kind of change, each offered or not on its own"
)]
pub struct Access {
    /// Files and folders can go in: copy, move in, new folder.
    pub create: bool,
    /// Items can be deleted (for good: a device has no Recycle Bin).
    pub delete: bool,
    /// Items can be renamed.
    pub rename: bool,
    /// The device moves items between its folders itself; otherwise they go by way of the PC.
    pub moves: bool,
    /// Free bytes in the storage, when the device says.
    pub free: Option<u64>,
}

impl Access {
    /// Everything (a fake device's start).
    pub const ALL: Self = Self {
        create: true,
        delete: true,
        rename: true,
        moves: true,
        free: None,
    };

    /// What the storage's access and the device's commands allow together.
    pub const fn of(storage: StorageAccess, commands: Commands, free: Option<u64>) -> Self {
        let writes = matches!(storage, StorageAccess::ReadWrite);
        let deletes = !matches!(storage, StorageAccess::ReadOnly);
        Self {
            create: writes && commands.create_files && commands.create_folders,
            delete: deletes && commands.delete,
            rename: writes && commands.set_properties,
            moves: writes && commands.moves,
            free,
        }
    }

    /// Whether anything at all in the storage can be changed.
    pub const fn changes_anything(self) -> bool {
        self.create || self.delete || self.rename
    }
}

/// Why a write failed ([`Portable::write`]), and whether the device may hold part of the file by
/// then: MTP announces a file before its bytes, so a write cut off after that leaves something.
#[derive(Debug)]
pub struct WriteFailure {
    /// What went wrong.
    pub error: RemoteError,
    /// The file was begun on the device: part of it may be there.
    pub begun: bool,
}

impl WriteFailure {
    /// Refused before anything was on the device.
    pub const fn before(error: RemoteError) -> Self {
        Self {
            error,
            begun: false,
        }
    }

    /// Failed once the file was begun.
    pub const fn after(error: RemoteError) -> Self {
        Self { error, begun: true }
    }
}

/// A file about to be written to a device ([`Portable::write`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewFile {
    /// Its size in bytes.
    pub len: u64,
    /// When the original last changed, which the copy keeps; `None`: it is dated now.
    pub modified: Option<SystemTime>,
}

/// What Arke needs from the devices: the WPD backend, or a fake one in tests.
///
/// The changes come with defaults that refuse ([`RemoteError::ReadOnly`]), for devices reached in
/// ways that can only read.
pub trait Portable: Send + Sync {
    /// The devices connected now.
    fn devices(&self) -> RemoteResult<Vec<Device>>;
    /// The contents of `path` (`/`-separated; `/` lists the device's storages).
    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>>;
    /// One item.
    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object>;
    /// The small picture the device has of a photo or video (a JPEG, as a rule); `None` when it
    /// has none.
    fn thumbnail(&self, device: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        let _ = (device, path);
        Ok(None)
    }
    /// Copies the file at `path` into `out`, at most `max` bytes, reporting to `sink`; returns
    /// the bytes copied.
    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64>;

    /// What can be done in the storage `path` is in; nothing at the device's top, which holds
    /// only its storages. Asks the device each time (free space changes).
    fn access(&self, device: &str, path: &str) -> RemoteResult<Access> {
        let _ = (device, path);
        Ok(Access::default())
    }

    /// Creates the folder `path`; [`RemoteError::Exists`] when its name is taken.
    fn create_folder(&self, device: &str, path: &str) -> RemoteResult<()> {
        let _ = (device, path);
        Err(RemoteError::ReadOnly)
    }

    /// Writes the `len` bytes of `reader` as the new file `path`, reporting to `sink`; returns
    /// the size the device has for it afterwards. It is dated `modified`, the original's last
    /// change, when known; else now. [`RemoteError::Exists`] when the name is taken, before
    /// anything is written. A failure after the file was begun may leave part of it on the
    /// device ([`WriteFailure::begun`]): the caller removes it.
    fn write(
        &self,
        device: &str,
        path: &str,
        reader: &mut dyn Read,
        file: NewFile,
        sink: &dyn TransferSink,
    ) -> Result<u64, WriteFailure> {
        let _ = (device, path, reader, file, sink);
        Err(WriteFailure::before(RemoteError::ReadOnly))
    }

    /// Deletes the file `path`, or the folder when nothing is left in it.
    fn delete(&self, device: &str, path: &str) -> RemoteResult<()> {
        let _ = (device, path);
        Err(RemoteError::ReadOnly)
    }

    /// Gives `path` the name `name` in its folder.
    fn rename(&self, device: &str, path: &str, name: &str) -> RemoteResult<()> {
        let _ = (device, path, name);
        Err(RemoteError::ReadOnly)
    }

    /// Moves `path` into the folder `folder`, under its name, on the device itself;
    /// [`RemoteError::Unsupported`] when the device can't.
    fn move_into(&self, device: &str, path: &str, folder: &str) -> RemoteResult<()> {
        let _ = (device, path, folder);
        Err(RemoteError::ReadOnly)
    }

    /// Whether a request to the device has had no answer for [`STALL_AFTER`]: Windows' driver is
    /// reading everything on the device again and answers nothing else meanwhile, for minutes on
    /// a full phone. Memory only: for the UI thread.
    fn stalled(&self, device: &str) -> bool {
        let _ = device;
        false
    }

    /// The user gave up on what was asked of the device while it was stalled (left its folder):
    /// what is waiting for it in Windows' driver is withdrawn where that can be done without
    /// cutting short a transfer or another change. Returns at once.
    fn give_up(&self, device: &str) {
        let _ = device;
    }
}

/// How long a device may be silent on one request before it counts as stalled
/// ([`Portable::stalled`]): a phone answers one in some tens of milliseconds.
pub const STALL_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// What a request asks of a device: only looking, or a change or transfer that must not be cut
/// short by another one being given up on ([`Portable::give_up`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Errand {
    /// A listing, an item, a thumbnail, what a storage allows.
    Look,
    /// A file read or written, or anything changed.
    Work,
}

/// The requests waiting on each device and what each is for, by request number: whether giving
/// up on some of them may withdraw what is waiting in the driver ([`Self::all_looks`]).
#[derive(Default)]
pub struct Waiting {
    by_device: HashMap<String, HashMap<u64, Errand>>,
}

impl Waiting {
    /// Request `id` is waiting on `device`.
    pub fn add(&mut self, device: &str, id: u64, errand: Errand) {
        self.by_device
            .entry(device.to_owned())
            .or_default()
            .insert(id, errand);
    }

    /// Request `id` is answered (or was never sent).
    pub fn remove(&mut self, id: u64) {
        self.by_device.retain(|_, waiting| {
            waiting.remove(&id);
            !waiting.is_empty()
        });
    }

    /// Whether anything is waiting on `device`, and all of it only looks: then nothing is cut
    /// short when the device's requests are withdrawn.
    pub fn all_looks(&self, device: &str) -> bool {
        self.by_device
            .get(device)
            .is_some_and(|waiting| waiting.values().all(|e| *e == Errand::Look))
    }

    /// The devices something is waiting on.
    pub fn devices(&self) -> Vec<String> {
        self.by_device.keys().cloned().collect()
    }

    /// Whether nothing is waiting on any device.
    pub fn is_empty(&self) -> bool {
        self.by_device.is_empty()
    }
}

/// No devices (other platforms; tests that don't need any).
pub struct NoDevices;

impl Portable for NoDevices {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        Ok(Vec::new())
    }
    fn list(&self, _: &str, _: &str) -> RemoteResult<Vec<Object>> {
        Err(RemoteError::NotFound)
    }
    fn stat(&self, _: &str, _: &str) -> RemoteResult<Object> {
        Err(RemoteError::NotFound)
    }
    fn read(
        &self,
        _: &str,
        _: &str,
        _: &mut dyn Write,
        _: u64,
        _: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        Err(RemoteError::NotFound)
    }
}

/// The key of the device with PnP id `pnp_id` and name `name`: the name in lower case letters,
/// digits and dashes, then six hex digits of a hash of the id, so two phones of the same model
/// differ and a location keeps pointing at its phone (`pixel-7-3fa2c1`).
pub fn device_key(name: &str, pnp_id: &str) -> String {
    use sha2::Digest as _;
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let hash = sha2::Sha256::digest(pnp_id.to_ascii_lowercase().as_bytes());
    let tail = arke_core::format::hex(&hash[..3]);
    if slug.is_empty() {
        format!("device-{tail}")
    } else {
        format!("{slug}-{tail}")
    }
}

/// What the device list knows of a device before anything is opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Its PnP device-interface path (what WPD calls the device id).
    pub pnp_id: String,
}

/// Whether a device belongs under the portable devices (#437). Windows also shows every disk
/// volume that has a drive letter (USB sticks, external disks, card-reader media, even floppy
/// slots) to WPD, through its bus enumerator (`SWD#WPDBUSENUM...`, the WPD mass-storage
/// driver); those are drives and already listed as such, which is how File Explorer treats them.
/// Phones and cameras (MTP/PTP) come from the USB stack instead (`USB#VID_...`). So the device
/// itself decides: no names, and nothing is opened.
pub fn is_portable(info: &DeviceInfo) -> bool {
    let id = info.pnp_id.to_ascii_lowercase();
    let id = id.trim_start_matches(['\\', '?']);
    !id.starts_with("swd#wpdbusenum")
}

/// `/a/b` -> `["a", "b"]`; `/` -> `[]`.
pub fn segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// `/a/b` -> `("/a", "b")`, `/a` -> `("/", "a")`; `None` for the device's top.
pub fn parent_and_name(path: &str) -> Option<(String, &str)> {
    let names = segments(path);
    let (name, parent) = names.split_last()?;
    Some((format!("/{}", parent.join("/")), *name))
}

/// `name` in the folder `folder` (`/`-separated paths).
pub fn child_path(folder: &str, name: &str) -> String {
    if segments(folder).is_empty() {
        format!("/{name}")
    } else {
        format!("{}/{name}", folder.trim_end_matches('/'))
    }
}

/// The storage `path` is in (`/Internal shared storage`); `None` at the device's top.
pub fn storage_of(path: &str) -> Option<&str> {
    segments(path).first().copied()
}

/// What each device's storages let be done, as they said when last asked (#737): for what has
/// to know at once without asking a device, a drop or a menu. A device's top takes nothing.
#[derive(Default)]
pub struct AccessBook {
    /// By device key, then storage name.
    known: Mutex<HashMap<String, HashMap<String, Access>>>,
}

impl AccessBook {
    /// What the device said of the storage `path` is in; `None` when it hasn't been asked yet.
    pub fn get(&self, device: &str, path: &str) -> Option<Access> {
        let Some(storage) = storage_of(path) else {
            return Some(Access::default());
        };
        self.known.lock().get(device)?.get(storage).copied()
    }

    /// Notes what the device said of `storage`.
    pub fn set(&self, device: &str, storage: &str, access: Access) {
        self.known
            .lock()
            .entry(device.to_owned())
            .or_default()
            .insert(storage.to_owned(), access);
    }

    /// Forgets a device that went away: it may come back read-only.
    pub fn forget(&self, device: &str) {
        self.known.lock().remove(device);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_keys_are_readable_and_tell_twin_phones_apart() {
        let a = device_key("Pixel 7", r"\\?\usb#vid_18d1&pid_4ee1#ABC#{6ac27878}");
        let b = device_key("Pixel 7", r"\\?\usb#vid_18d1&pid_4ee1#XYZ#{6ac27878}");
        assert!(
            a.starts_with("pixel-7-") && a.len() == "pixel-7-".len() + 6,
            "{a}"
        );
        assert_ne!(a, b);
        assert_eq!(
            a,
            device_key("Pixel 7", r"\\?\USB#VID_18D1&PID_4EE1#abc#{6AC27878}"),
            "the id's case doesn't matter"
        );
        assert!(device_key("小米 13", "x").starts_with("13-"));
        assert!(device_key("相機", "x").starts_with("device-"));
        // A valid host for a location.
        let url = format!("mtp://{a}/DCIM");
        assert!(arke_core::remote::RemoteUrl::parse_input(&url).is_some());
    }

    fn info(id: &str) -> DeviceInfo {
        DeviceInfo { pnp_id: id.into() }
    }

    #[test]
    fn disk_volumes_are_not_portable_devices() {
        let iface = "{6ac27878-a6fa-4155-ba85-f98f491d4f33}";
        // An MTP phone.
        assert!(is_portable(&info(&format!(
            r"\\?\usb#vid_18d1&pid_4ee1#0a1b2c#{iface}"
        ))));
        // A camera (PTP) is the same kind of USB device.
        assert!(is_portable(&info(&format!(
            r"\\?\USB#VID_04A9&PID_32B4#5&1f2e3d#{iface}"
        ))));
        // A mass-storage stick with a drive letter, and card-reader media in a slot.
        assert!(!is_portable(&info(&format!(
            r"\\?\swd#wpdbusenum#{{a1b2c3d4-0000-0000-0000-806e6f6e6963}}#0000000000100000#{iface}"
        ))));
        assert!(!is_portable(&info(&format!(
            r"\\?\SWD#WPDBUSENUMROOT#UMB#2&37C186B&0&STORAGE#VOLUME#_??_USBSTOR#{iface}"
        ))));
        // A reader with no media has no volume, hence no WPD device: nothing is listed for it.
        let listed: Vec<_> = [
            info(&format!(r"\\?\usb#vid_18d1&pid_4ee1#0a1b2c#{iface}")),
            info(&format!(
                r"\\?\swd#wpdbusenum#{{b1}}#0000000000100000#{iface}"
            )),
        ]
        .into_iter()
        .filter(is_portable)
        .collect();
        assert_eq!(listed.len(), 1);
    }

    #[test]
    fn paths_split_into_names() {
        assert_eq!(segments("/"), Vec::<&str>::new());
        assert_eq!(
            segments("/Internal shared storage/DCIM"),
            ["Internal shared storage", "DCIM"]
        );
        assert_eq!(
            parent_and_name("/Internal shared storage/DCIM"),
            Some(("/Internal shared storage".to_owned(), "DCIM"))
        );
        assert_eq!(parent_and_name("/Card"), Some(("/".to_owned(), "Card")));
        assert_eq!(parent_and_name("/"), None);
        assert_eq!(child_path("/", "Card"), "/Card");
        assert_eq!(child_path("/Card/DCIM", "a.jpg"), "/Card/DCIM/a.jpg");
        assert_eq!(storage_of("/Card/DCIM"), Some("Card"));
        assert_eq!(storage_of("/"), None);
    }

    /// What a device allows comes from its storage and its commands together: a phone, an
    /// iPhone's photos, a locked memory card, and a reader without moves on the device.
    #[test]
    fn what_a_device_allows_follows_what_it_says() {
        let every = Commands {
            create_files: true,
            create_folders: true,
            delete: true,
            set_properties: true,
            moves: true,
        };
        let phone = Access::of(StorageAccess::from_code(Some(0)), every, Some(5));
        assert_eq!(
            phone,
            Access {
                free: Some(5),
                ..Access::ALL
            }
        );
        let photos = Access::of(StorageAccess::from_code(Some(2)), every, None);
        assert_eq!(
            photos,
            Access {
                delete: true,
                ..Access::default()
            }
        );
        assert!(photos.changes_anything());
        let card = Access::of(StorageAccess::from_code(Some(1)), every, None);
        assert!(!card.changes_anything());
        let reader = Commands {
            moves: false,
            ..every
        };
        let reader = Access::of(StorageAccess::from_code(None), reader, None);
        assert!(reader.create && reader.rename && reader.delete);
        assert!(!reader.moves);
        let no_folders = Commands {
            create_folders: false,
            ..every
        };
        assert!(!Access::of(StorageAccess::ReadWrite, no_folders, None).create);
    }

    /// Giving up on a stalled device withdraws its requests only while all of them only look: a
    /// listing left behind never cuts short a copy waiting on the same device.
    #[test]
    fn only_looks_are_withdrawn() {
        let mut waiting = Waiting::default();
        assert!(!waiting.all_looks("phone"), "nothing waits");
        waiting.add("phone", 1, Errand::Look);
        waiting.add("phone", 2, Errand::Look);
        waiting.add("reader", 3, Errand::Work);
        assert!(waiting.all_looks("phone"));
        assert!(!waiting.all_looks("reader"));
        waiting.add("phone", 4, Errand::Work);
        assert!(!waiting.all_looks("phone"), "a copy waits too");
        waiting.remove(4);
        assert!(waiting.all_looks("phone"));
        waiting.remove(3);
        assert_eq!(waiting.devices(), ["phone"]);
        waiting.remove(1);
        waiting.remove(2);
        assert!(waiting.is_empty());
    }

    #[test]
    fn the_book_knows_storages_once_told_and_forgets_devices() {
        let book = AccessBook::default();
        assert_eq!(book.get("phone", "/Card/DCIM"), None);
        assert_eq!(book.get("phone", "/"), Some(Access::default()));
        book.set("phone", "Card", Access::ALL);
        assert_eq!(book.get("phone", "/Card/DCIM"), Some(Access::ALL));
        assert_eq!(book.get("phone", "/Internal"), None);
        assert_eq!(book.get("other", "/Card"), None);
        book.forget("phone");
        assert_eq!(book.get("phone", "/Card"), None);
    }
}
