// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Disks as the user sees them: which mounts are the machine's own (fixed) disks and which are
//! on the network, whether a disk spins (`/sys/dev/block`), and what a volume is called.
//!
//! How a disk is told to spin: the kernel's `queue/rotational` of the whole disk behind the
//! mount. A partition (`partition` exists in its sysfs folder) is followed to its disk, and a
//! device-mapper, LVM or md device through `slaves/` to every disk under it: it spins if any of
//! them does. A network mount has no disk here; callers treat it as seeking (every read waits
//! on a round trip, and two at once slow each other as on a spinning disk).

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use arke_core::mounts::{Mount as CoreMount, Mounts, SYSTEM_FOLDERS};

use super::mounts::{self, Mount};
use crate::types::VolumeInfo;

/// How many devices may be stacked on each other (LVM on md on a partition) before the search
/// for the disks under them gives up.
const MAX_STACK: usize = 8;

/// What the kernel says about the whole disks under a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskKind {
    /// Whether a disk under it spins; `None` when sysfs doesn't say.
    pub rotational: Option<bool>,
    /// Whether a disk under it is removable (a USB stick or an SD card reader).
    pub removable: bool,
    /// Whether it is no real disk: a loop, RAM or optical device.
    pub virtual_device: bool,
}

/// A device number as (major, minor), in glibc's encoding of `dev_t`.
pub fn major_minor(dev: u64) -> (u32, u32) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    // Like glibc's `major` and `minor`, which return 32 bits.
    let low = |n: u64| u32::try_from(n & 0xffff_ffff).unwrap_or(0);
    (low(major), low(minor))
}

/// What the disk behind the mount is, as `/sys` tells; `None` when the mount has no block
/// device (a network share, a file system the kernel makes up) or sysfs can't be read.
pub fn kind_of_mount(mount: &Mount) -> Option<DiskKind> {
    kind_in(Path::new("/sys"), device_of_mount(mount)?)
}

/// Whether the disk under `path` spins: `Some(true)` on a hard disk or a network mount (see the
/// module), `Some(false)` on a solid-state disk, `None` when it can't be told.
pub fn seeks(path: &Path) -> Option<bool> {
    let all = mounts::mounts();
    let mount = mounts::mount_of(&all, &real(path))?;
    if mount.is_network() {
        return Some(true);
    }
    kind_of_mount(mount)?.rotational
}

/// Whether `path` is on a solid-state disk of this machine, where reading many files at once
/// pays. False on a spinning disk, a network mount, and when it can't be told.
pub fn solid_state(path: &Path) -> bool {
    let all = mounts::mounts();
    let Some(mount) = mounts::mount_of(&all, &real(path)) else {
        return false;
    };
    !mount.is_network() && kind_of_mount(mount).is_some_and(|k| k.rotational == Some(false))
}

/// Whether `path` is on a disk that is part of this machine: a block device that isn't removable,
/// a loop or optical device. What isn't on a device (a RAM file system, a share) is not.
pub fn is_fixed_disk(path: &Path) -> bool {
    let all = mounts::mounts();
    mounts::mount_of(&all, &real(path)).is_some_and(|m| is_fixed(m, kind_of_mount(m)))
}

/// The mount points of the fixed disks the user browses, each disk once: the root first, then
/// in the order mounted. Not `/boot`, snaps, bind mounts of a disk already listed, nor what
/// [`Mount::is_listed`] leaves out.
pub fn fixed_roots(home: &Path) -> Vec<PathBuf> {
    fixed_roots_of(&mounts::mounts(), home, kind_of_mount, |m| {
        std::fs::metadata(&m.point).ok().map(|meta| meta.dev())
    })
}

