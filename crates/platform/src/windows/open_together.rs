// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Several files opened by one call (#747): the Shell's default verb on all of them at once, as
//! File Explorer does for Enter on a selection. A player then gets the files as one playlist in
//! one window, and a program registered as single-instance gets them in the one it has, instead
//! of one window per file. The verb's own registration (`MultiSelectModel`: Player, Document or
//! Single) decides how they reach the program: Windows runs a `Single` verb once per file itself.
//!
//! The files may be in different folders, as search results are (#1979): they are then asked of
//! the desktop by their full IDs, the way the context menu asks for them (#413), and the one verb
//! still gets all of them. Files of one folder are asked of that folder, as before.
//!
//! Asked with `CMF_DEFAULTONLY`, which keeps Windows from loading the context-menu extensions
//! it would otherwise ask for their items: only the file type's own verbs are read, as when
//! `ShellExecuteEx` opens one file.

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_DEFAULTONLY, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, ILFree,
    SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GET_MENU_DEFAULT_ITEM_FLAGS, GetMenuDefaultItem, HMENU,
    SW_SHOWNORMAL,
};
use windows::core::{PCSTR, PCWSTR};

use crate::error::PlatformError;

/// Not exported by the `windows` crate (see `menu.rs`).
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
use arke_core::wide;

/// Absolute PIDLs, freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for &pidl in &self.0 {
            // SAFETY: each pidl was allocated by SHParseDisplayName and is freed once, here.
            unsafe { ILFree(Some(pidl.cast_const())) };
        }
    }
}

/// Runs the default verb of `files` as one command, whether they are in one folder or in
/// several (#1979). Fails, with nothing started, when their type has no default verb or the
/// Shell refuses them: the caller opens them another way then. Returns once the verb has been
/// handed to its program. Background thread: it runs the file types' own Shell code.
pub fn open_together(files: &[PathBuf]) -> Result<(), PlatformError> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    // The command runs in the first file's folder, as the context menu's do (`menu_directory`).
    let Some(folder) = files.first().and_then(|f| f.parent()) else {
        return Err(PlatformError::Unsupported);
    };
    let directory = wide(folder.as_os_str());
    // SAFETY: initializes STA on this dedicated background thread; the Shell needs COM.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let result = invoke_default(files, &directory);
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    result
}

/// The absolute PIDLs of `files`, in their order.
fn parse(files: &[PathBuf]) -> Result<Pidls, PlatformError> {
    let mut pidls = Pidls(Vec::with_capacity(files.len()));
    for file in files {
        let name = wide(file.as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; pidl is a valid out pointer, owned by `pidls` on success.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }
            .map_err(|source| PlatformError::Path {
                path: file.clone(),
                source: source.into(),
            })?;
        pidls.0.push(pidl);
    }
    Ok(pidls)
}

/// The one menu for all of `files`: of their folder when they share one, else of the desktop by
/// their full IDs (`menu::items_object`). `pidls` are their absolute IDs and must outlive it.
fn items_menu(files: &[PathBuf], pidls: &Pidls) -> Result<IContextMenu, PlatformError> {
    if pidls.0.is_empty() {
        return Err(PlatformError::Unsupported);
    }
    Ok(super::menu::items_object(files, &pidls.0, HWND::default())?)
}

/// The ID of `menu`'s default command, read into `hmenu`; `Unsupported` when it has none.
fn default_command(menu: &IContextMenu, hmenu: HMENU) -> Result<u32, PlatformError> {
    // SAFETY: hmenu is valid; command IDs range over 1..=0x7FFF.
    unsafe { menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_DEFAULTONLY) }.ok()?;
    // SAFETY: hmenu is valid. The command's ID, not its position; -1 when there is no default.
    let id = unsafe { GetMenuDefaultItem(hmenu, 0, GET_MENU_DEFAULT_ITEM_FLAGS(0)) };
    if id == u32::MAX {
        return Err(PlatformError::Unsupported);
    }
    Ok(id)
}

