// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tells a blank optical disc from one with something on it, in a few system calls and without
//! reading the disc. Opening a blank disc as a folder takes many seconds to list nothing, so the
//! app asks first (the decision itself is `disc::DiscMedia::from_facts`).
//!
//! Drive type (`GetDriveTypeW`), then on a CD/DVD drive: does it answer
//! `IOCTL_STORAGE_CHECK_VERIFY2` (a disc is in), is there a volume (`GetVolumeInformationW`), and
//! for a disc without one, what does `IOCTL_CDROM_READ_TOC` list (a blank disc has no tracks). The
//! first on a query-only handle (the plain `IOCTL_STORAGE_CHECK_VERIFY` is refused on one, so every
//! drive looked empty), the table of contents on one that may read; no admin rights; background
//! thread.

use std::path::Path;

use arke_core::wide;
use windows::Win32::Devices::Cdrom::IOCTL_CDROM_READ_TOC;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::IOCTL_STORAGE_CHECK_VERIFY2;
use windows::core::{Owned, PCWSTR};

use crate::disc::{DiscMedia, DriveFacts};
use crate::windows::eject::{Handle, letter, open};

const DRIVE_CDROM: u32 = 5;
/// Bytes of a table of contents: a 4-byte header and up to 100 entries of 8 bytes.
const TOC_BYTES: usize = 4 + 100 * 8;

/// Whether the drive at `root` is optical, and if so what its disc is.
pub fn media(root: &Path) -> DiscMedia {
    let Some(c) = letter(root) else {
        return DiscMedia::NotOptical;
    };
    let root_w = wide(format!("{c}:\\"));
    // SAFETY: root_w is NUL-terminated; only queries the drive type.
    if unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) } != DRIVE_CDROM {
        return DiscMedia::NotOptical;
    }
    let mut facts = DriveFacts {
        optical: true,
        ..DriveFacts::default()
    };
    let Some(handle) = open(&format!(r"\\.\{c}:")) else {
        // Can't ask the drive: claim nothing about the disc.
        return DiscMedia::from_facts(DriveFacts {
            media_present: true,
            volume_recognized: true,
            ..facts
        });
    };
    facts.media_present = check_verify(&handle);
    if facts.media_present {
        facts.volume_recognized = volume_recognized(&root_w);
        if !facts.volume_recognized {
            // Only a disc without a volume needs its tracks counted: a blank one has none.
            facts.tracks = open_to_read(c).map_or(0, |handle| tracks(&handle));
        }
    }
    DiscMedia::from_facts(facts)
}

/// The drive `c` opened to read, which its table of contents takes; `None` where that is refused
/// (a policy that keeps discs to the one signed in at the computer).
fn open_to_read(c: char) -> Option<Handle> {
    let name = wide(format!(r"\\.\{c}:"));
    // SAFETY: name is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()?;
    // SAFETY: CreateFileW returned a new handle that only the returned Handle holds.
    Some(Handle(unsafe { Owned::new(handle) }))
}

/// A disc is in the drive and it is ready: the "2" request, which a query-only handle may make.
fn check_verify(handle: &Handle) -> bool {
    let mut returned = 0u32;
    // SAFETY: no buffers are passed; synchronous call.
    unsafe {
        DeviceIoControl(
            *handle.0,
            IOCTL_STORAGE_CHECK_VERIFY2,
            None,
            0,
            None,
            0,
            Some(&raw mut returned),
            None,
        )
    }
    .is_ok()
}

/// Tracks the table of contents lists; 0 when it can't be read (blank media answers with an
/// error).
fn tracks(handle: &Handle) -> u32 {
    let mut toc = [0u8; TOC_BYTES];
    let mut returned = 0u32;
    // SAFETY: the output buffer is valid for the call with its real size; synchronous.
    let ok = unsafe {
        DeviceIoControl(
            *handle.0,
            IOCTL_CDROM_READ_TOC,
            None,
            0,
            Some(toc.as_mut_ptr().cast()),
            TOC_BYTES as u32,
            Some(&raw mut returned),
            None,
        )
    }
    .is_ok();
    // Header: length (2 bytes), first track, last track.
    if !ok || returned < 4 || toc[2] == 0 || toc[3] < toc[2] {
        return 0;
    }
    u32::from(toc[3] - toc[2]) + 1
}

/// The system could read a volume on the disc.
fn volume_recognized(root: &[u16]) -> bool {
    // SAFETY: root is NUL-terminated; every out parameter is optional and left out.
    unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, None) }.is_ok()
}