/// The mount points of fixed disks that the sidebar doesn't list (a `/home` on a partition of its
/// own, a `/srv` or `/var` on another disk), which are part of this computer all the same: roots
/// of their own for the search, next to the `indexed` roots (those of [`fixed_roots`]). Not what
/// an indexed root's walk goes into already (the subvolumes of its btrfs file system), nor the
/// same file system a second time.
pub fn unlisted_fixed_roots(indexed: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read("/proc/self/mountinfo") else {
        return Vec::new();
    };
    unlisted_fixed_roots_of(
        &Mounts::parse(&text),
        indexed,
        home,
        kind_of_mount,
        |path| std::fs::metadata(path).ok().map(|meta| meta.dev()),
    )
}

/// The mount points of the shares the user browses (NFS, SMB, sshfs, WebDAV...), in the order
/// mounted.
pub fn network_roots(home: &Path) -> Vec<PathBuf> {
    network_roots_of(&mounts::mounts(), home)
}

/// Whether `path` is on a share. Looks at the mount table only (no network access, and no
/// following of links, which could wait on the share).
pub fn is_network_path(path: &Path) -> bool {
    let all = mounts::mounts();
    mounts::mount_of(&all, path).is_some_and(Mount::is_network)
}

/// The label, file system and allocation unit of the volume mounted at `root` (or holding it).
/// Reads the disk's space, so it can block on a share that doesn't answer: background thread.
pub fn volume(root: &Path) -> Option<VolumeInfo> {
    let all = mounts::mounts();
    let mount = mounts::mount_of(&all, &real(root))?;
    let label = if mount.is_network() {
        mount.source.clone()
    } else {
        mounts::device_label(&mount.source).unwrap_or_default()
    };
    Some(VolumeInfo {
        label,
        file_system: mount.fs_type.clone(),
        cluster: block_size(&mount.point).unwrap_or(0),
    })
}

/// `path` without links when it exists (a mount is found by where the file really is).
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The file system's fundamental block size at `path`, the unit space is allocated in.
fn block_size(path: &Path) -> Option<u64> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain data; all zeros is a valid value, overwritten below.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `stat` is valid for writing for the call.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) } != 0 {
        return None;
    }
    Some(stat.f_frsize)
}

/// The block device behind a mount: the one its source names (`/dev/sdb1`, `/dev/mapper/vg-lv`),
/// else the one the file system at the mount point reports, which covers `/dev/root` and
/// sources the mount table words differently.
fn device_of_mount(mount: &Mount) -> Option<(u32, u32)> {
    let named = mount
        .source
        .starts_with("/dev/")
        .then(|| std::fs::metadata(&mount.source).ok())
        .flatten()
        .filter(|m| std::os::unix::fs::FileTypeExt::is_block_device(&m.file_type()))
        .map(|m| major_minor(m.rdev()));
    named.or_else(|| {
        let dev = std::fs::metadata(&mount.point).ok()?.dev();
        let (major, minor) = major_minor(dev);
        // Anonymous devices (major 0: btrfs, NFS, tmpfs) are no disk.
        (major != 0).then_some((major, minor))
    })
}

/// [`DiskKind`] of device `dev` under the sysfs at `sys` (`/sys`).
fn kind_in(sys: &Path, dev: (u32, u32)) -> Option<DiskKind> {
    let link = sys.join("dev/block").join(format!("{}:{}", dev.0, dev.1));
    let start = std::fs::canonicalize(link).ok()?;
    let mut disks = Vec::new();
    disks_under(&start, 0, &mut disks);
    if disks.is_empty() {
        return None;
    }
    let flag = |disk: &Path, file: &str| {
        std::fs::read_to_string(disk.join(file))
            .ok()
            .and_then(|t| match t.trim() {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            })
    };
    let spins: Vec<bool> = disks
        .iter()
        .filter_map(|d| flag(d, "queue/rotational"))
        .collect();
    Some(DiskKind {
        rotational: if spins.is_empty() {
            None
        } else {
            Some(spins.contains(&true))
        },
        removable: disks.iter().any(|d| flag(d, "removable") == Some(true)),
        virtual_device: disks.iter().any(|d| is_virtual(d)),
    })
}

