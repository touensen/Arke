// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Whether a volume's disk seeks (a spinning disk, where two reads at once send its head back and
//! forth). One query that every caller goes through: the turns thumbnails and folder sizes take on
//! a spinning disk, fast copy's choice to read side by side, the order the search index reads
//! drives in, the Properties count.
//!
//! The seek penalty property is asked of the volume first. Some drivers don't answer it for a
//! volume (`ERROR_INVALID_FUNCTION` on a test machine, #1453), and neither do volumes that span
//! several disks or a storage pool. Then each disk the volume lies on is asked instead
//! (`\\.\PhysicalDriveN`, found from the volume's disk extents), and the volume seeks if any of its
//! disks does. A disk in a USB enclosure often doesn't pass the query through: it stays unknown.
//! No query needs administrator rights; each takes microseconds.

use std::path::Path;

use windows::Win32::Foundation::ERROR_MORE_DATA;
use windows::Win32::Storage::FileSystem::IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DISK_EXTENT, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
    StorageDeviceSeekPenaltyProperty, VOLUME_DISK_EXTENTS,
};

use crate::windows::eject::{Handle, letter, open};

/// Whether the disk of the drive at `root` (`D:\`) seeks. Unknown counts as not, so a disk that
/// doesn't say is read as a solid-state one is (side by side). Background thread.
pub fn seeks(root: &Path) -> bool {
    seek_penalty_at(root) == Some(true)
}

/// [`seeks`], with `None` when neither the drive nor its disks say (most disks in a USB
/// enclosure). Background thread.
pub fn seek_penalty_at(root: &Path) -> Option<bool> {
    letter(root).and_then(|c| seek_penalty(&format!(r"\\.\{c}:")))
}

/// Whether the volume `device` (`\\.\D:` or `\\?\Volume{GUID}`, a trailing backslash is
/// ignored) is on a disk that seeks: `None` when neither the volume nor its disks say.
/// Background thread.
pub fn seek_penalty(device: &str) -> Option<bool> {
    // The volume device itself: with the backslash it would be its root folder.
    let volume = open(device.trim_end_matches('\\'))?;
    if let Some(answer) = asked(&volume) {
        return Some(answer);
    }
    let disks = disk_numbers(&volume)?;
    together(
        disks
            .into_iter()
            .map(|n| open(&format!(r"\\.\PhysicalDrive{n}")).and_then(|disk| asked(&disk))),
    )
}

/// What a volume's disks say together: it seeks if any of them does (asking stops there); it
/// doesn't if every one of them says so; otherwise, or with no disk at all, it is unknown.
fn together(answers: impl IntoIterator<Item = Option<bool>>) -> Option<bool> {
    let mut any = false;
    let mut all_say_no = true;
    for answer in answers {
        any = true;
        match answer {
            Some(true) => return Some(true),
            Some(false) => {}
            None => all_say_no = false,
        }
    }
    (any && all_say_no).then_some(false)
}

/// The seek penalty property of the device `handle` is open on (a volume or a disk); `None` when
/// it doesn't answer.
fn asked(handle: &Handle) -> Option<bool> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..STORAGE_PROPERTY_QUERY::default()
    };
    // DEVICE_SEEK_PENALTY_DESCRIPTOR: Version, Size, then IncursSeekPenalty (one byte). Read as
    // plain integers, so no byte the driver writes can make an invalid `bool`.
    let mut answer = [0u32; 3];
    let mut written = 0u32;
    // SAFETY: the handle is open; the query and answer buffers outlive the call and their sizes
    // are passed with them; no OVERLAPPED, so the call completes before it returns.
    unsafe {
        DeviceIoControl(
            *handle.0,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(answer.as_mut_ptr().cast()),
            size_of_val(&answer) as u32,
            Some(&raw mut written),
            None,
        )
    }
    .ok()?;
    // The flag is the ninth byte.
    let flag_end = 2 * size_of::<u32>() + 1;
    (written as usize >= flag_end).then_some(answer[2] & 0xFF != 0)
}

