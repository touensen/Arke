// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Whether a drive is a BitLocker drive that is locked (#623). A locked drive can't be listed, so
//! Arke shows an Unlock button in place of its contents; the dialog it opens is Windows' own, run
//! with the shell's `unlock-bde` verb (`eject::run_shell_verb`). Nothing is written anywhere.

use std::path::Path;

use arke_core::wide;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};
use windows::core::{PCWSTR, w};

use crate::windows::eject::letter;
use crate::windows::fileops::Com;

/// `System.Volume.BitLockerProtection` of a locked drive. It is the value the shell's own
/// `unlock-bde` verb is shown for (`AppliesTo` under `HKEY_CLASSES_ROOT\Drive\shell\unlock-bde`).
const LOCKED: u32 = 6;

/// `GetDriveTypeW` results (WinBase.h).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

/// The shell's verb that asks for the password or key of a locked drive.
pub const UNLOCK_VERB: &str = "unlock-bde";

/// Whether the drive at `root` is a BitLocker drive that is locked now. Asks the shell for the
/// drive's `System.Volume.BitLockerProtection`, which the shell answers itself (no extension of a
/// third party is asked); `false` when it can't tell. Background thread.
pub fn is_locked(root: &Path) -> bool {
    protection(root).is_some_and(|state| state == LOCKED)
}

fn protection(root: &Path) -> Option<u32> {
    let c = letter(root)?;
    let path = wide(format!("{c}:\\"));
    // SAFETY: path is NUL-terminated. GetDriveTypeW reads local mount info only.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) };
    // Only disks have BitLocker: a network drive, or a disc, is never asked (a disc drive may spin
    // up for it).
    if !matches!(drive_type, DRIVE_REMOVABLE | DRIVE_FIXED) {
        return None;
    }
    let _com = Com::init().ok()?;
    let mut key = PROPERTYKEY::default();
    // SAFETY: COM is initialized on this thread; the name is a NUL-terminated literal and the key
    // a valid out pointer.
    unsafe { PSGetPropertyKeyFromName(w!("System.Volume.BitLockerProtection"), &raw mut key) }
        .ok()?;
    // SAFETY: as above; path is NUL-terminated and outlives the call.
    let item: IShellItem2 =
        unsafe { SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None) }.ok()?;
    // SAFETY: as above; the key outlives the call.
    unsafe { item.GetUInt32(std::ptr::from_ref(&key)) }.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path that is no drive root, or a drive that isn't there, is not a locked drive.
    #[test]
    fn what_is_not_a_drive_is_not_locked() {
        assert!(!is_locked(Path::new(r"C:\no\such\folder\is\a\drive")));
        assert!(!is_locked(Path::new(r"\\server\share")));
    }
}
