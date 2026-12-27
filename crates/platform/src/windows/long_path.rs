// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Paths past `MAX_PATH` (#645).
//!
//! The file system takes any path as a `\\?\` path ([`arke_core::path::verbatim`]), but the shell
//! doesn't. Measured in a process that isn't long-path aware, as Arke isn't:
//!
//! - On a drive the shell parses a long path by looking up the 8.3 short names itself, and then
//!   reports items by those (`C:\…\AAAAAA~1\ABCDEF~1.ZIP`): an undo that took them as recorded
//!   would put an item back under its 8.3 name.
//! - On a share it can't parse a long path at all, so the copy engine can't be handed the item,
//!   while the same path in 8.3 form parses.
//! - `ShellExecuteEx` cuts a long path at `MAX_PATH`: `…\abcdefg.zip` is opened as `…\ab`.
//!
//! So what goes to the shell goes in its [`shell_form`], renames and new items past the limit are
//! made here with `\\?\` paths ([`rename`]), and items the engine reports by their 8.3 names are
//! mapped back to the names asked for (`fileops.rs`). Where a volume keeps no 8.3 names (an
//! option of NTFS, often off on data drives and on network servers), a long path has no shorter
//! form: a file is then opened by its [`shell_item`], and other operations report what fails with
//! the reason.

use std::borrow::Cow;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use arke_core::path::{over_max_path, unverbatim, verbatim};
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{GetShortPathNameW, MOVE_FILE_FLAGS, MoveFileExW};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILCombine, ILFree, IShellFolder, SHGetDesktopFolder, SHParseDisplayName,
};
use windows::core::HSTRING;

use crate::windows::shell_notify::Change;

/// Whether the Windows copy engine can't take `path` (a `\\?\` form or not) at all: it is past
/// `MAX_PATH`. The one place that decides it: what the engine fails on for it is copied by Arke
/// itself, after the engine ran (`fileops/perform.rs`, `fast_copy::copy_too_long`, #1905).
pub fn engine_cannot_take(path: &Path) -> bool {
    over_max_path(&unverbatim(path))
}

/// The 8.3 short form of `path`, which must exist; `None` when it has none that differs (8.3
/// names are off on its volume) or can't be read.
pub fn short_form(path: &Path) -> Option<PathBuf> {
    let long = HSTRING::from(verbatim(path).as_os_str());
    let mut buf = vec![0u16; 32_768];
    // SAFETY: `long` is NUL-terminated and buf is writable for its whole length.
    let len = unsafe { GetShortPathNameW(&long, Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let short = unverbatim(&PathBuf::from(OsString::from_wide(&buf[..len])));
    (short.as_os_str().len() < path.as_os_str().len()).then_some(short)
}

/// `path` as the shell can take it: as it is while it fits `MAX_PATH`. Past that, its folder in
/// 8.3 form with the item's own name, so the copy engine and the program that opens it see the
/// real name and extension; when even that is too long, the whole path in 8.3 form. A path with no
/// short enough form comes back as it is. Only a path past the limit costs anything more than
/// counting its length.
pub fn shell_form(path: &Path) -> Cow<'_, Path> {
    if !over_max_path(path) {
        return Cow::Borrowed(path);
    }
    let named = path
        .parent()
        .zip(path.file_name())
        .and_then(|(folder, name)| Some(short_form(folder)?.join(name)))
        .filter(|joined| !over_max_path(joined));
    if let Some(named) = named {
        return Cow::Owned(named);
    }
    match short_form(path) {
        Some(short) if !over_max_path(&short) => Cow::Owned(short),
        _ => Cow::Borrowed(path),
    }
}

/// An absolute item ID list from [`shell_item`], freed on drop.
pub struct ShellItem(*mut ITEMIDLIST);

impl ShellItem {
    /// The ID list, valid while `self` lives.
    #[must_use]
    pub const fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0.cast_const()
    }
}

impl Drop for ShellItem {
    fn drop(&mut self) {
        // SAFETY: the list was allocated by the shell for this value alone and is freed once.
        unsafe { ILFree(Some(self.0.cast_const())) };
    }
}

