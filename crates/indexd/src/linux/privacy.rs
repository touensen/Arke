// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Who is connected, and which changed paths they may hear of: those in a folder they could list
//! themselves. The journal holds every user's changes; root sees them all.
//!
//! A connection's thread takes on the connected user's file system identity (user, group and
//! supplementary groups) for itself alone, with the raw system calls: the C library's wrappers
//! would change every thread of the service. The kernel then checks each folder as it would
//! for that user, ACLs and all, and that thread loses root's right to read everything.

use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The most folders whose answer is remembered.
const SEEN_MAX: usize = 1 << 14;
/// How long an answer is remembered: permissions change.
const SEEN_FOR: Duration = Duration::from_secs(60);
/// The most supplementary groups read from a connection.
const GROUPS_MAX: usize = 1024;

/// The user at the other end of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Peer {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) groups: Vec<u32>,
}

/// Who connected, as the kernel recorded it when they did.
pub(crate) fn peer(stream: &UnixStream) -> io::Result<Peer> {
    let fd = stream.as_raw_fd();
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len are valid for writes and len says cred's size.
    let got = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut groups: Vec<libc::gid_t> = vec![0; GROUPS_MAX];
    let mut len = (groups.len() * size_of::<libc::gid_t>()) as libc::socklen_t;
    // SAFETY: groups and len are valid for writes and len says groups' size in bytes.
    let got = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERGROUPS,
            groups.as_mut_ptr().cast(),
            &raw mut len,
        )
    };
    if got < 0 {
        // Too many groups to tell: none, which hides more, never less.
        log::warn!(
            "can't read uid {}'s groups: {}",
            cred.uid,
            io::Error::last_os_error()
        );
        groups.clear();
    } else {
        groups.truncate(len as usize / size_of::<libc::gid_t>());
    }
    Ok(Peer {
        uid: cred.uid,
        gid: cred.gid,
        groups,
    })
}

/// Makes the calling thread, and only it, open and check files as `peer`.
pub(crate) fn become_peer(peer: &Peer) -> io::Result<()> {
    // SAFETY: setgroups reads groups.len() ids from a live buffer; this thread's credentials only.
    let set =
        unsafe { libc::syscall(libc::SYS_setgroups, peer.groups.len(), peer.groups.as_ptr()) };
    if set < 0 {
        return Err(io::Error::last_os_error());
    }
    // setfsgid and setfsuid say nothing of failing: they return the previous id. Asking again
    // with an impossible id tells what it is now.
    // SAFETY: a plain id; this thread's credentials only.
    unsafe { libc::syscall(libc::SYS_setfsgid, peer.gid) };
    // SAFETY: as above.
    unsafe { libc::syscall(libc::SYS_setfsuid, peer.uid) };
    // SAFETY: as above; -1 changes nothing.
    let gid = unsafe { libc::syscall(libc::SYS_setfsgid, u32::MAX) } as u32;
    // SAFETY: as above.
    let uid = unsafe { libc::syscall(libc::SYS_setfsuid, u32::MAX) } as u32;
    if gid != peer.gid || uid != peer.uid {
        return Err(io::Error::other(format!(
            "can't take on uid {} gid {} (got {uid}, {gid})",
            peer.uid, peer.gid
        )));
    }
    Ok(())
}

/// Which paths the user this thread became may hear of, remembered by folder for a while.
#[derive(Default)]
pub(crate) struct Sight {
    seen: HashMap<PathBuf, bool>,
    since: Option<Instant>,
}

impl Sight {
    /// Whether the user could list the folder `path` is in (whether `path` itself still exists
    /// or not). Not if that folder is gone: then the change that took it away is the one Arke
    /// needs (it drops what was inside), and who could list it can't be told any more.
    pub(crate) fn sees(&mut self, path: &Path) -> bool {
        // `path` changed: if it's a folder, it may be new, gone or have other permissions now.
        self.seen.remove(path);
        let Some(folder) = path.parent() else {
            return true;
        };
        if self.since.is_none_or(|t| t.elapsed() > SEEN_FOR) || self.seen.len() >= SEEN_MAX {
            self.seen.clear();
            self.since = Some(Instant::now());
        }
        if let Some(&sees) = self.seen.get(folder) {
            return sees;
        }
        match can_list(folder) {
            Some(sees) => {
                self.seen.insert(folder.to_path_buf(), sees);
                sees
            }
            // Not remembered: a folder of that name may come back.
            None => false,
        }
    }
}

