// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The system's mounts (`/proc/self/mountinfo`), read in one place for everything that needs them:
//! the index walk and the tree watcher (which folders of a mounted file system to go into), the
//! platform layer (which mounts are drives) and the change service (which file system a root is
//! on, and where Arke sees a changed item).
//!
//! btrfs gives every subvolume a device number (`st_dev`) of its own, so on a default layout
//! (`/` is the subvolume `@`, `/home` the subvolume `@home`) a folder's device says nothing about
//! the file system: [`Mount::same_fs`] compares the device the file system is on instead.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};

/// Folders that hold the system's own state: a walk never goes into them, whatever is mounted
/// there.
pub const SYSTEM_FOLDERS: [&str; 4] = ["/proc", "/sys", "/dev", "/run"];

/// One line of mountinfo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// The device number, `major:minor` (btrfs gives each subvolume its own).
    pub dev: String,
    /// The folder of the file system this mount shows (`/` for all of it; a subvolume or a bind
    /// mount's folder otherwise).
    pub root: PathBuf,
    /// Where it is mounted.
    pub point: PathBuf,
    /// The file system's type (`ext4`, `btrfs`, `fuse.sshfs`).
    pub fs_type: String,
    /// What is mounted: the device for a disk.
    pub source: String,
    /// The mount's options, then those of its file system (`rw`, `subvolid=257`, `x-gvfs-show`).
    pub options: Vec<String>,
}

impl Mount {
    /// Where `path`, which is at or below this mount's point, is inside the file system.
    pub fn inner(&self, path: &Path) -> Option<PathBuf> {
        let rest = path.strip_prefix(&self.point).ok()?;
        Some(if rest.as_os_str().is_empty() {
            self.root.clone()
        } else {
            self.root.join(rest)
        })
    }

    /// The same file system as `other`: for btrfs the same device (its subvolumes have device
    /// numbers of their own), otherwise the same device number.
    pub fn same_fs(&self, other: &Self) -> bool {
        if self.fs_type == "btrfs" && other.fs_type == "btrfs" {
            return self.source == other.source;
        }
        self.dev == other.dev
    }

    /// A local disk's file system, which fanotify can follow with folder handles. Network and
    /// FUSE file systems aren't (their changes happen on another machine, or in a program's
    /// answers), nor the kernel's own.
    pub fn followable(&self) -> bool {
        const LOCAL: &[&str] = &[
            "ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "bcachefs", "jfs", "reiserfs",
            "nilfs2", "tmpfs", "ntfs3", "exfat", "vfat",
        ];
        LOCAL.contains(&self.fs_type.as_str())
    }

    /// The btrfs subvolume this mount shows, by its id: the same for a subvolume mounted twice
    /// and for a bind mount of a folder inside it. `None` when the options don't name one.
    pub fn subvolume(&self) -> Option<&str> {
        self.options
            .iter()
            .find_map(|o| o.strip_prefix("subvolid="))
    }

    /// Whether it is a btrfs snapshot's place or a folder of snapshots (snapper's `.snapshots`,
    /// timeshift's): a hidden folder, or a subvolume named for snapshots. Every snapshot is a copy
    /// of a subvolume, so entering them would multiply the index.
    fn holds_snapshots(&self) -> bool {
        let hidden = self
            .point
            .components()
            .any(|c| c.as_os_str().as_encoded_bytes().first() == Some(&b'.'));
        let named = self
            .options
            .iter()
            .filter_map(|o| o.strip_prefix("subvol="))
            .chain(std::iter::once(self.root.to_str().unwrap_or("")))
            .any(|path| {
                let path = path.to_ascii_lowercase();
                path.contains("snapshot") || path.contains("timeshift")
            });
        hidden || named
    }
}

/// Which mounts below a root a walk of it goes into (see [`Mounts::walk_plan`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalkPlan {
    /// Mount points of other btrfs subvolumes of the root's file system: shown as folders of
    /// their own, so the walk goes in.
    pub enter: Vec<PathBuf>,
    /// Mount points that show what the walk reaches anyway (a bind mount, a subvolume mounted
    /// twice) or that must not be indexed (snapshots, the btrfs top level): not entered even where
    /// their device number would let them in.
    pub skip: Vec<PathBuf>,
}

/// The mounts at one moment.
#[derive(Clone, Debug, Default)]
pub struct Mounts(pub Vec<Mount>);

impl Mounts {
    /// This process's mounts now.
    pub fn read() -> io::Result<Self> {
        Ok(Self::parse(&std::fs::read("/proc/self/mountinfo")?))
    }

    /// Parses mountinfo; lines it can't read are left out.
    pub fn parse(text: &[u8]) -> Self {
        Self(text.split(|b| *b == b'\n').filter_map(parse_line).collect())
    }