/// The whole disks under the sysfs folder `dir` of a device: itself, or its disk when it is a
/// partition, or (device-mapper, md, bcache) those of every device in its `slaves`.
fn disks_under(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let disk = if dir.join("partition").exists() {
        dir.parent().unwrap_or(dir)
    } else {
        dir
    };
    if depth < MAX_STACK
        && let Ok(slaves) = std::fs::read_dir(disk.join("slaves"))
    {
        let under: Vec<PathBuf> = slaves
            .flatten()
            .filter_map(|s| std::fs::canonicalize(s.path()).ok())
            .collect();
        if !under.is_empty() {
            for slave in &under {
                disks_under(slave, depth + 1, out);
            }
            return;
        }
    }
    out.push(disk.to_path_buf());
}

/// Whether the disk's sysfs folder is a loop, RAM or optical device, by its name (`loop0`,
/// `sr0`, `ram0`, `zram0`).
fn is_virtual(disk: &Path) -> bool {
    disk.file_name()
        .map(|n| n.to_string_lossy())
        .is_some_and(|n| {
            ["loop", "sr", "ram", "zram"]
                .iter()
                .any(|p| n.starts_with(p))
        })
}

/// Whether the mount is a fixed disk: on a block device, which isn't removable or virtual. When
/// sysfs says nothing (`kind` is `None`) the device in the source is all there is to go by.
fn is_fixed(mount: &Mount, kind: Option<DiskKind>) -> bool {
    !mount.is_network()
        && mount.source.starts_with("/dev/")
        && !kind.is_some_and(|k| k.removable || k.virtual_device)
}

/// [`fixed_roots`] for the mounts in `all`. `kind_of` tells what disk a mount is on, and `fs_of`
/// which file system instance it is (`st_dev`: bind mounts and the same disk mounted twice have
/// one).
fn fixed_roots_of(
    all: &[Mount],
    home: &Path,
    kind_of: impl Fn(&Mount) -> Option<DiskKind>,
    fs_of: impl Fn(&Mount) -> Option<u64>,
) -> Vec<PathBuf> {
    // The mount in use at each point is the last one there.
    let mut listed: Vec<&Mount> = Vec::new();
    for mount in all.iter().filter(|m| m.is_listed(home)) {
        listed.retain(|m| m.point != mount.point);
        listed.push(mount);
    }
    listed.sort_by_key(|m| m.point != Path::new("/"));
    let mut seen: Vec<u64> = Vec::new();
    let mut roots = Vec::new();
    for mount in listed {
        let apart = ["/boot", "/snap", "/var/snap"]
            .iter()
            .any(|top| mount.point.starts_with(top));
        if apart || !is_fixed(mount, kind_of(mount)) {
            continue;
        }
        if let Some(id) = fs_of(mount) {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
        }
        roots.push(mount.point.clone());
    }
    roots
}

