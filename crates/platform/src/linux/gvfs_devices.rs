// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Phones and cameras on Linux, through gvfs: where the desktop (GNOME, Cinnamon, XFCE, MATE; not
//! KDE, which has its own) mounts an MTP phone or a PTP camera, `gvfsd-fuse` shows it as a folder
//! of its own, `/run/user/<uid>/gvfs/mtp:host=<name>` (or `gphoto2:host=...`), with a folder for
//! each storage in it. This reads those folders as Arke's portable devices ([`Portable`], what
//! WPD is on Windows), so a phone is a place under This PC whose locations are `mtp://<key>/...`,
//! browsed, copied from and previewed, and, as on Windows, never written to.
//!
//! Only what gvfs has mounted is found: the desktop mounts a phone when it is plugged in and
//! unlocked (Nautilus, the file chooser or `gio mount` start it). A phone with its screen
//! locked mounts but lists nothing, which looks like an empty storage list.
//!
//! The device's name is the display name gvfs gives the mount (its `MountTracker` on the session
//! bus, "Pixel 7"); without the bus it is the folder's name decoded.

use std::collections::HashMap;
use std::io::{Read as _, Write};
use std::path::{Component, Path, PathBuf};

use arke_remote::TransferSink;
use arke_remote::error::{RemoteError, RemoteResult};
use arke_remote::mtp::{Device, Object, Portable, device_key, segments};
use serde::Deserialize;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Type};

use super::uri::decode;
use crate::DriveEvent;

/// The mount types of gvfs that are phones and cameras.
const TYPES: [&str; 2] = ["mtp", "gphoto2"];

/// The devices gvfs has mounted, read from its folder.
pub struct Gvfs {
    /// Where `gvfsd-fuse` shows the mounts.
    root: PathBuf,
    /// Whether to ask gvfs for the mounts' display names (not in tests).
    ask_bus: bool,
}

impl Default for Gvfs {
    fn default() -> Self {
        Self::new()
    }
}

/// Where `gvfsd-fuse` shows the current user's mounts: `gvfs` in their runtime folder.
pub fn gvfs_root() -> PathBuf {
    // SAFETY: `getuid` takes nothing and cannot fail.
    let uid = unsafe { libc::getuid() };
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    runtime.join("gvfs")
}

impl Gvfs {
    /// gvfs's folder of the current user.
    pub fn new() -> Self {
        Self {
            root: gvfs_root(),
            ask_bus: true,
        }
    }

    /// The devices in `root`, named from their folders.
    #[cfg(test)]
    fn in_folder(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            ask_bus: false,
        }
    }

    /// The mounts of phones and cameras: their folder and, when the bus says, their name.
    fn mounts(&self) -> Vec<(PathBuf, String)> {
        let Ok(read) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let names = if self.ask_bus {
            display_names()
        } else {
            HashMap::new()
        };
        let mut out: Vec<(PathBuf, String)> = read
            .flatten()
            .filter_map(|entry| {
                let folder = entry.file_name().to_string_lossy().into_owned();
                let name = readable_name(&folder)?;
                let path = entry.path();
                let name = names.get(&path).cloned().unwrap_or(name);
                Some((path, name))
            })
            .collect();
        out.sort();
        out
    }

    /// The folder of the device with `key`.
    fn folder_of(&self, key: &str) -> RemoteResult<PathBuf> {
        self.mounts()
            .into_iter()
            .find(|(path, name)| key_of(path, name) == key)
            .map(|(path, _)| path)
            .ok_or(RemoteError::DeviceGone)
    }

    /// `path` on the device with `key`, as a path of gvfs's folder. Nothing outside the device
    /// can be named: `..` and the like are refused.
    fn resolve(&self, key: &str, path: &str) -> RemoteResult<PathBuf> {
        let mut out = self.folder_of(key)?;
        for part in segments(path) {
            if !matches!(
                Path::new(part).components().next(),
                Some(Component::Normal(_))
            ) {
                return Err(RemoteError::NotFound);
            }
            out.push(part);
        }
        Ok(out)
    }
}

/// A device's key, from its folder (what tells two phones of one model apart) and its name.
fn key_of(path: &Path, name: &str) -> String {
    let folder = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    device_key(name, &folder)
}

/// The name of the device in the folder `folder` (`mtp:host=Google_Pixel_7_1A2B3C4D5E`), `None`
/// when it is no phone or camera: the host with its escapes undone, underscores as spaces and
/// the serial number at its end left out.
fn readable_name(folder: &str) -> Option<String> {
    let (kind, host) = folder.split_once(":host=")?;
    if !TYPES.contains(&kind) {
        return None;
    }
    let host = String::from_utf8_lossy(&decode(host)).into_owned();
    let mut words: Vec<&str> = host.split('_').filter(|w| !w.is_empty()).collect();
    // The serial: the last word when it has digits and is long enough not to be a model number.
    if words.len() > 1
        && words
            .last()
            .is_some_and(|w| w.len() >= 8 && w.chars().any(|c| c.is_ascii_digit()))
    {
        words.pop();
    }
    let name = words.join(" ");
    Some(if name.is_empty() || name.starts_with('[') {
        // A camera on a USB bus (`[usb:001,004]`) has no name of its own.
        "Camera".to_owned()
    } else {
        name
    })
}