/// The shell's item for `path`, reached the way File Explorer reaches it: the deepest folder whose
/// path fits `MAX_PATH` parsed whole, then one name at a time below it. The shell can't parse a
/// longer path in one piece, but an item reached so can be opened: its program gets the whole path
/// (`\\?\UNC\…\a.txt`), where `ShellExecuteEx` handed it one cut at `MAX_PATH` (#712, measured on
/// a share with no 8.3 names). `None` when a part can't be found. COM must be initialized; it
/// costs a call per folder below the limit, so it is meant for paths [`shell_form`] can't shorten.
pub fn shell_item(path: &Path) -> Option<ShellItem> {
    let path = unverbatim(path);
    let start = path.ancestors().find(|a| !over_max_path(a))?;
    let names: Vec<_> = path.strip_prefix(start).ok()?.iter().collect();
    let mut pidl = std::ptr::null_mut();
    // SAFETY: the name is NUL-terminated; pidl is a valid out pointer, owned below on success.
    unsafe {
        SHParseDisplayName(
            &HSTRING::from(start.as_os_str()),
            None,
            &raw mut pidl,
            0,
            None,
        )
    }
    .ok()?;
    let mut item = ShellItem(pidl);
    // SAFETY: no arguments; COM is initialized by the caller.
    let desktop = unsafe { SHGetDesktopFolder() }.ok()?;
    // SAFETY: the desktop folder binds any absolute ID list; `item` lives through the call.
    let mut folder: IShellFolder = unsafe { desktop.BindToObject(item.as_ptr(), None) }.ok()?;
    for (ix, name) in names.iter().enumerate() {
        let mut child = std::ptr::null_mut();
        // SAFETY: the name is NUL-terminated; child is a valid out pointer, owned right after.
        unsafe {
            folder.ParseDisplayName(
                HWND::default(),
                None,
                &HSTRING::from(*name),
                None,
                &raw mut child,
                std::ptr::null_mut(),
            )
        }
        .ok()?;
        let child = ShellItem(child);
        // SAFETY: both lists are valid; the result is a new allocation owned by the new item.
        let combined = unsafe { ILCombine(Some(item.as_ptr()), Some(child.as_ptr())) };
        if combined.is_null() {
            return None;
        }
        item = ShellItem(combined);
        if ix + 1 < names.len() {
            // SAFETY: child is a valid relative ID list of `folder`, alive through the call.
            folder = unsafe { folder.BindToObject(child.as_ptr(), None) }.ok()?;
        }
    }
    Some(item)
}

/// Renames or moves `from` to `to` on one volume, both taken as `\\?\` paths so neither length
/// nor a name the shell can't handle stops it. Fails rather than replaces, and never copies:
/// `ERROR_ALREADY_EXISTS` when `to` is taken, `ERROR_NOT_SAME_DEVICE` across volumes. Returns the
/// change, for the caller to tell the shell about with the rest of its operation
/// ([`shell_notify`](crate::windows::shell_notify)).
pub fn rename(from: &Path, to: &Path) -> windows::core::Result<Change> {
    let (from_w, to_w) = (
        HSTRING::from(verbatim(from).as_os_str()),
        HSTRING::from(verbatim(to).as_os_str()),
    );
    // SAFETY: both strings are NUL-terminated and outlive the call; no flags means no replacing
    // and no copying.
    unsafe { MoveFileExW(&from_w, &to_w, MOVE_FILE_FLAGS(0)) }?;
    let is_dir = std::fs::symlink_metadata(verbatim(to)).is_ok_and(|m| m.is_dir());
    Ok(Change::Moved {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        is_dir,
    })
}

