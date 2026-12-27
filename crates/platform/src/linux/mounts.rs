// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Mounted file systems, from `/proc/self/mountinfo`: which of them the user browses (the root,
//! disks under `/media`, `/run/media` and `/mnt`, mounts in the home folder), which are on the
//! network, and their space (`statvfs`).

use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use arke_core::mounts::{Mount as CoreMount, Mounts};

/// One mounted file system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Where it is mounted.
    pub point: PathBuf,
    /// Its type (`ext4`, `nfs4`, `fuse.sshfs`).
    pub fs_type: String,
    /// What is mounted: a device (`/dev/sda1`), a share (`//nas/media`, `nas:/export`), or a
    /// name the file system picks.
    pub source: String,
    /// The mount's options, with those of its file system (`ro`, `x-gvfs-show`).
    pub options: Vec<String>,
}

impl Mount {
    /// Whether the files are on another machine.
    pub fn is_network(&self) -> bool {
        is_network_type(&self.fs_type)
    }

    /// Whether a file manager lists it beside the places, as GVfs decides for GNOME: the root;
    /// disks the system mounts for the user (`/media`, `/run/media`) and those mounted in `/mnt`
    /// or the home folder; any mount marked `x-gvfs-show`. Never the system's own (`/proc`, a
    /// snap's image, `/boot`) nor a hidden folder.
    pub fn is_listed(&self, home: &Path) -> bool {
        if self.options.iter().any(|o| o == "x-gvfs-hide") || is_system_type(&self.fs_type) {
            return false;
        }
        if self.point == Path::new("/") || self.options.iter().any(|o| o == "x-gvfs-show") {
            return true;
        }
        let hidden = self
            .point
            .components()
            .any(|c| c.as_os_str().as_bytes().first() == Some(&b'.'));
        let user_place = ["/media", "/run/media", "/mnt"]
            .iter()
            .any(|top| self.point.starts_with(top))
            || (home != Path::new("/") && self.point.starts_with(home) && self.point != home);
        user_place && !hidden
    }
}

/// The file systems mounted now, in the order they were mounted (a later mount over the same
/// point hides the earlier). Empty when `/proc` can't be read.
pub fn mounts() -> Vec<Mount> {
    std::fs::read("/proc/self/mountinfo").map_or_else(|_| Vec::new(), |text| parse(&text))
}

/// The mount `path` is on: the one at the longest point that contains it. `path` should be
/// absolute and without symbolic links.
pub fn mount_of<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    // The last mount at a point is the one in use.
    mounts
        .iter()
        .rev()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.as_os_str().len())
}

/// (free, total) bytes of the file system at `path`, as `df` shows them: free is what this user
/// may write. `None` when it can't be read. Can block on a network mount that doesn't answer.
pub fn space(path: &Path) -> Option<(u64, u64)> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain data; all zeros is a valid value, overwritten below.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `stat` is valid for writing for the call.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) } != 0 {
        return None;
    }
    // All three are 64-bit on the 64-bit systems Arke runs on.
    let block = stat.f_frsize;
    Some((
        stat.f_bavail.saturating_mul(block),
        stat.f_blocks.saturating_mul(block),
    ))
}

/// The label of the device `source` (`/dev/sdb1`), from `/dev/disk/by-label`.
pub fn device_label(source: &str) -> Option<String> {
    let device = std::fs::canonicalize(source).ok()?;
    std::fs::read_dir("/dev/disk/by-label")
        .ok()?
        .flatten()
        .find(|link| std::fs::canonicalize(link.path()).is_ok_and(|to| to == device))
        .map(|link| udev_unescape(&link.file_name()))
}

/// The mounts in `text`, a mountinfo table: `arke_core::mounts` reads it, the one parser for the
/// index, the change service and this layer.
pub(super) fn parse(text: &[u8]) -> Vec<Mount> {
    Mounts::parse(text).0.into_iter().map(Mount::from).collect()
}

impl From<CoreMount> for Mount {
    fn from(mount: CoreMount) -> Self {
        Self {
            point: mount.point,
            fs_type: mount.fs_type,
            source: mount.source,
            options: mount.options,
        }
    }
}