/// Whether this thread's file system identity may list `folder`: read it, and pass through it
/// and every folder above. `None` when it isn't there.
fn can_list(folder: &Path) -> Option<bool> {
    let Ok(path) = CString::new(folder.as_os_str().as_bytes()) else {
        return Some(false);
    };
    // `AT_EACCESS`: as the thread's file system identity, not the process's real user.
    // SAFETY: path is NUL-terminated and lives across the call.
    let allowed = unsafe {
        libc::faccessat(
            libc::AT_FDCWD,
            path.as_ptr(),
            libc::R_OK | libc::X_OK,
            libc::AT_EACCESS,
        )
    } == 0;
    if allowed {
        return Some(true);
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => None,
        _ => Some(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn knows_who_connected() {
        let (a, _b) = UnixStream::pair().unwrap();
        let me = peer(&a).unwrap();
        // SAFETY: no arguments.
        assert_eq!(me.uid, unsafe { libc::getuid() });
        // SAFETY: no arguments.
        assert_eq!(me.gid, unsafe { libc::getgid() });
    }

    #[test]
    fn hears_of_what_is_in_folders_one_can_list() {
        let dir = tempfile::tempdir().unwrap();
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        let mut sight = Sight::default();
        assert!(sight.sees(&open.join("a.txt")));
        assert!(
            sight.sees(&open.join("gone.txt")),
            "deleted, it's still told"
        );
        assert!(!sight.sees(Path::new("/no/such/folder/x")));
    }

    #[test]
    fn a_folder_gone_then_back_is_seen_again() {
        let dir = tempfile::tempdir().unwrap();
        let build = dir.path().join("build");
        let mut sight = Sight::default();
        assert!(!sight.sees(&build.join("old.o")), "gone");
        std::fs::create_dir(&build).unwrap();
        assert!(sight.sees(&build), "the folder's own change");
        assert!(sight.sees(&build.join("new.o")));
    }

    /// As root: a folder whose permissions changed is checked again on its own change.
    #[test]
    fn a_folder_made_private_is_checked_again() {
        // SAFETY: no arguments.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let folder = dir.path().join("f");
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        let user = Peer {
            uid: 4242,
            gid: 4242,
            groups: vec![],
        };
        let (checked, made_private) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
        let user_thread = {
            let folder = folder.clone();
            std::thread::spawn(move || {
                become_peer(&user).unwrap();
                let mut sight = Sight::default();
                let before = sight.sees(&folder.join("a"));
                checked.0.send(()).unwrap();
                made_private.1.recv().unwrap();
                // The folder's own change (its permissions) comes before what's in it.
                sight.sees(&folder);
                (before, sight.sees(&folder.join("b")))
            })
        };
        checked.1.recv().unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        made_private.0.send(()).unwrap();
        let (before, after) = user_thread.join().unwrap();
        assert!(before);
        assert!(!after, "not what was remembered before");
    }

    /// As root (the container tests): a thread that became another user hears only of their
    /// folders, while the rest of the service keeps root's rights.
    #[test]
    fn a_thread_that_became_a_user_sees_as_them() {
        // SAFETY: no arguments.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let private = dir.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let shared = dir.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        let user = Peer {
            uid: 4242,
            gid: 4242,
            groups: vec![],
        };
        let (private_seen, shared_seen) = std::thread::spawn({
            let private = private.clone();
            move || {
                become_peer(&user).unwrap();
                let mut sight = Sight::default();
                (
                    sight.sees(&private.join("x")),
                    sight.sees(&shared.join("x")),
                )
            }
        })
        .join()
        .unwrap();
        assert!(!private_seen);
        assert!(shared_seen);
        // This thread is still root.
        assert!(Sight::default().sees(&private.join("x")));
    }
}