/// The numbers of the disks the volume lies on, each once. Asked with room for one extent first,
/// which is what nearly every volume has; a spanned one says how many it has, and is asked again
/// with room for exactly those.
fn disk_numbers(volume: &Handle) -> Option<Vec<u32>> {
    let mut one = VOLUME_DISK_EXTENTS {
        NumberOfDiskExtents: 0,
        Extents: [DISK_EXTENT::default()],
    };
    // Required without an OVERLAPPED, though the count says it all.
    let mut returned = 0u32;
    // SAFETY: the handle is open; the output buffer is a VOLUME_DISK_EXTENTS of the size passed;
    // synchronous call.
    let first = unsafe {
        DeviceIoControl(
            *volume.0,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some((&raw mut one).cast()),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            Some(&raw mut returned),
            None,
        )
    };
    match first {
        Ok(()) => {
            let count = (one.NumberOfDiskExtents as usize).min(one.Extents.len());
            return Some(distinct_disks(&one.Extents[..count]));
        }
        Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {}
        Err(_) => return None,
    }
    let count = one.NumberOfDiskExtents as usize;
    // The header (the count, padded to an extent's alignment), then the extents. Held in extents
    // so the buffer has their alignment; one more than the count covers the header.
    let header = std::mem::offset_of!(VOLUME_DISK_EXTENTS, Extents);
    let bytes = header + count * size_of::<DISK_EXTENT>();
    let mut buf = vec![DISK_EXTENT::default(); bytes.div_ceil(size_of::<DISK_EXTENT>())];
    // SAFETY: as above, with a buffer of `size_of_val(buf)` bytes aligned for VOLUME_DISK_EXTENTS.
    unsafe {
        DeviceIoControl(
            *volume.0,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some(buf.as_mut_ptr().cast()),
            size_of_val(buf.as_slice()) as u32,
            Some(&raw mut returned),
            None,
        )
    }
    .ok()?;
    // An extent's alignment is the header's too, so the buffer reads as the header.
    let head = buf.as_ptr().cast::<VOLUME_DISK_EXTENTS>();
    // SAFETY: the buffer holds at least the header, aligned for it, and the driver wrote it.
    let written = unsafe { (*head).NumberOfDiskExtents } as usize;
    // Fewer may have come back (the volume changed between the asks); more would have failed.
    let count = written.min(count);
    // SAFETY: as above; this only names the field, reading nothing.
    let first = unsafe { &raw const (*head).Extents }.cast::<DISK_EXTENT>();
    // SAFETY: the extents start at `first` (the buffer's own memory, `header` bytes in) and `count`
    // of them fit in the buffer, as sized above; the driver wrote them.
    let extents = unsafe { std::slice::from_raw_parts(first, count) };
    Some(distinct_disks(extents))
}

/// Each disk number among `extents` once, in order.
fn distinct_disks(extents: &[DISK_EXTENT]) -> Vec<u32> {
    let mut disks: Vec<u32> = extents.iter().map(|e| e.DiskNumber).collect();
    disks.sort_unstable();
    disks.dedup();
    disks
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1453: a volume over several disks seeks if any of them does, and asking stops there.
    #[test]
    fn a_volume_seeks_if_any_of_its_disks_does() {
        assert_eq!(together([Some(false), Some(true)]), Some(true));
        assert_eq!(together([None, Some(true)]), Some(true));
        let mut asked = 0;
        let answers = [Some(true), Some(false), None]
            .into_iter()
            .inspect(|_| asked += 1);
        assert_eq!(together(answers), Some(true));
        assert_eq!(asked, 1, "the disks after a spinning one aren't asked");
    }

    /// Solid state only when every disk says so; a disk that doesn't say leaves it unknown.
    #[test]
    fn a_volume_is_solid_state_only_when_all_its_disks_say_so() {
        assert_eq!(together([Some(false)]), Some(false));
        assert_eq!(together([Some(false), Some(false)]), Some(false));
        assert_eq!(together([Some(false), None]), None);
        assert_eq!(together([None]), None);
        assert_eq!(together(std::iter::empty()), None, "no disk: unknown");
    }

    #[test]
    fn each_disk_of_a_spanned_volume_is_asked_once() {
        let extent = |disk| DISK_EXTENT {
            DiskNumber: disk,
            StartingOffset: 0,
            ExtentLength: 1,
        };
        assert_eq!(
            distinct_disks(&[extent(3), extent(1), extent(3), extent(2)]),
            [1, 2, 3]
        );
        assert!(distinct_disks(&[]).is_empty());
    }
}
