// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Disks coming and going: the kernel marks `/proc/self/mountinfo` as having an exceptional
//! condition (`POLLPRI`, `POLLERR`) whenever the mount table changes, so a thread waits on that
//! with `poll`, reads the table again and tells what was added or removed. No polling by timer,
//! no dependency on udisks or the desktop.

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::mounts::{self, Mount};
use crate::DriveEvent;

/// How long to wait after a change before reading the table: mounting a disk comes as several
/// changes within a moment (and a stick with partitions as several mounts).
const SETTLE: Duration = Duration::from_millis(300);

/// Starts watching the mount table; the events come on the returned channel, which closes when
/// the table can't be watched (`/proc` missing) or the receiver is dropped.
pub fn watch_drives() -> flume::Receiver<DriveEvent> {
    let (tx, rx) = flume::unbounded();
    // Phones are mounted by gvfs inside its own folder, which the mount table doesn't show.
    super::gvfs_devices::watch(tx.clone());
    crate::spawn_thread("mount-watch", move || run(&tx));
    rx
}

/// The watching thread: waits for the table to change and sends what that means, until the
/// receiver is gone.
fn run(tx: &flume::Sender<DriveEvent>) {
    let home = crate::paths::home();
    // Opened before the first read, so a change in between isn't missed.
    let file = match std::fs::File::open("/proc/self/mountinfo") {
        Ok(file) => file,
        Err(err) => {
            log::warn!("mounts are not watched: {err}");
            return;
        }
    };
    let mut known = mounts::mounts();
    loop {
        if let Err(err) = wait(&file) {
            log::warn!("mounts are no longer watched: {err}");
            return;
        }
        std::thread::sleep(SETTLE);
        let now = mounts::mounts();
        for event in events(&known, &now, &home) {
            if tx.send(event).is_err() {
                return;
            }
        }
        known = now;
    }
}

/// Blocks until the kernel says the mount table changed since it was last waited for (or the
/// file was opened). The kernel re-arms the wait by itself when the poll returns.
fn wait(file: &std::fs::File) -> std::io::Result<()> {
    let mut poll = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLPRI | libc::POLLERR,
        revents: 0,
    };
    loop {
        // SAFETY: `poll` points to one valid `pollfd` for the call, and the count says one.
        let ready = unsafe { libc::poll(&raw mut poll, 1, -1) };
        if ready > 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if ready < 0 && err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// What the move from the mounts `old` to `new` means for the app, as Windows sends it: each
/// listed mount that went away is `Leaving` (tabs on it move off), then `Changed` when the
/// list of mounts the user browses is different (the sidebar reads its drives again).
fn events(old: &[Mount], new: &[Mount], home: &Path) -> Vec<DriveEvent> {
    // What identifies a mount for this purpose: not its options (a remount read-only isn't
    // a drive coming or going).
    let listed = |all: &[Mount]| -> Vec<(PathBuf, String, String)> {
        let mut keys: Vec<_> = all
            .iter()
            .filter(|m| m.is_listed(home))
            .map(|m| (m.point.clone(), m.source.clone(), m.fs_type.clone()))
            .collect();
        keys.sort();
        keys.dedup();
        keys
    };
    let (before, after) = (listed(old), listed(new));
    if before == after {
        return Vec::new();
    }
    let mut out: Vec<DriveEvent> = Vec::new();
    for key in before.iter().filter(|k| !after.contains(k)) {
        // A disk mounted over the same point by another source also ended this one.
        let event = DriveEvent::Leaving(key.0.clone());
        if !out.contains(&event) {
            out.push(event);
        }
    }
    out.push(DriveEvent::Changed);
    out
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::events;
    use crate::DriveEvent;
    use crate::linux::mounts::parse;

    const BEFORE: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
23 22 0:21 / /proc rw,nosuid shared:12 - proc proc rw
25 22 8:17 / /mnt/hdd16tb_01 rw,relatime shared:31 - ext4 /dev/sdb1 rw
";

    const WITH_STICK: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
23 22 0:21 / /proc rw,nosuid shared:12 - proc proc rw
25 22 8:17 / /mnt/hdd16tb_01 rw,relatime shared:31 - ext4 /dev/sdb1 rw
27 22 8:33 / /media/me/Stick rw,nosuid shared:40 - vfat /dev/sdc1 rw
";

    const HOME: &str = "/home/me";

    fn diff(old: &str, new: &str) -> Vec<DriveEvent> {
        events(
            &parse(old.as_bytes()),
            &parse(new.as_bytes()),
            Path::new(HOME),
        )
    }

    #[test]
    fn a_disk_coming_changes_the_list() {
        assert_eq!(diff(BEFORE, WITH_STICK), [DriveEvent::Changed]);
    }

    #[test]
    fn a_disk_going_leaves_first() {
        assert_eq!(
            diff(WITH_STICK, BEFORE),
            [
                DriveEvent::Leaving(PathBuf::from("/media/me/Stick")),
                DriveEvent::Changed
            ]
        );
    }

    #[test]
    fn what_the_user_does_not_browse_is_no_event() {
        let with_sys = format!("{BEFORE}30 22 0:30 / /sys rw - sysfs sysfs rw\n");
        assert!(diff(BEFORE, &with_sys).is_empty());
        // A remount changes only the options.
        let ro = BEFORE.replace("/mnt/hdd16tb_01 rw,", "/mnt/hdd16tb_01 ro,");
        assert!(diff(BEFORE, &ro).is_empty());
    }
}