fn invoke_default(files: &[PathBuf], directory: &[u16]) -> Result<(), PlatformError> {
    let pidls = parse(files)?;
    let menu = items_menu(files, &pidls)?;
    // SAFETY: creates an empty popup menu; destroyed below.
    let hmenu = unsafe { CreatePopupMenu() }?;
    let result = (|| {
        let id = default_command(&menu, hmenu)?;
        // MAKEINTRESOURCE: the offset of the command (IDs start at 1 in QueryContextMenu).
        let verb = id.saturating_sub(1) as usize;
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE,
            lpVerb: PCSTR(verb as *const u8),
            lpVerbW: PCWSTR(verb as *const u16),
            lpDirectoryW: PCWSTR(directory.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: info is fully initialized with a correct cbSize, so it may be passed as a
        // CMINVOKECOMMANDINFO; the verb is an offset, not a pointer.
        unsafe { menu.InvokeCommand((&raw const info).cast::<CMINVOKECOMMANDINFO>()) }?;
        Ok(())
    })();
    // Ignored: it fails only for a menu that is already gone.
    // SAFETY: hmenu was created above and not yet destroyed.
    let _ = unsafe { DestroyMenu(hmenu) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text files in `folders` under a new temporary folder, one each, all with the same name, as
    /// search results often have.
    fn files_in(prefix: &str, folders: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
        let tmp_dir = crate::windows::long_tempdir(prefix);
        let files = folders
            .iter()
            .map(|folder| {
                let dir = tmp_dir.path().join(folder);
                std::fs::create_dir_all(&dir).unwrap();
                let file = dir.join("arke-item.txt");
                std::fs::write(&file, "x").unwrap();
                file
            })
            .collect();
        (tmp_dir, files)
    }

    /// The default command `files` would open with, read without running it.
    fn default_of(files: &[PathBuf]) -> Result<u32, PlatformError> {
        // SAFETY: initializes STA on this test's thread; paired below.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let result = (|| {
            let pidls = parse(files)?;
            let menu = items_menu(files, &pidls)?;
            // SAFETY: creates an empty popup menu; destroyed below.
            let hmenu = unsafe { CreatePopupMenu() }?;
            let id = default_command(&menu, hmenu);
            // SAFETY: hmenu was created above and not yet destroyed.
            let _ = unsafe { DestroyMenu(hmenu) };
            id
        })();
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        result
    }

    /// Nothing to open is refused before COM or the Shell is asked anything.
    #[test]
    fn no_files_is_unsupported() {
        assert!(matches!(
            open_together(&[]),
            Err(PlatformError::Unsupported)
        ));
        assert!(matches!(
            items_menu(&[], &Pidls(Vec::new())),
            Err(PlatformError::Unsupported)
        ));
    }

    /// A file that isn't there is refused with its path, before anything is started.
    #[test]
    fn a_missing_file_names_its_path() {
        let (tmp_dir, mut files) = files_in("arke-together-missing-", &["a"]);
        let missing = tmp_dir.path().join("b").join("not-there.txt");
        files.push(missing.clone());
        // SAFETY: initializes STA on this test's thread; paired below.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let parsed = parse(&files).map(|pidls| pidls.0.len());
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        match parsed {
            Err(PlatformError::Path { path, .. }) => assert_eq!(path, missing),
            other => panic!("expected the missing path, got {other:?}"),
        }
    }

    /// Files of one folder get one menu with a default command, as before (#747).
    #[test]
    #[ignore = "reads this machine's file associations; run by hand"]
    fn files_of_one_folder_have_one_default_command() {
        let tmp_dir = crate::windows::long_tempdir("arke-together-one-");
        let files: Vec<PathBuf> = ["a.txt", "b.txt"]
            .iter()
            .map(|name| {
                let file = tmp_dir.path().join(name);
                std::fs::write(&file, "x").unwrap();
                file
            })
            .collect();
        default_of(&files).expect("a default command for both files");
    }

    /// #1979: files in different folders (search results) get one menu with a default command
    /// too, so the program gets all of them in one call instead of one call each.
    #[test]
    #[ignore = "reads this machine's file associations; run by hand"]
    fn files_in_different_folders_have_one_default_command() {
        let (_tmp_dir, files) = files_in("arke-together-folders-", &["a", "b", "c"]);
        default_of(&files).expect("a default command for files in three folders");
    }
}