/// Makes the folder (or with `folder` false, the empty file) `path`, as a `\\?\` path. Fails if
/// the name is taken. Returns the change, for the caller to tell the shell about with the rest of
/// its operation ([`shell_notify`](crate::windows::shell_notify)).
pub fn create(path: &Path, folder: bool) -> std::io::Result<Change> {
    let at = verbatim(path);
    if folder {
        std::fs::create_dir(&at)?;
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&at)?;
    }
    Ok(Change::Created {
        path: path.to_path_buf(),
        is_dir: folder,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// #1905: the engine can't take a source or a copy past `MAX_PATH`, written either way.
    #[test]
    fn the_engine_cant_take_paths_past_the_limit() {
        let name = "n".repeat(arke_core::path::NAME_MAX);
        let long = PathBuf::from(format!(r"C:\src\{name}"));
        assert!(engine_cannot_take(&long));
        assert!(engine_cannot_take(&verbatim(&long)));
        assert!(!engine_cannot_take(Path::new(r"C:\src\a.txt")));
    }

    /// A folder under %TEMP% whose path inside goes past `MAX_PATH`: `deep` is two levels of
    /// long names below it. Deleted afterwards; only it is ever touched.
    struct Deep {
        _root: tempfile::TempDir,
        deep: PathBuf,
    }

    impl Deep {
        fn new(tag: &str) -> Self {
            let root = crate::windows::long_tempdir(&format!("arke-longpath-{tag}-"));
            let deep = root
                .path()
                .join("a".repeat(arke_core::path::NAME_MAX))
                .join("b".repeat(100));
            fs::create_dir_all(verbatim(&deep)).unwrap();
            Self { _root: root, deep }
        }
    }

    impl Drop for Deep {
        fn drop(&mut self) {
            // TempDir's own removal doesn't take paths this long.
            if let Some(top) = self.deep.parent() {
                let _ = fs::remove_dir_all(verbatim(top));
            }
        }
    }

    /// A short path is handed over as it is; a long one in a form shorter than `MAX_PATH` that
    /// keeps the item's own name and reaches the same file, when its volume keeps 8.3 names.
    #[test]
    fn long_paths_get_a_form_the_shell_takes() {
        let short = Path::new(r"C:\Windows\notepad.exe");
        assert!(matches!(shell_form(short), Cow::Borrowed(_)));
        let deep = Deep::new("form");
        let file = deep.deep.join("abcdefg.zip");
        fs::write(verbatim(&file), "zip").unwrap();
        assert!(over_max_path(&file));
        let form = shell_form(&file);
        if short_form(&deep.deep).is_none() {
            // 8.3 names are off on this volume: nothing shorter to hand over.
            assert_eq!(&*form, file.as_path());
            return;
        }
        assert!(!over_max_path(&form), "{}", form.display());
        assert_eq!(form.file_name(), file.file_name(), "the real name stays");
        assert_eq!(fs::read_to_string(&*form).unwrap(), "zip");
        // A name too long to join the short folder: the whole path in 8.3 form.
        let long_name = deep.deep.join(format!("{}.docx", "n".repeat(240)));
        fs::write(verbatim(&long_name), "doc").unwrap();
        let form = shell_form(&long_name);
        assert!(!over_max_path(&form), "{}", form.display());
        assert_eq!(fs::read_to_string(&*form).unwrap(), "doc");
    }

    /// A file past `MAX_PATH` is reached as a shell item, one folder at a time, and the item is
    /// that file under its own long names (#712); a missing name gives none.
    #[test]
    fn long_paths_are_reached_as_shell_items() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        use windows::Win32::UI::Shell::{GPFIDL_DEFAULT, SHGetPathFromIDListEx};
        // SAFETY: initializes COM for this test thread; the shell needs it.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let deep = Deep::new("item");
        let file = deep.deep.join("abcdefg.txt");
        fs::write(verbatim(&file), "txt").unwrap();
        let item = shell_item(&file).expect("the item");
        let mut buf = vec![0u16; 32_768];
        // SAFETY: the item is a valid absolute ID list and buf is writable for its length.
        let ok = unsafe { SHGetPathFromIDListEx(item.as_ptr(), &mut buf, GPFIDL_DEFAULT) };
        assert!(ok.as_bool(), "a file system path");
        let len = buf.iter().position(|&c| c == 0).unwrap();
        // The same file; on a volume with 8.3 names the shell spells its folders so.
        let back = PathBuf::from(OsString::from_wide(&buf[..len]));
        assert_eq!(back.file_name(), file.file_name(), "{}", back.display());
        assert_eq!(fs::read_to_string(verbatim(&back)).unwrap(), "txt");
        assert!(shell_item(&deep.deep.join("missing.txt")).is_none());
    }

    /// Renames and new items past `MAX_PATH` are made, nothing taken is replaced, and a name
    /// longer than any folder can hold fails as the file system refuses it.
    #[test]
    fn renames_and_new_items_past_the_limit() {
        let deep = Deep::new("rename");
        let file = deep.deep.join("abcdefg.zip");
        fs::write(verbatim(&file), "zip").unwrap();
        let renamed = deep.deep.join("a.zip");
        rename(&file, &renamed).unwrap();
        assert_eq!(fs::read_to_string(verbatim(&renamed)).unwrap(), "zip");
        assert!(fs::symlink_metadata(verbatim(&file)).is_err());
        // Taken: refused, and what is there stays.
        fs::write(verbatim(&file), "other").unwrap();
        let taken = rename(&renamed, &file).unwrap_err();
        assert_eq!(
            arke_core::failure::from_hresult(taken.code().0),
            arke_core::failure::FailReason::NameTaken
        );
        assert_eq!(fs::read_to_string(verbatim(&file)).unwrap(), "other");

        let folder = deep.deep.join("c".repeat(arke_core::path::NAME_MAX));
        create(&folder, true).unwrap();
        assert!(fs::metadata(verbatim(&folder)).unwrap().is_dir());
        let empty = folder.join("new.txt");
        create(&empty, false).unwrap();
        assert_eq!(fs::metadata(verbatim(&empty)).unwrap().len(), 0);
        assert!(create(&empty, false).is_err(), "never replaced");
        let too_long = deep.deep.join("d".repeat(arke_core::path::NAME_MAX + 1));
        assert!(create(&too_long, true).is_err());
        assert!(fs::symlink_metadata(verbatim(&too_long)).is_err());
    }
}