/// How gvfs's `MountTracker.ListMounts` gives a mount.
#[derive(Deserialize, Type)]
struct MountEntry {
    _dbus_id: String,
    _path: OwnedObjectPath,
    display_name: String,
    _stable_name: String,
    _content_types: String,
    _icon: String,
    _symbolic_icon: String,
    _encoding: String,
    _user_visible: bool,
    fuse_mountpoint: Vec<u8>,
    spec: (Vec<u8>, HashMap<String, OwnedValue>),
    _default_location: Vec<u8>,
}

/// The display names gvfs gives its phones and cameras, by their folder.
fn display_names() -> HashMap<PathBuf, String> {
    use std::os::unix::ffi::OsStringExt as _;
    let mut out = HashMap::new();
    let Ok(bus) = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.method_timeout(std::time::Duration::from_secs(2)).build())
    else {
        return out;
    };
    let Ok(reply) = bus.call_method(
        Some("org.gtk.vfs.Daemon"),
        "/org/gtk/vfs/mounttracker",
        Some("org.gtk.vfs.MountTracker"),
        "ListMounts",
        &(),
    ) else {
        return out;
    };
    let Ok(mounts) = reply.body().deserialize::<Vec<MountEntry>>() else {
        return out;
    };
    for mount in mounts {
        let kind = mount
            .spec
            .1
            .get("type")
            .and_then(|v| Vec::<u8>::try_from(v.try_clone().ok()?).ok())
            .map(|b| String::from_utf8_lossy(b.strip_suffix(&[0]).unwrap_or(&b)).into_owned());
        let point = mount
            .fuse_mountpoint
            .strip_suffix(&[0])
            .unwrap_or(&mount.fuse_mountpoint);
        if kind.is_some_and(|k| TYPES.contains(&k.as_str())) && !point.is_empty() {
            out.insert(
                PathBuf::from(std::ffi::OsString::from_vec(point.to_vec())),
                mount.display_name,
            );
        }
    }
    out
}

/// What a failed read of the device's folder means for Arke.
fn failure(err: std::io::Error) -> RemoteError {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::NotFound => RemoteError::NotFound,
        // gvfs gives a phone that is locked or isn't sharing files a refusal.
        ErrorKind::PermissionDenied => RemoteError::Locked,
        _ => RemoteError::Local(err),
    }
}

