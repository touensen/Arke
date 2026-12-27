// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows' own icons for folders, known folders, file types and drives, for the list and the
//! sidebar when they are chosen over Arke's (#500). Background threads: the shell reads its icon
//! files, and a drive's look needs the drive.

use std::ffi::OsStr;
use std::path::Path;

use arke_core::thumbs::Thumbnail;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::UI::Shell::{
    KF_FLAG_DONT_VERIFY, SHFILEINFOW, SHGFI_PIDL, SHGFI_SYSICONINDEX, SHGSI_ICONLOCATION,
    SHGetFileInfoW, SHGetKnownFolderIDList, SHGetStockIconInfo, SHSTOCKICONINFO, SIID_DRIVENET,
};
use windows::core::{GUID, PCWSTR};

use crate::windows::dragimage::{icon_index, sized_icon};
use crate::windows::fileops::Com;
use crate::windows::icons;
use crate::windows::openinfolder::Pidl;

/// An ordinary folder's icon, for one drawn `px` pixels wide.
pub fn folder(px: u32) -> Option<Thumbnail> {
    let _com = Com::init().ok()?;
    sized_icon(
        icon_index(OsStr::new("folder"), FILE_ATTRIBUTE_DIRECTORY.0)?,
        px,
    )
}

/// The icon of files of type `ext` (no dot; empty for none), for one drawn `px` pixels wide:
/// Windows' blank document for a type nothing registered. No file is read.
pub fn of_type(ext: &str, px: u32) -> Option<Thumbnail> {
    let _com = Com::init().ok()?;
    let name = if ext.is_empty() {
        "file".to_owned()
    } else {
        format!("file.{ext}")
    };
    let mut icon = sized_icon(icon_index(OsStr::new(&name), FILE_ATTRIBUTE_NORMAL.0)?, px)?;
    if icons::is_link_extension(OsStr::new(ext)) {
        icons::add_link_arrow(&mut icon, px);
    }
    Some(icon)
}

/// The icon of the known folder `id` (Desktop, Downloads...), for one drawn `px` pixels wide.
pub fn known_folder(id: &GUID, px: u32) -> Option<Thumbnail> {
    let _com = Com::init().ok()?;
    // SAFETY: `id` is a valid GUID. Not verified, so a folder redirected to a share isn't looked
    // for there.
    let item = unsafe { SHGetKnownFolderIDList(id, KF_FLAG_DONT_VERIFY.0.cast_unsigned(), None) };
    let item = Pidl(item.ok()?);
    let mut info = SHFILEINFOW::default();
    // SAFETY: with `SHGFI_PIDL` the name is an item list, which `item` keeps until the end;
    // `info` is a correctly sized out struct.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(item.0.cast_const().cast()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&raw mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_PIDL,
        )
    };
    if ok == 0 {
        return None;
    }
    sized_icon(info.iIcon, px)
}

/// The icon of the drive at `root`, for one drawn `px` pixels wide: with the Windows logo on the
/// system's, and the one it was given. A mapped drive's is the plain one, so a server that is away
/// isn't waited for.
pub fn drive(root: &Path, px: u32) -> Option<Thumbnail> {
    if !crate::windows::is_network_path(root) {
        return icons::file_icon(root, px);
    }
    let mut info = SHSTOCKICONINFO {
        cbSize: size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` says its size and is a valid out struct.
    unsafe { SHGetStockIconInfo(SIID_DRIVENET, SHGSI_ICONLOCATION, &raw mut info) }.ok()?;
    let end = info.szPath.iter().position(|&unit| unit == 0)?;
    let file = String::from_utf16_lossy(&info.szPath[..end]);
    icons::resource_icon(Path::new(&file), info.iIcon, px)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Downloads};

    #[test]
    fn windows_has_icons_for_all_of_them() {
        for px in [16, 24, 48, 256] {
            let folder = folder(px).expect("a folder's");
            assert!(folder.width >= 16 && folder.height >= 16);
            assert!(of_type("txt", px).is_some(), "a text file's");
            assert!(drive(Path::new(r"C:\"), px).is_some(), "the drive's");
        }
        let blank = of_type("", 32).expect("the blank document");
        assert_eq!(Some(blank), of_type("arke-unregistered-type", 32));
        assert_ne!(folder(32), of_type("", 32));
        // Its own, not the plain folder's.
        let desktop = known_folder(&FOLDERID_Desktop, 32).expect("the desktop's");
        assert_ne!(Some(&desktop), folder(32).as_ref());
        assert_ne!(Some(desktop), known_folder(&FOLDERID_Downloads, 32));
    }
}