/// [`unlisted_fixed_roots`] for the mounts in `table`. `kind_of` tells what disk a mount is on,
/// and `fs_of` which file system instance a mount point is (`st_dev`: a bind mount and the same
/// disk mounted twice have one).
fn unlisted_fixed_roots_of(
    table: &Mounts,
    indexed: &[PathBuf],
    home: &Path,
    kind_of: impl Fn(&Mount) -> Option<DiskKind>,
    fs_of: impl Fn(&Path) -> Option<u64>,
) -> Vec<PathBuf> {
    // The mount in use at each point is the last one there.
    let mut candidates: Vec<(&CoreMount, Mount)> = Vec::new();
    for core in &table.0 {
        let mount = Mount::from(core.clone());
        if mount.is_listed(home) {
            continue;
        }
        candidates.retain(|(c, _)| c.point != core.point);
        candidates.push((core, mount));
    }
    // A mount of the whole file system before a bind mount of a folder of it, and a mount before
    // what is mounted in it.
    candidates.sort_by_key(|(c, _)| (c.root != Path::new("/"), c.point.components().count()));
    let mut roots: Vec<PathBuf> = indexed.to_vec();
    let mut seen: Vec<u64> = roots.iter().filter_map(|r| fs_of(r.as_path())).collect();
    let mut found = Vec::new();
    for (core, mount) in candidates {
        let apart = ["/boot", "/snap", "/var/snap"]
            .iter()
            .any(|top| core.point.starts_with(top))
            || SYSTEM_FOLDERS
                .iter()
                .any(|system| core.point.starts_with(system));
        let hidden = core
            .point
            .components()
            .any(|c| c.as_os_str().as_bytes().first() == Some(&b'.'));
        if apart || hidden || !is_fixed(&mount, kind_of(&mount)) {
            continue;
        }
        // Below a root on the same file system: its walk goes in (a btrfs subvolume), or leaves
        // it out on purpose (a snapshot), or finds the same files already (a bind mount).
        let reached = roots.iter().any(|root| {
            core.point.starts_with(root)
                && table.of(root.as_path()).is_some_and(|m| m.same_fs(core))
        });
        if reached {
            continue;
        }
        if let Some(id) = fs_of(core.point.as_path()) {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
        }
        roots.push(core.point.clone());
        found.push(core.point.clone());
    }
    found
}

/// [`network_roots`] for the mounts in `all`.
fn network_roots_of(all: &[Mount], home: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for mount in all.iter().filter(|m| m.is_network() && m.is_listed(home)) {
        roots.retain(|p| *p != mount.point);
        roots.push(mount.point.clone());
    }
    roots
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use arke_core::mounts::Mounts;

    use super::{
        DiskKind, fixed_roots_of, kind_in, major_minor, network_roots_of, unlisted_fixed_roots_of,
    };
    use crate::linux::mounts::Mount;

    /// A fake `/sys`: `devices/<path>` folders and `dev/block/M:m` links to them.
    struct Sys(tempfile::TempDir);

    impl Sys {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("dev/block")).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            self.0.path()
        }

        /// A whole disk `name` that does (`rotational`) or doesn't spin.
        fn disk(&self, name: &str, number: &str, rotational: bool, removable: bool) -> PathBuf {
            let dir = self.path().join("devices/block").join(name);
            std::fs::create_dir_all(dir.join("queue")).unwrap();
            std::fs::write(
                dir.join("queue/rotational"),
                format!("{}\n", u8::from(rotational)),
            )
            .unwrap();
            std::fs::write(dir.join("removable"), format!("{}\n", u8::from(removable))).unwrap();
            self.link(number, &dir);
            dir
        }

        /// A partition of `disk`.
        fn partition(&self, disk: &Path, name: &str, number: &str) -> PathBuf {
            let dir = disk.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("partition"), "1\n").unwrap();
            self.link(number, &dir);
            dir
        }

        /// A device-mapper device on `under`.
        fn stacked(&self, name: &str, number: &str, under: &[&Path]) -> PathBuf {
            let dir = self.path().join("devices/virtual/block").join(name);
            std::fs::create_dir_all(dir.join("slaves")).unwrap();
            // Its own flag, as the kernel keeps one: it must not be what decides.
            std::fs::create_dir_all(dir.join("queue")).unwrap();
            std::fs::write(dir.join("queue/rotational"), "0\n").unwrap();
            for (i, target) in under.iter().enumerate() {
                symlink(target, dir.join("slaves").join(format!("s{i}"))).unwrap();
            }
            self.link(number, &dir);
            dir
        }

        fn link(&self, number: &str, to: &Path) {
            symlink(to, self.path().join("dev/block").join(number)).unwrap();
        }
    }

    #[test]
    fn device_numbers_split_as_glibc_does() {
        // 8:17 (sdb1), and a large minor as /dev/nvme0n1p2 (259:2).
        assert_eq!(major_minor(0x0811), (8, 17));
        assert_eq!(major_minor(0x1_0302), (259, 2));
        // 0x1234:0x56789, whose high bits glibc keeps apart in the 64-bit value.
        assert_eq!(major_minor(0x1000_5672_3489), (0x1234, 0x5_6789));
    }

    #[test]
    fn a_partition_takes_its_disks_answer() {
        let sys = Sys::new();
        let hdd = sys.disk("sda", "8:0", true, false);
        sys.partition(&hdd, "sda1", "8:1");
        let ssd = sys.disk("nvme0n1", "259:0", false, false);
        sys.partition(&ssd, "nvme0n1p1", "259:1");
        let kind = |dev| kind_in(sys.path(), dev).unwrap();
        assert_eq!(kind((8, 1)).rotational, Some(true));
        assert_eq!(kind((8, 0)).rotational, Some(true));
        assert_eq!(kind((259, 1)).rotational, Some(false));
        assert!(kind_in(sys.path(), (9, 9)).is_none());
    }

    #[test]
    fn stacked_devices_spin_if_any_disk_under_them_does() {
        let sys = Sys::new();
        let hdd = sys.disk("sda", "8:0", true, false);
        let part = sys.partition(&hdd, "sda1", "8:1");
        let ssd = sys.disk("sdb", "8:16", false, false);
        sys.stacked("dm-0", "253:0", &[&part]);
        sys.stacked("dm-1", "253:1", &[&ssd]);
        sys.stacked("md0", "9:0", &[&ssd, &hdd]);
        let spins = |dev| kind_in(sys.path(), dev).unwrap().rotational;
        assert_eq!(spins((253, 0)), Some(true));
        assert_eq!(spins((253, 1)), Some(false));
        assert_eq!(spins((9, 0)), Some(true));
    }

    #[test]
    fn removable_and_virtual_disks_are_told_apart() {
        let sys = Sys::new();
        sys.disk("sdc", "8:32", false, true);
        sys.disk("loop0", "7:0", false, false);
        sys.disk("sr0", "11:0", true, true);
        let kind = |dev| kind_in(sys.path(), dev).unwrap();
        assert!(kind((8, 32)).removable);
        assert!(kind((7, 0)).virtual_device);
        assert!(kind((11, 0)).virtual_device);
        assert_eq!(
            kind((8, 32)),
            DiskKind {
                rotational: Some(false),
                removable: true,
                virtual_device: false
            }
        );
    }

    #[test]
    fn a_disk_without_a_rotational_flag_is_unknown() {
        let sys = Sys::new();
        let dir = sys.path().join("devices/block/vda");
        std::fs::create_dir_all(&dir).unwrap();
        sys.link("252:0", &dir);
        let kind = kind_in(sys.path(), (252, 0)).unwrap();
        assert_eq!(kind.rotational, None);
        assert!(!kind.removable);
    }

    const MOUNTINFO: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
