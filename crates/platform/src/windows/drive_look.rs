// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a drive is ([`DriveLook`]), and the icon the user or its maker gave it.
//!
//! What it is comes from its type and, for a fixed disk, its bus: a query on a handle opened
//! without access to the disk, which needs no admin rights and doesn't wake it. Background thread.

use std::path::{Path, PathBuf};

use arke_core::wide;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICONLOCATION, SHGetFileInfoW};
use windows::core::PCWSTR;

use crate::disc::DiscMedia;
use crate::drive_look::{DriveKind, DriveLook};
use crate::windows::eject::{bus_type, is_external_bus, letter, open};
use crate::windows::fileops::Com;
use crate::windows::icons::split_icon_reference;
use crate::windows::{optical, read_reg_string, shell_new};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;

/// What the local drive at `root` is.
pub fn look(root: &Path) -> DriveLook {
    let Some(c) = letter(root) else {
        return DriveLook::default();
    };
    let path = wide(format!("{c}:\\"));
    // SAFETY: path is NUL-terminated; only queries the drive type.
    let kind = match unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) } {
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_CDROM => DriveKind::Optical {
            disc: optical::media(root) != DiscMedia::NoDisc,
        },
        DRIVE_FIXED => DriveKind::Fixed {
            external_bus: open(&format!(r"\\.\{c}:"))
                .and_then(|h| bus_type(&h))
                .is_some_and(is_external_bus),
        },
        _ => DriveKind::Other,
    };
    kind.into()
}

/// The icon File Explorer shows the drive at `root` with when it isn't Windows' own (#1882): the
/// one set for its letter in the registry, or named by the `autorun.inf` on it. The second is on
/// the drive, so it is only looked for with `read_drive`. The file it is in and which of its icons
/// (a negative number is a resource id); nothing of that file runs.
pub fn own_icon(root: &Path, read_drive: bool) -> Option<(PathBuf, i32)> {
    let c = letter(root)?;
    let set = [
        (
            HKEY_CLASSES_ROOT,
            format!(r"Applications\Explorer.exe\Drives\{c}\DefaultIcon"),
        ),
        (
            HKEY_LOCAL_MACHINE,
            format!(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\{c}\DefaultIcon"
            ),
        ),
    ]
    .iter()
    .find_map(|(root, key)| {
        read_reg_string(*root, key, "").filter(|reference| !reference.trim().is_empty())
    });
    if let Some(reference) = set {
        let (file, index) = split_icon_reference(&reference);
        return Some((PathBuf::from(shell_new::expand(file)), index));
    }
    if !read_drive {
        return None;
    }
    let (file, index) = shell_icon_location(c)?;
    (!is_windows_own(&file)).then_some((file, index))
}

/// Where the shell takes the icon of drive `c` from.
fn shell_icon_location(c: char) -> Option<(PathBuf, i32)> {
    let _com = Com::init().ok()?;
    let root = wide(format!("{c}:\\"));
    let mut info = SHFILEINFOW::default();
    // SAFETY: root is NUL-terminated; info is a correctly sized out struct. No icon is made, only
    // its place is written.
    let found = unsafe {
        SHGetFileInfoW(
            PCWSTR(root.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&raw mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICONLOCATION,
        )
    };
    let name = info.szDisplayName;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    if found == 0 || len == 0 {
        return None;
    }
    Some((
        PathBuf::from(String::from_utf16_lossy(&name[..len])),
        info.iIcon,
    ))
}

/// The libraries Windows' own drive icons are in: a drive with one of those has none of its own.
fn is_windows_own(file: &Path) -> bool {
    file.file_name().is_none_or(|name| {
        ["imageres.dll", "shell32.dll"]
            .iter()
            .any(|own| name.eq_ignore_ascii_case(own))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The system drive is a disk in the computer or on a cable, whatever machine this runs on,
    /// and a path that is no drive is nothing in particular.
    #[test]
    fn the_system_drive_is_a_disk() {
        let mut root = std::env::var_os("SystemDrive").expect("a system drive");
        root.push("\\");
        let root = PathBuf::from(root);
        assert!(matches!(
            look(&root),
            DriveLook::Fixed | DriveLook::External
        ));
        assert_eq!(look(Path::new(r"\\nas\media")), DriveLook::Fixed);
        assert_eq!(own_icon(Path::new(r"\\nas\media"), true), None);
    }

    /// Windows' own icons aren't a drive's own, wherever they are read from.
    #[test]
    fn windows_icons_are_not_a_drives_own() {
        assert!(is_windows_own(Path::new(
            r"C:\Windows\System32\imageres.dll"
        )));
        assert!(is_windows_own(Path::new(
            r"C:\WINDOWS\system32\SHELL32.dll"
        )));
        assert!(is_windows_own(Path::new("")));
        assert!(!is_windows_own(Path::new(r"E:\backup.ico")));
    }
}