fn object(name: String, meta: &std::fs::Metadata) -> Object {
    Object {
        name,
        is_folder: meta.is_dir(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        modified: meta.modified().ok(),
    }
}

impl Portable for Gvfs {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        Ok(self
            .mounts()
            .into_iter()
            .map(|(path, name)| Device {
                key: key_of(&path, &name),
                name,
            })
            .collect())
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        let dir = self.resolve(device, path)?;
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(failure)?.flatten() {
            // A thing that can't be read is left out, not a reason to show nothing.
            if let Ok(meta) = std::fs::metadata(entry.path()) {
                out.push(object(
                    entry.file_name().to_string_lossy().into_owned(),
                    &meta,
                ));
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        let at = self.resolve(device, path)?;
        let meta = std::fs::metadata(&at).map_err(failure)?;
        let name = segments(path)
            .last()
            .map_or_else(|| self.folder_name(device), |n| (*n).to_owned());
        Ok(object(name, &meta))
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        let at = self.resolve(device, path)?;
        let mut file = std::fs::File::open(at).map_err(failure)?;
        if file.metadata().map_err(failure)?.is_dir() {
            return Err(RemoteError::Server("not a file".to_owned()));
        }
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        while total < max {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let want = usize::try_from(max - total).map_or(buf.len(), |m| m.min(buf.len()));
            let n = file.read(&mut buf[..want]).map_err(failure)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            sink.add_bytes(n as u64);
            total += n as u64;
        }
        Ok(total)
    }
}

impl Gvfs {
    /// The name of the device's own folder, what its root is called.
    fn folder_name(&self, key: &str) -> String {
        self.mounts()
            .into_iter()
            .find(|(path, name)| key_of(path, name) == key)
            .map_or_else(String::new, |(_, name)| name)
    }
}

/// Tells on `tx` ([`DriveEvent::Phones`]) when gvfs mounts or unmounts anything, from a thread of
/// its own; ends when the bus can't be listened to or the receiver is gone.
pub fn watch(tx: flume::Sender<DriveEvent>) {
    crate::spawn_thread("gvfs-mounts", move || {
        let Ok(bus) = zbus::blocking::Connection::session() else {
            return;
        };
        let Ok(rule) = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.gtk.vfs.MountTracker")
            .map(zbus::match_rule::Builder::build)
        else {
            return;
        };
        let Ok(signals) = zbus::blocking::MessageIterator::for_match_rule(rule, &bus, None) else {
            return;
        };
        for signal in signals {
            if signal.is_ok() && tx.send(DriveEvent::Phones).is_err() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_remote::NoProgress;

    #[test]
    fn folders_of_phones_and_cameras_read_as_names() {
        assert_eq!(
            readable_name("mtp:host=Google_Pixel_7_1A2B3C4D5E").as_deref(),
            Some("Google Pixel 7")
        );
        assert_eq!(
            readable_name("mtp:host=SAMSUNG_SAMSUNG_Android_R58M12ABCDE").as_deref(),
            Some("SAMSUNG SAMSUNG Android")
        );
        // No serial to drop: a model number isn't one.
        assert_eq!(
            readable_name("mtp:host=Nexus_5X").as_deref(),
            Some("Nexus 5X")
        );
        assert_eq!(
            readable_name("gphoto2:host=Canon_Inc._Canon_Digital_Camera").as_deref(),
            Some("Canon Inc. Canon Digital Camera")
        );
        assert_eq!(
            readable_name("gphoto2:host=%5Busb%3A001%2C004%5D").as_deref(),
            Some("Camera")
        );
        // The other mounts and the files gvfs keeps there aren't devices.
        assert_eq!(readable_name("smb-share:server=nas,share=x"), None);
        assert_eq!(readable_name("sftp:host=example.org"), None);
        assert_eq!(readable_name(".hidden"), None);
    }

    /// A folder as gvfsd-fuse shows one phone: a storage with a picture in it.
    fn phone() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a folder");
        let storage = dir
            .path()
            .join("mtp:host=Google_Pixel_7_1A2B3C4D5E/Internal shared storage/DCIM");
        std::fs::create_dir_all(&storage).expect("folders");
        std::fs::write(storage.join("IMG_0001.jpg"), b"jpeg bytes").expect("a file");
        std::fs::write(dir.path().join("smb-share:server=nas,share=x"), b"").expect("a file");
        dir
    }

    #[test]
    fn a_mounted_phone_is_a_device_with_storages_and_files() {
        let dir = phone();
        let gvfs = Gvfs::in_folder(dir.path());
        let devices = gvfs.devices().expect("devices");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "Google Pixel 7");
        assert!(
            devices[0].key.starts_with("google-pixel-7-"),
            "{}",
            devices[0].key
        );
        let key = &devices[0].key;

        let storages = gvfs.list(key, "/").expect("storages");
        assert_eq!(storages.len(), 1);
        assert_eq!(storages[0].name, "Internal shared storage");
        assert!(storages[0].is_folder);
        let files = gvfs
            .list(key, "/Internal shared storage/DCIM")
            .expect("files");
        assert_eq!(
            (files[0].name.as_str(), files[0].size, files[0].is_folder),
            ("IMG_0001.jpg", 10, false)
        );
        let one = gvfs
            .stat(key, "/Internal shared storage/DCIM/IMG_0001.jpg")
            .expect("stat");
        assert_eq!(one.name, "IMG_0001.jpg");
        assert!(gvfs.stat(key, "/").expect("root").is_folder);

        let mut copied = Vec::new();
        let n = gvfs
            .read(
                key,
                "/Internal shared storage/DCIM/IMG_0001.jpg",
                &mut copied,
                1000,
                &NoProgress,
            )
            .expect("read");
        assert_eq!((n, copied.as_slice()), (10, &b"jpeg bytes"[..]));
        let mut head = Vec::new();
        gvfs.read(
            key,
            "/Internal shared storage/DCIM/IMG_0001.jpg",
            &mut head,
            4,
            &NoProgress,
        )
        .expect("head");
        assert_eq!(head, b"jpeg");
    }

    #[test]
    fn nothing_outside_the_device_can_be_named_and_unplugged_ones_are_gone() {
        let dir = phone();
        let gvfs = Gvfs::in_folder(dir.path());
        let key = gvfs.devices().expect("devices")[0].key.clone();
        assert!(matches!(
            gvfs.list(&key, "/../.."),
            Err(RemoteError::NotFound)
        ));
        assert!(matches!(
            gvfs.stat(&key, "/a/../../x"),
            Err(RemoteError::NotFound)
        ));
        assert!(matches!(
            gvfs.list(&key, "/nothing"),
            Err(RemoteError::NotFound)
        ));
        assert!(matches!(
            gvfs.list("other-123456", "/"),
            Err(RemoteError::DeviceGone)
        ));
        // No gvfs folder, no devices.
        let none = Gvfs::in_folder(&dir.path().join("absent"));
        assert!(none.devices().expect("devices").is_empty());
    }

    #[test]
    fn twin_phones_get_keys_of_their_own() {
        let dir = tempfile::tempdir().expect("a folder");
        for serial in ["AAAAAAAA1", "BBBBBBBB2"] {
            std::fs::create_dir(dir.path().join(format!("mtp:host=Pixel_7_{serial}")))
                .expect("dir");
        }
        let devices = Gvfs::in_folder(dir.path()).devices().expect("devices");
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, devices[1].name);
        assert_ne!(devices[0].key, devices[1].key);
    }
}
