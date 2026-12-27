// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The system's mounts (`/proc/self/mountinfo`) and what the service makes of them: which file
//! system a root is on, whether it can follow it, and the path a changed item has where Arke sees
//! it. The table and its readings are `arke_core::mounts`, shared with the index walk and the
//! platform layer.
//!
//! fanotify names a changed item by its folder's handle; the service opens that handle through
//! the mount it marked and reads the folder's path there. That path is turned into the item's
//! place inside the file system ([`Mount::inner`]), then into its path under the mount Arke sees
//! it through ([`Mounts::visible`]): with btrfs the mark is on the top level, mounted by the
//! service, while Arke sees subvolumes mounted elsewhere (`/` is the subvolume `/root`).

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;

pub(crate) use arke_core::mounts::{Mount, Mounts};

/// The file system's UUID, from `/dev/disk/by-uuid`: what names a disk across boots (device names
/// like `/dev/sdb1` can change). `None` for what has none (tmpfs).
pub(crate) fn uuid_of(source: &str) -> Option<String> {
    if !source.starts_with('/') {
        return None;
    }
    let device = std::fs::canonicalize(source).ok()?;
    std::fs::read_dir("/dev/disk/by-uuid")
        .ok()?
        .flatten()
        .find(|link| std::fs::canonicalize(link.path()).is_ok_and(|target| target == device))
        .map(|link| link.file_name().to_string_lossy().into_owned())
}

/// The name a disk's journal goes by: its file system and UUID, or, without a UUID, its device
/// number, which holds only until the next boot (fine: such a disk is gone by then).
pub(crate) fn volume_key(mount: &Mount) -> String {
    match uuid_of(&mount.source) {
        Some(uuid) => format!("{}:{uuid}", mount.fs_type),
        None => format!("{}:dev:{}", mount.fs_type, mount.dev),
    }
}

/// `path` with a trailing " (deleted)" readlink adds for a folder that's gone, as `None`.
pub(crate) fn live_path(link: OsString) -> Option<PathBuf> {
    let bytes = link.as_bytes();
    (!bytes.ends_with(b" (deleted)") && bytes.first() == Some(&b'/')).then(|| PathBuf::from(link))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// Fedora's layout: one btrfs file system, `/` the subvolume `/root` and `/home` the
    /// subvolume `/home`; a second disk with ext4; the service's own mount of the btrfs top level.
    const FEDORA: &[u8] = b"\
22 1 0:31 /root / rw,relatime shared:1 - btrfs /dev/nvme0n1p3 rw,subvol=/root
40 22 0:31 /home /home rw,relatime shared:2 - btrfs /dev/nvme0n1p3 rw,subvol=/home
45 22 259:5 / /mnt/data\\040disk rw - ext4 /dev/sdb1 rw
46 22 0:44 / /proc rw - proc proc rw
50 22 0:52 / /run/arke-indexd/top/0 ro - btrfs /dev/nvme0n1p3 ro,subvolid=5
";

    const OURS: &str = "/run/arke-indexd/top";

    fn mounts() -> Mounts {
        Mounts::parse(FEDORA)
    }

    #[test]
    fn reads_mountinfo_with_escaped_names() {
        let m = mounts();
        assert_eq!(m.0.len(), 5);
        assert_eq!(m.0[2].point, Path::new("/mnt/data disk"));
        assert_eq!(m.0[0].root, Path::new("/root"));
        assert_eq!(m.0[0].fs_type, "btrfs");
        assert_eq!(m.0[2].source, "/dev/sdb1");
    }

    #[test]
    fn finds_the_mount_a_path_is_on() {
        let m = mounts();
        assert_eq!(
            m.of(Path::new("/home/me/a.txt")).unwrap().point,
            Path::new("/home")
        );
        assert_eq!(m.of(Path::new("/etc/hosts")).unwrap().point, Path::new("/"));
        assert_eq!(m.of(Path::new("/mnt/data disk/x")).unwrap().fs_type, "ext4");
    }

    #[test]
    fn a_change_seen_at_the_top_level_lands_under_the_subvolume_arke_sees() {
        let m = mounts();
        let top = &m.0[4];
        // The folder's path through the service's mount, as readlink gives it.
        let inner = top
            .inner(Path::new("/run/arke-indexd/top/0/home/me/docs"))
            .unwrap();
        assert_eq!(inner, Path::new("/home/me/docs"));
        assert_eq!(
            m.visible(top, &inner, OURS).unwrap(),
            Path::new("/home/me/docs"),
            "under /home, the subvolume /home"
        );
        let inner = top
            .inner(Path::new("/run/arke-indexd/top/0/root/etc"))
            .unwrap();
        assert_eq!(m.visible(top, &inner, OURS).unwrap(), Path::new("/etc"));
        // A snapshot no one mounted isn't anywhere Arke looks.
        let inner = top
            .inner(Path::new(
                "/run/arke-indexd/top/0/.snapshots/1/snapshot/etc",
            ))
            .unwrap();
        assert_eq!(m.visible(top, &inner, OURS), None);
    }

    #[test]
    fn other_file_systems_map_to_themselves() {
        let m = mounts();
        let data = &m.0[2];
        let inner = data.inner(Path::new("/mnt/data disk/photos")).unwrap();
        assert_eq!(inner, Path::new("/photos"));
        assert_eq!(
            m.visible(data, &inner, OURS).unwrap(),
            Path::new("/mnt/data disk/photos")
        );
        assert_eq!(
            m.visible(data, Path::new("/"), OURS).unwrap(),
            Path::new("/mnt/data disk")
        );
    }

    #[test]
    fn only_local_disks_are_followed() {
        let m = mounts();
        assert!(m.0[0].followable());
        assert!(m.0[2].followable());
        assert!(!m.0[3].followable(), "proc");
        let nfs = Mount {
            fs_type: "nfs4".into(),
            ..m.0[2].clone()
        };
        assert!(!nfs.followable());
    }

    #[test]
    fn a_deleted_folder_has_no_path() {
        assert_eq!(live_path(OsString::from("/home/me/gone (deleted)")), None);
        assert_eq!(live_path(OsString::from("anon_inode:[x]")), None);
        assert_eq!(
            live_path(OsString::from("/home/me/here")),
            Some(PathBuf::from("/home/me/here"))
        );
    }
}