/// Undoes udev's escapes in a link name: a character it can't use is `\xNN` (`My\x20Disk`).
fn udev_unescape(name: &OsStr) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = bytes
            .get(i + 2..i + 4)
            .filter(|_| bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'x'))
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        if let Some(byte) = code {
            out.push(byte);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// File systems on another machine.
fn is_network_type(fs_type: &str) -> bool {
    const NETWORK: [&str; 14] = [
        "nfs",
        "nfs4",
        "cifs",
        "smb3",
        "smbfs",
        "ncpfs",
        "afs",
        "9p",
        "ceph",
        "glusterfs",
        "davfs",
        "fuse.sshfs",
        "fuse.rclone",
        "fuse.gvfsd-fuse",
    ];
    NETWORK.contains(&fs_type)
}

/// File systems that hold the system's own state, not the user's files.
fn is_system_type(fs_type: &str) -> bool {
    const SYSTEM: [&str; 28] = [
        "proc",
        "sysfs",
        "devtmpfs",
        "devpts",
        "tmpfs",
        "ramfs",
        "securityfs",
        "cgroup",
        "cgroup2",
        "pstore",
        "efivarfs",
        "bpf",
        "autofs",
        "mqueue",
        "debugfs",
        "tracefs",
        "hugetlbfs",
        "fusectl",
        "configfs",
        "binfmt_misc",
        "squashfs",
        "overlay",
        "nsfs",
        "rpc_pipefs",
        "fuse.portal",
        "fuse.gvfsd-fuse",
        "fuse.snapfuse",
        "fuse.lxcfs",
    ];
    SYSTEM.contains(&fs_type)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{mount_of, parse, udev_unescape};

    const MOUNTINFO: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
23 22 0:21 / /proc rw,nosuid shared:12 - proc proc rw
24 22 259:1 / /boot/efi rw,relatime shared:30 - vfat /dev/nvme0n1p1 rw,fmask=0077
25 22 8:17 / /mnt/hdd16tb_01 rw,relatime shared:31 - ext4 /dev/sdb1 rw
26 22 7:0 / /snap/bare/5 ro,nodev shared:32 - squashfs /dev/loop0 ro
27 22 8:33 / /media/me/My\\040Stick rw,nosuid shared:40 - vfat /dev/sdc1 rw,uid=1000
28 22 0:50 / /home/me/nas rw,relatime shared:41 - nfs4 nas:/export rw,vers=4.2
29 22 0:51 / /srv/data rw shared:42 master:1 - xfs /dev/sdd1 rw,x-gvfs-show
30 22 0:52 / /home/me/.cache/doc rw shared:43 - fuse.portal portal rw
31 22 8:49 / /mnt/.hidden rw shared:44 - ext4 /dev/sde1 rw
";

    #[test]
    fn mountinfo_lines_give_their_mount() {
        let mounts = parse(MOUNTINFO.as_bytes());
        assert_eq!(mounts.len(), 10);
        let stick = &mounts[5];
        assert_eq!(stick.point, Path::new("/media/me/My Stick"));
        assert_eq!(stick.fs_type, "vfat");
        assert_eq!(stick.source, "/dev/sdc1");
        assert!(stick.options.iter().any(|o| o == "uid=1000"));
        // Optional fields (`master:1`) don't shift the rest.
        assert_eq!(mounts[7].fs_type, "xfs");
        assert!(mounts[6].is_network());
        assert!(!mounts[3].is_network());
    }

    #[test]
    fn the_user_sees_the_root_and_disks_but_not_the_system() {
        let home = Path::new("/home/me");
        let listed: Vec<_> = parse(MOUNTINFO.as_bytes())
            .into_iter()
            .filter(|m| m.is_listed(home))
            .map(|m| m.point)
            .collect();
        let expected = [
            "/",
            "/mnt/hdd16tb_01",
            "/media/me/My Stick",
            "/home/me/nas",
            "/srv/data",
        ];
        assert_eq!(listed, expected.map(std::path::PathBuf::from));
    }

    #[test]
    fn a_path_is_on_the_deepest_mount_holding_it() {
        let mounts = parse(MOUNTINFO.as_bytes());
        let on = |path: &str| mount_of(&mounts, Path::new(path)).map(|m| m.point.clone());
        assert_eq!(on("/home/me/nas/films/a.mkv"), Some("/home/me/nas".into()));
        assert_eq!(on("/home/me/notes.txt"), Some("/".into()));
        // A folder named like a mount point's start isn't inside it.
        assert_eq!(on("/mnt/hdd16tb_010"), Some("/".into()));
    }

    #[test]
    fn escapes_are_undone() {
        assert_eq!(udev_unescape("My\\x20Disk".as_ref()), "My Disk");
        assert_eq!(udev_unescape("a\\xZZ".as_ref()), "a\\xZZ");
    }
}
