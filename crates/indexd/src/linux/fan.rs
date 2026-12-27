// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! fanotify, reporting folders by handle and items by name (`FAN_REPORT_DFID_NAME`): what the
//! service follows a whole file system with. Needs `CAP_SYS_ADMIN`.
//!
//! Each event says "something named N in the folder with handle H changed". The handle is turned
//! into the folder's path by opening it ([`Resolver`]), which needs `CAP_DAC_READ_SEARCH`. A
//! folder gone by then has no path: its deletion comes as an event of its own, from its parent.

use std::collections::HashMap;
use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use arke_core::journal::Change;

/// What the service asks fanotify for: items created, deleted, moved, written to and with their
/// times or permissions changed, folders included. Not `FAN_CLOSE_WRITE`: the writes already
/// say so.
const MASK: u64 = libc::FAN_CREATE
    | libc::FAN_DELETE
    | libc::FAN_MOVED_FROM
    | libc::FAN_MOVED_TO
    | libc::FAN_MODIFY
    | libc::FAN_ATTRIB
    | libc::FAN_ONDIR;
/// The most folder paths remembered: the folders written to lately.
const CACHE_MAX: usize = 1 << 16;
/// The fixed part of an event (`struct fanotify_event_metadata`).
const META_LEN: usize = 24;
/// The fixed part of a folder handle record: its header, the file system's ID and the handle's
/// length and type.
const FID_LEN: usize = 4 + 8 + 8;
/// `FAN_EVENT_INFO_TYPE_FID`, `_DFID_NAME`, `_DFID`.
const INFO_FID: u8 = 1;
const INFO_DFID_NAME: u8 = 2;
const INFO_DFID: u8 = 3;

/// One fanotify group, following one file system.
pub(crate) struct Fan(OwnedFd);