23 22 0:21 / /proc rw,nosuid shared:12 - proc proc rw
24 22 259:1 / /boot/efi rw,relatime shared:30 - vfat /dev/nvme0n1p1 rw
25 22 8:17 / /mnt/hdd16tb_01 rw,relatime shared:31 - ext4 /dev/sdb1 rw
26 22 7:0 / /snap/bare/5 ro,nodev shared:32 - squashfs /dev/loop0 ro
27 22 8:33 / /media/me/Stick rw,nosuid shared:40 - vfat /dev/sdc1 rw
28 22 0:50 / /home/me/nas rw,relatime shared:41 - nfs4 nas:/export rw
29 22 8:17 /films /mnt/films rw,relatime shared:31 - ext4 /dev/sdb1 rw
30 22 8:49 / /mnt/hdd16tb_02 rw,relatime shared:44 - ext4 /dev/sdd1 rw
31 22 0:60 / /mnt/share rw shared:45 - cifs //nas/share rw
32 22 0:61 / /mnt/ram rw shared:46 - tmpfs tmpfs rw
33 22 7:1 / /mnt/image rw shared:47 - ext4 /dev/loop1 rw
";

    fn mounts() -> Vec<Mount> {
        crate::linux::mounts::parse(MOUNTINFO.as_bytes())
    }

    #[test]
    fn fixed_roots_are_the_local_disks_once() {
        let kind = |m: &Mount| {
            Some(DiskKind {
                rotational: None,
                removable: m.source == "/dev/sdc1",
                virtual_device: m.source.starts_with("/dev/loop"),
            })
        };
        // The two views of /dev/sdb1 are one file system.
        let fs = |m: &Mount| {
            Some(match m.source.as_str() {
                "/dev/sdb1" => 2,
                "/dev/sdd1" => 3,
                _ => 1,
            })
        };
        let roots = fixed_roots_of(&mounts(), Path::new("/home/me"), kind, fs);
        let expected = ["/", "/mnt/hdd16tb_01", "/mnt/hdd16tb_02"];
        assert_eq!(roots, expected.map(PathBuf::from));
    }

    /// A CachyOS machine: `/` and `/home` are subvolumes of one btrfs file system, with snapper's
    /// folder of snapshots; `/srv` is a disk of its own, `/var/lib/data` another which is also
    /// bound at `/var/other`; a stick, a share and the kernel's mounts; a listed second disk.
    const UNLISTED: &str = "\
22 1 0:38 /@ / rw - btrfs /dev/sda2 rw,subvolid=256,subvol=/@
23 22 0:56 /@home /home rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
24 22 0:61 /@snapshots /.snapshots rw - btrfs /dev/sda2 rw,subvolid=262,subvol=/@snapshots
25 22 8:17 / /srv rw - xfs /dev/sdb1 rw
26 22 8:18 / /var/lib/data rw - ext4 /dev/sdb2 rw
27 22 8:18 /sub /var/other rw - ext4 /dev/sdb2 rw
28 22 8:49 / /var/stick rw - vfat /dev/sdc1 rw
29 22 0:100 / /var/share rw - nfs4 nas:/export rw
30 22 0:20 / /proc rw - proc proc rw
31 22 259:1 / /boot/efi rw - vfat /dev/nvme0n1p1 rw
32 22 8:65 / /run/media/me/Data rw - fuseblk /dev/sde1 rw
33 22 0:101 / /var/log/data rw - btrfs /dev/sdf1 rw,subvolid=5,subvol=/
34 22 0:102 /@a /var/log/a rw - btrfs /dev/sdf1 rw,subvolid=300,subvol=/@a
";

    #[test]
    fn disks_the_sidebar_leaves_out_are_roots_unless_a_walk_reaches_them() {
        let table = Mounts::parse(UNLISTED.as_bytes());
        let kind = |m: &Mount| {
            Some(DiskKind {
                rotational: None,
                removable: m.source == "/dev/sdc1",
                virtual_device: false,
            })
        };
        let fs = |path: &Path| match path.to_str()? {
            "/" => Some(1),
            "/srv" => Some(2),
            "/var/lib/data" | "/var/other" => Some(3),
            "/run/media/me/Data" => Some(4),
            "/var/log/data" => Some(5),
            _ => None,
        };
        let indexed = ["/", "/run/media/me/Data"].map(PathBuf::from);
        let roots = unlisted_fixed_roots_of(&table, &indexed, Path::new("/home/me"), kind, fs);
        // /home and the snapshots are the walk of `/`; the bind mount is the disk again; the
        // stick, the share, /boot and /proc aren't this computer's disks. Of the second btrfs
        // file system the top level and the subvolume mounted beside it, which the walk of the top
        // level doesn't go into.
        let expected = ["/srv", "/var/lib/data", "/var/log/data", "/var/log/a"];
        assert_eq!(roots, expected.map(PathBuf::from));
    }

    #[test]
    fn network_roots_are_the_shares_listed() {
        let roots = network_roots_of(&mounts(), Path::new("/home/me"));
        assert_eq!(roots, ["/home/me/nas", "/mnt/share"].map(PathBuf::from));
    }
}