    /// The mount `path` is on: the one with the longest mount point holding it (the last
    /// mounted, when several are on the same point).
    pub fn of(&self, path: &Path) -> Option<&Mount> {
        self.0
            .iter()
            .enumerate()
            .filter(|(_, m)| path.starts_with(&m.point))
            .max_by_key(|(i, m)| (m.point.as_os_str().len(), *i))
            .map(|(_, m)| m)
    }

    /// Where Arke sees the item at `inner` inside the file system of `fs`: under the mount of that
    /// file system whose root holds it most closely. `None` when no mount shows it (a btrfs
    /// snapshot nobody mounted). `ours` holds the service's own mounts, which Arke doesn't see.
    pub fn visible(&self, fs: &Mount, inner: &Path, ours: impl AsRef<Path>) -> Option<PathBuf> {
        let ours = ours.as_ref();
        let mount = self
            .0
            .iter()
            .filter(|m| m.same_fs(fs) && inner.starts_with(&m.root))
            .filter(|m| !m.point.starts_with(ours))
            .max_by_key(|m| m.root.as_os_str().len())?;
        let rest = inner.strip_prefix(&mount.root).ok()?;
        Some(if rest.as_os_str().is_empty() {
            mount.point.clone()
        } else {
            mount.point.join(rest)
        })
    }

    /// What a walk of `root` does at the mounts below it, from this one reading of the table (not
    /// one per folder).
    ///
    /// A folder on another device is left out, as it is another file system: a disk, `/proc`. btrfs
    /// is the exception: its subvolumes are one file system with a device each, so the subvolumes
    /// mounted below `root` are entered, once each and in no case
    /// - the btrfs top level (it holds every subvolume, so everything would be indexed twice),
    /// - a subvolume the walk already shows, mounted again or bound by a folder of it,
    /// - snapshots ([`Mount::holds_snapshots`]), or what is below `/proc`, `/sys`, `/dev`, `/run`.
    ///
    /// Subvolumes nested inside another and not mounted aren't in the table and stay out, as before:
    /// the walk can't tell a snapshot from a subvolume of the user's, and only what is mounted is
    /// certain to be a place the system shows.
    ///
    /// On any other file system, a mount of the root's own device is a bind mount of something
    /// the walk reaches already, and is skipped.
    pub fn walk_plan(&self, root: &Path) -> WalkPlan {
        let mut plan = WalkPlan::default();
        let Some(base) = self.of(root) else {
            return plan;
        };
        // The mount in use at each point is the last one there.
        let mut below: Vec<&Mount> = Vec::new();
        for mount in self.0.iter().filter(|m| {
            m.point != root
                && m.point.starts_with(root)
                && !SYSTEM_FOLDERS.iter().any(|s| m.point.starts_with(s))
        }) {
            below.retain(|m| m.point != mount.point);
            below.push(mount);
        }
        // A subvolume whole before a folder of it bound elsewhere, whichever was mounted first: only
        // the first mount of each is entered. Then the one nearest the root.
        below.sort_by_key(|m| (m.root.components().count(), m.point.components().count()));
        let mut shown: Vec<&str> = base.subvolume().into_iter().collect();
        for mount in below {
            if !mount.same_fs(base) {
                continue;
            }
            let entered = mount.fs_type == "btrfs"
                && !mount.holds_snapshots()
                && mount
                    .subvolume()
                    .is_some_and(|id| id != "5" && !shown.contains(&id));
            if entered {
                shown.extend(mount.subvolume());
                plan.enter.push(mount.point.clone());
            } else {
                plan.skip.push(mount.point.clone());
            }
        }
        plan
    }
}

fn parse_line(line: &[u8]) -> Option<Mount> {
    let mut fields = line.split(|b| *b == b' ');
    let _id = fields.next()?;
    let _parent = fields.next()?;
    let dev = String::from_utf8_lossy(fields.next()?).into_owned();
    let root = path(fields.next()?);
    let point = path(fields.next()?);
    let mount_options = fields.next()?;
    // Optional fields up to "-".
    for field in fields.by_ref() {
        if field == b"-" {
            break;
        }
    }
    let fs_type = String::from_utf8_lossy(fields.next()?).into_owned();
    let source = String::from_utf8_lossy(&unescape(fields.next()?)).into_owned();
    let file_system_options = fields.next().unwrap_or_default();
    let options = [mount_options, file_system_options]
        .iter()
        .flat_map(|o| o.split(|b| *b == b','))
        .filter(|o| !o.is_empty())
        .map(|o| String::from_utf8_lossy(&unescape(o)).into_owned())
        .collect();
    Some(Mount {
        dev,
        root,
        point,
        fs_type,
        source,
        options,
    })
}

fn path(field: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from_vec(unescape(field)))
}