impl Fan {
    /// A new group, read without blocking; its queue has no limit (the service's memory limit is
    /// its limit), so no change is dropped while the service is busy.
    pub(crate) fn new() -> io::Result<Self> {
        let flags = libc::FAN_CLASS_NOTIF
            | libc::FAN_CLOEXEC
            | libc::FAN_NONBLOCK
            | libc::FAN_UNLIMITED_QUEUE
            | libc::FAN_REPORT_DFID_NAME;
        // SAFETY: plain flags; the result is checked.
        let fd = unsafe {
            libc::fanotify_init(flags, (libc::O_RDONLY | libc::O_LARGEFILE) as libc::c_uint)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fanotify_init returned a new descriptor only this owns.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Follows the whole file system `path` is on. btrfs refuses a subvolume with `EXDEV`.
    pub(crate) fn mark_file_system(&self, path: &Path) -> io::Result<()> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the group's descriptor is open; path is NUL-terminated and lives across the call.
        let marked = unsafe {
            libc::fanotify_mark(
                self.0.as_raw_fd(),
                libc::FAN_MARK_ADD | libc::FAN_MARK_FILESYSTEM,
                MASK,
                libc::AT_FDCWD,
                path.as_ptr(),
            )
        };
        if marked < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn fd(&self) -> libc::c_int {
        self.0.as_raw_fd()
    }

    /// Reads what's queued into `buf`: `Ok(0)` when nothing is.
    pub(crate) fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: reads at most buf.len() bytes into buf.
        let got = unsafe { libc::read(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if got < 0 {
            let err = io::Error::last_os_error();
            return match err.kind() {
                io::ErrorKind::WouldBlock => Ok(0),
                _ => Err(err),
            };
        }
        Ok(got as usize)
    }
}

/// One event, as read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// The queue overflowed: changes were dropped.
    Overflow,
    /// The item `name` in the folder `dir` changed (`name` empty: the folder itself).
    Named {
        mask: u64,
        /// The folder's handle: its length, type and bytes, as `struct file_handle` has them.
        dir: Vec<u8>,
        name: OsString,
    },
}

/// The events in what [`Fan::read`] gave; what can't be read is left out.
pub(crate) fn parse(mut buf: &[u8]) -> Vec<Event> {
    let mut events = Vec::new();
    while buf.len() >= META_LEN {
        let len = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let meta_len = usize::from(u16::from_ne_bytes([buf[6], buf[7]]));
        if len < META_LEN || len > buf.len() || meta_len < META_LEN || meta_len > len {
            break;
        }
        let mut mask = [0u8; 8];
        mask.copy_from_slice(&buf[8..16]);
        let mask = u64::from_ne_bytes(mask);
        if mask & libc::FAN_Q_OVERFLOW != 0 {
            events.push(Event::Overflow);
        } else if let Some(event) = named(mask, &buf[meta_len..len]) {
            events.push(event);
        }
        buf = &buf[len..];
    }
    events
}

/// The folder and name of an event from its records.
fn named(mask: u64, mut info: &[u8]) -> Option<Event> {
    while info.len() >= 4 {
        let kind = info[0];
        let len = usize::from(u16::from_ne_bytes([info[2], info[3]]));
        if len < 4 || len > info.len() {
            return None;
        }
        let record = &info[..len];
        info = &info[len..];
        if !matches!(kind, INFO_DFID_NAME | INFO_DFID | INFO_FID) || record.len() < FID_LEN {
            continue;
        }
        let bytes = u32::from_ne_bytes([record[12], record[13], record[14], record[15]]) as usize;
        let end = (FID_LEN).checked_add(bytes)?;
        let dir = record.get(12..end)?.to_vec();
        let name = match kind {
            INFO_DFID_NAME => {
                let raw = &record[end..];
                let raw = &raw[..raw.iter().position(|b| *b == 0).unwrap_or(raw.len())];
                if raw == b"." { &[][..] } else { raw }
            }
            _ => &[][..],
        };
        return Some(Event::Named {
            mask,
            dir,
            name: OsStr::from_bytes(name).to_os_string(),
        });
    }
    None
}

/// Folder handles to paths, through one mount of the file system.
///
/// The mount's folder is open only while a batch of events is turned into paths
/// ([`Resolver::release`] after each): held open, it would keep the disk from being unmounted
/// ("target is busy").
pub(crate) struct Resolver {
    point: CString,
    mount: Option<OwnedFd>,
    cache: HashMap<Vec<u8>, PathBuf>,
}

impl Resolver {
    /// Opens folder handles through the mount at `point`, which must be open-able now.
    pub(crate) fn new(point: &Path) -> io::Result<Self> {
        let mut resolver = Self {
            point: CString::new(point.as_os_str().as_bytes())?,
            mount: None,
            cache: HashMap::new(),
        };
        resolver.mount()?;
        resolver.release();
        Ok(resolver)
    }

    fn mount(&mut self) -> io::Result<libc::c_int> {
        if let Some(fd) = &self.mount {
            return Ok(fd.as_raw_fd());
        }
        // SAFETY: point is NUL-terminated and lives across the call; the result is checked.
        let fd = unsafe {
            libc::open(
                self.point.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: open returned a new descriptor only this owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let raw = fd.as_raw_fd();
        self.mount = Some(fd);
        Ok(raw)
    }

    /// Closes the mount's folder until the next batch.
    pub(crate) fn release(&mut self) {
        self.mount = None;
    }

    /// The paths remembered may be wrong now: a folder was moved or deleted.
    pub(crate) fn forget(&mut self) {
        self.cache.clear();
    }

    /// The folder's path (as the service sees it), `None` once it's gone.
    pub(crate) fn path(&mut self, handle: &[u8]) -> Option<PathBuf> {
        if let Some(path) = self.cache.get(handle) {
            return Some(path.clone());
        }
        let mount = self.mount().ok()?;
        let path = open(mount, handle)?;
        if self.cache.len() >= CACHE_MAX {
            self.cache.clear();
        }
        self.cache.insert(handle.to_vec(), path.clone());
        Some(path)
    }
}

/// The path of the folder with `handle`, opened through the mount `mount`.
fn open(mount: libc::c_int, handle: &[u8]) -> Option<PathBuf> {
    // `struct file_handle` is aligned as its u32 length: copy it into u32s.
    let mut aligned = vec![0u32; handle.len().div_ceil(4)];
    // SAFETY: aligned has at least handle.len() bytes; the two don't overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(
            handle.as_ptr(),
            aligned.as_mut_ptr().cast::<u8>(),
            handle.len(),
        );
    }
    // SAFETY: aligned holds a whole file_handle as fanotify gave it (length, type, bytes); the
    // mount descriptor is open; the result is checked.
    let fd = unsafe {
        libc::open_by_handle_at(
            mount,
            aligned.as_mut_ptr().cast(),
            libc::O_PATH | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: open_by_handle_at returned a new descriptor only this owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let link = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok()?;
    super::mounts::live_path(link.into_os_string())
}

/// The changes events say, as paths the service sees (for [`super::mounts`] to turn into those
/// Arke sees). `Err` when the queue overflowed.
pub(crate) fn changes(events: Vec<Event>, resolver: &mut Resolver) -> Result<Vec<Change>, ()> {
    let mut out = Vec::with_capacity(events.len());
    for event in events {
        let Event::Named { mask, dir, name } = event else {
            return Err(());
        };
        let folder_moved = mask & libc::FAN_ONDIR != 0
            && mask & (libc::FAN_MOVED_FROM | libc::FAN_MOVED_TO | libc::FAN_DELETE) != 0;
        let Some(folder) = resolver.path(&dir) else {
            continue;
        };
        if folder_moved {
            resolver.forget();
        }
        let path = if name.is_empty() {
            folder
        } else {
            folder.join(name)
        };
        out.push(Change::at(
            path,
            mask & libc::FAN_ONDIR != 0 && mask & libc::FAN_MOVED_TO != 0,
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An event as the kernel writes it: the fixed part, then one folder-handle record.
    fn event(mask: u64, kind: u8, handle: &[u8], name: &[u8]) -> Vec<u8> {
        let mut record = vec![kind, 0, 0, 0];
        record.extend_from_slice(&[0; 8]); // fsid
        record.extend_from_slice(&(handle.len() as u32).to_ne_bytes());
        record.extend_from_slice(&1i32.to_ne_bytes());
        record.extend_from_slice(handle);
        record.extend_from_slice(name);
        record.push(0);
        while record.len() % 4 != 0 {
            record.push(0);
        }
        let record_len = record.len() as u16;
        record[2..4].copy_from_slice(&record_len.to_ne_bytes());
        let mut out = Vec::new();
        out.extend_from_slice(&((META_LEN + record.len()) as u32).to_ne_bytes());
        out.extend_from_slice(&[3, 0]);
        out.extend_from_slice(&(META_LEN as u16).to_ne_bytes());
        out.extend_from_slice(&mask.to_ne_bytes());
        out.extend_from_slice(&(-1i32).to_ne_bytes());
        out.extend_from_slice(&0i32.to_ne_bytes());
        out.extend_from_slice(&record);
        out
    }

    fn handle_of(handle: &[u8]) -> Vec<u8> {
        let mut out = (handle.len() as u32).to_ne_bytes().to_vec();
        out.extend_from_slice(&1i32.to_ne_bytes());
        out.extend_from_slice(handle);
        out
    }

    #[test]
    fn reads_events_with_names_and_folders_themselves() {
        let mut buf = event(libc::FAN_CREATE, INFO_DFID_NAME, &[1, 2, 3, 4, 5], b"a.txt");
        buf.extend(event(
            libc::FAN_MOVED_TO | libc::FAN_ONDIR,
            INFO_DFID_NAME,
            &[9; 8],
            "新資料夾".as_bytes(),
        ));
        buf.extend(event(libc::FAN_ATTRIB, INFO_DFID_NAME, &[7; 8], b"."));
        buf.extend(event(libc::FAN_ATTRIB, INFO_DFID, &[7; 8], b""));
        let events = parse(&buf);
        assert_eq!(
            events,
            vec![
                Event::Named {
                    mask: libc::FAN_CREATE,
                    dir: handle_of(&[1, 2, 3, 4, 5]),
                    name: "a.txt".into(),
                },
                Event::Named {
                    mask: libc::FAN_MOVED_TO | libc::FAN_ONDIR,
                    dir: handle_of(&[9; 8]),
                    name: "新資料夾".into(),
                },
                Event::Named {
                    mask: libc::FAN_ATTRIB,
                    dir: handle_of(&[7; 8]),
                    name: OsString::new(),
                },
                Event::Named {
                    mask: libc::FAN_ATTRIB,
                    dir: handle_of(&[7; 8]),
                    name: OsString::new(),
                },
            ]
        );
    }

    #[test]
    fn an_overflow_and_damaged_events_are_told_apart() {
        let mut overflow = event(libc::FAN_Q_OVERFLOW, INFO_DFID_NAME, &[1; 8], b"x");
        // An overflow has no records.
        overflow.truncate(META_LEN);
        overflow[0..4].copy_from_slice(&(META_LEN as u32).to_ne_bytes());
        assert_eq!(parse(&overflow), vec![Event::Overflow]);
        // Lengths past the end.
        let mut lie = event(libc::FAN_CREATE, INFO_DFID_NAME, &[1; 8], b"x");
        lie[0..4].copy_from_slice(&9999u32.to_ne_bytes());
        assert_eq!(parse(&lie), vec![]);
        let mut lie = event(libc::FAN_CREATE, INFO_DFID_NAME, &[1; 8], b"x");
        lie[META_LEN + 12..META_LEN + 16].copy_from_slice(&999u32.to_ne_bytes());
        assert_eq!(parse(&lie), vec![]);
        assert_eq!(parse(&[0; 10]), vec![]);
    }

    /// The real thing, as root (the container tests): a file system followed from a mark on it,
    /// folder handles turned into paths.
    #[test]
    fn follows_a_file_system_as_root() {
        // SAFETY: no arguments.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let fan = Fan::new().unwrap();
        fan.mark_file_system(&root).unwrap();
        // Through the temporary folder's own mount (`/tmp` may be a file system of its own).
        let mut resolver = Resolver::new(&root).unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), b"x").unwrap();
        std::fs::rename(root.join("sub"), root.join("moved")).unwrap();
        let mut buf = vec![0u8; 1 << 16];
        let mut got = Vec::new();
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(2) {
            let n = fan.read(&mut buf).unwrap();
            got.extend(changes(parse(&buf[..n]), &mut resolver).unwrap());
            if got.iter().any(|c| c.path == root.join("moved")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let ours: Vec<_> = got.iter().filter(|c| c.path.starts_with(&root)).collect();
        assert!(
            ours.iter()
                .any(|c| c.path == root.join("sub") && !c.moved_in),
            "{ours:?}"
        );
        assert!(
            ours.iter()
                .any(|c| c.path == root.join("moved") && c.moved_in),
            "{ours:?}"
        );
        // The file's folder was renamed before the events were read: it comes under the new name.
        assert!(
            ours.iter().any(|c| c.path == root.join("moved/a.txt")),
            "{ours:?}"
        );
    }
}