/// mountinfo writes a space, tab, newline and backslash in a name as `\040`, `\011`, `\012`,
/// `\134`.
pub fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\'
            && let Some(octal) = field.get(i + 1..i + 4)
            && octal.iter().all(|b| (b'0'..=b'7').contains(b))
        {
            out.push(
                octal
                    .iter()
                    .fold(0u8, |acc, b| acc.wrapping_mul(8).wrapping_add(b - b'0')),
            );
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A CachyOS layout: one btrfs file system with `@` at `/`, and `@home`, `@root`, `@srv`,
    /// `@cache`, `@log` mounted; a snapper folder of snapshots; the top level mounted below `/mnt`;
    /// a folder bound elsewhere; `/home` and its second mount; the kernel's own mounts.
    const CACHYOS: &[u8] = b"\
22 1 0:38 /@ / rw,noatime shared:1 - btrfs /dev/sda2 rw,ssd,subvolid=256,subvol=/@
23 22 0:56 /@home /home rw,noatime shared:2 - btrfs /dev/sda2 rw,ssd,subvolid=257,subvol=/@home
24 22 0:57 /@root /root rw,noatime shared:3 - btrfs /dev/sda2 rw,ssd,subvolid=258,subvol=/@root
25 22 0:58 /@srv /srv rw,noatime shared:4 - btrfs /dev/sda2 rw,ssd,subvolid=259,subvol=/@srv
26 22 0:59 /@cache /var/cache rw,noatime shared:5 - btrfs /dev/sda2 rw,ssd,subvolid=260,subvol=/@cache
27 22 0:60 /@log /var/log rw,noatime shared:6 - btrfs /dev/sda2 rw,ssd,subvolid=261,subvol=/@log
28 22 0:61 /@snapshots /.snapshots rw,noatime shared:7 - btrfs /dev/sda2 rw,ssd,subvolid=262,subvol=/@snapshots
29 22 0:62 / /mnt/top rw,noatime shared:8 - btrfs /dev/sda2 rw,ssd,subvolid=5,subvol=/
30 22 0:56 /@home/me/Docs /mnt/docs rw,noatime shared:9 - btrfs /dev/sda2 rw,ssd,subvolid=257,subvol=/@home
31 22 0:57 /@root /mnt/root-again rw,noatime shared:10 - btrfs /dev/sda2 rw,ssd,subvolid=258,subvol=/@root
32 22 0:20 / /proc rw - proc proc rw
33 22 0:21 / /sys rw - sysfs sysfs rw
34 22 0:5 / /dev rw - devtmpfs devtmpfs rw
35 22 0:25 / /run rw - tmpfs tmpfs rw
36 35 0:70 / /run/media/me/Data rw - fuseblk /dev/sdb1 rw
37 22 259:1 / /boot/efi rw - vfat /dev/nvme0n1p1 rw
38 22 0:72 /@home/me/.cache/snap /home/me/.cache/snap rw - btrfs /dev/sda2 rw,subvolid=266,subvol=/@home/me/.cache/snap
";

    fn points(list: &[PathBuf]) -> Vec<&str> {
        list.iter().map(|p| p.to_str().unwrap()).collect()
    }

    #[test]
    fn reads_options_escapes_and_optional_fields() {
        let mounts = Mounts::parse(
            b"45 22 259:5 / /mnt/data\\040disk rw master:1 - ext4 /dev/sdb1 rw,errors=remount-ro\n",
        );
        let m = &mounts.0[0];
        assert_eq!(m.point, Path::new("/mnt/data disk"));
        assert_eq!(m.fs_type, "ext4");
        assert_eq!(m.source, "/dev/sdb1");
        assert!(m.options.iter().any(|o| o == "errors=remount-ro"));
        assert_eq!(unescape(br"a\040b\134c\0"), b"a b\\c\\0");
    }

    #[test]
    fn btrfs_subvolumes_are_one_file_system() {
        let m = Mounts::parse(CACHYOS);
        let (root, home) = (&m.0[0], &m.0[1]);
        assert_ne!(root.dev, home.dev);
        assert!(root.same_fs(home));
        assert!(!root.same_fs(&m.0[14]), "the ntfs disk");
        assert_eq!(home.subvolume(), Some("257"));
    }

    #[test]
    fn the_walk_from_root_enters_the_mounted_subvolumes_once() {
        let m = Mounts::parse(CACHYOS);
        let plan = m.walk_plan(Path::new("/"));
        assert_eq!(
            points(&plan.enter),
            ["/home", "/root", "/srv", "/var/cache", "/var/log"]
        );
        // Not the snapshots, the top level, the second mounts of one subvolume, or a subvolume
        // under another mount that isn't one of the user's own places.
        let skipped = points(&plan.skip);
        for left_out in [
            "/.snapshots",
            "/mnt/top",
            "/mnt/docs",
            "/mnt/root-again",
            "/home/me/.cache/snap",
        ] {
            assert!(skipped.contains(&left_out), "{left_out} is skipped");
        }
        // Nothing of the kernel's, nor another file system, is in either list.
        for other in ["/proc", "/sys", "/dev", "/run/media/me/Data", "/boot/efi"] {
            assert!(!points(&plan.enter).contains(&other) && !skipped.contains(&other));
        }
    }

    #[test]
    fn a_root_below_the_system_folders_or_on_its_own_disk_has_nothing_to_enter() {
        let m = Mounts::parse(CACHYOS);
        assert_eq!(
            m.walk_plan(Path::new("/run/media/me/Data")),
            WalkPlan::default()
        );
        assert_eq!(m.walk_plan(Path::new("/boot/efi")), WalkPlan::default());
        // A root inside /home sees only what is mounted below it.
        let plan = m.walk_plan(Path::new("/home/me"));
        assert!(plan.enter.is_empty());
        assert_eq!(points(&plan.skip), ["/home/me/.cache/snap"]);
    }

    #[test]
    fn a_top_level_root_still_takes_in_the_subvolumes_mounted_below_it() {
        // `/` is the whole file system; `/home` is the subvolume `@home`, which the walk of `/`
        // shows only as a folder on another device.
        let m = Mounts::parse(
            b"\
22 1 0:38 / / rw - btrfs /dev/sda2 rw,subvolid=5,subvol=/
23 22 0:56 /@home /home rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
24 22 0:57 /@home /mnt/home2 rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
",
        );
        let plan = m.walk_plan(Path::new("/"));
        assert_eq!(points(&plan.enter), ["/home"]);
        assert_eq!(points(&plan.skip), ["/mnt/home2"]);
    }

    #[test]
    fn a_bind_mount_on_another_file_system_is_skipped() {
        let m = Mounts::parse(
            b"\
22 1 259:2 / / rw - ext4 /dev/nvme0n1p2 rw
23 22 259:2 /srv/www /var/www rw - ext4 /dev/nvme0n1p2 rw
24 22 8:17 / /mnt/data rw - ext4 /dev/sdb1 rw
",
        );
        let plan = m.walk_plan(Path::new("/"));
        assert!(plan.enter.is_empty());
        assert_eq!(
            points(&plan.skip),
            ["/var/www"],
            "the other disk is left to its own root"
        );
    }

    /// `/docs` is a folder of `@home`, mounted before `/home` itself: the whole one is entered.
    #[test]
    fn a_whole_subvolume_goes_before_a_folder_of_it() {
        let m = Mounts::parse(
            b"\
22 1 0:38 /@ / rw - btrfs /dev/sda2 rw,subvolid=256,subvol=/@
23 22 0:56 /@home/me/Docs /docs rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
24 22 0:56 /@home /home rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
",
        );
        let plan = m.walk_plan(Path::new("/"));
        assert_eq!(points(&plan.enter), ["/home"]);
        assert_eq!(points(&plan.skip), ["/docs"]);
    }

    #[test]
    fn a_stacked_mount_shows_what_is_mounted_last() {
        let m = Mounts::parse(
            b"\
22 1 0:38 /@ / rw - btrfs /dev/sda2 rw,subvolid=256,subvol=/@
23 22 0:56 /@home /home rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
24 22 0:62 /@other /home rw - btrfs /dev/sda2 rw,subvolid=300,subvol=/@other
",
        );
        assert_eq!(points(&m.walk_plan(Path::new("/")).enter), ["/home"]);
        assert_eq!(m.of(Path::new("/home/x")).unwrap().subvolume(), Some("300"));
    }

    #[test]
    fn a_change_seen_at_the_top_level_lands_under_the_subvolume_arke_sees() {
        let m = Mounts::parse(
            b"\
22 1 0:31 /root / rw - btrfs /dev/nvme0n1p3 rw,subvol=/root
40 22 0:31 /home /home rw - btrfs /dev/nvme0n1p3 rw,subvol=/home
50 22 0:52 / /run/arke-indexd/top/0 ro - btrfs /dev/nvme0n1p3 ro,subvolid=5
",
        );
        let ours = "/run/arke-indexd/top";
        let top = &m.0[2];
        let inner = top
            .inner(Path::new("/run/arke-indexd/top/0/home/me/docs"))
            .unwrap();
        assert_eq!(inner, Path::new("/home/me/docs"));
        assert_eq!(
            m.visible(top, &inner, ours).unwrap(),
            Path::new("/home/me/docs")
        );
        let inner = top
            .inner(Path::new(
                "/run/arke-indexd/top/0/.snapshots/1/snapshot/etc",
            ))
            .unwrap();
        assert_eq!(m.visible(top, &inner, ours), None);
    }
}
