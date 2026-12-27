// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Taskbar jump list: favorite and recent folders that open in Arke, plus a "New window" task.
//!
//! Uses `ICustomDestinationList`; Windows stores the list in the Recent folder, no registry
//! writes. Each entry is a shortcut to arke.exe with the folder as argument. Entries the user
//! removed from the list are never added back.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use arke_core::wide;
use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemAlloc};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
};
use windows::core::{Interface, PCWSTR, PWSTR};

/// Max entries per category; Windows shows only about ten by default anyway.
const MAX_PER_CATEGORY: usize = 8;

/// Shortcut arguments: the quoted folder path, as Arke writes it for a place in an archive.
fn args_for(folder: &Path) -> String {
    format!("\"{}\"", folder.display())
}

/// Display title: folder name, or the full path for drive roots.
fn title_for(folder: &Path) -> String {
    arke_core::path::shown_name(folder)
}

/// VT_LPWSTR PROPVARIANT. The string is CoTaskMemAlloc'd and freed by PropVariantClear on drop.
pub(crate) fn string_variant(text: &str) -> Option<PROPVARIANT> {
    let units = wide(text);
    let bytes = units.len() * 2;
    // SAFETY: allocates `bytes`, fully written below and then owned by the PROPVARIANT.
    let ptr = unsafe { CoTaskMemAlloc(bytes) }.cast::<u16>();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: ptr points to freshly allocated memory of sufficient size.
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len()) };
    Some(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_LPWSTR,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    pwszVal: PWSTR(ptr),
                },
            }),
        },
    })
}

/// Builds one jump list shortcut to `exe` with the given arguments, title, tooltip and icon.
///
/// # Safety
/// COM must be initialized on this thread.
unsafe fn link(
    exe: &Path,
    args: &str,
    title: &str,
    tip: &str,
    icon: (&str, i32),
) -> Option<IShellLinkW> {
    // SAFETY: COM is initialized per the contract.
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let exe_w = wide(exe.as_os_str());
    // SAFETY: a COM call on the link made above; the string outlives it.
    unsafe { link.SetPath(PCWSTR(exe_w.as_ptr())) }.ok()?;
    let args_w = wide(args);
    // SAFETY: as above.
    unsafe { link.SetArguments(PCWSTR(args_w.as_ptr())) }.ok()?;
    let tip_w = wide(tip);
    // Ignored: a link without its tooltip works the same.
    // SAFETY: as above.
    let _ = unsafe { link.SetDescription(PCWSTR(tip_w.as_ptr())) };
    let icon_w = wide(icon.0);
    // Ignored: a link without its icon shows the exe's.
    // SAFETY: as above.
    let _ = unsafe { link.SetIconLocation(PCWSTR(icon_w.as_ptr()), icon.1) };
    let store: IPropertyStore = link.cast().ok()?;
    let value = string_variant(title)?;
    let key = PKEY_Title;
    // SAFETY: a COM call on the link's property store; key and value outlive it.
    unsafe { store.SetValue(&raw const key, &raw const value) }.ok()?;
    // SAFETY: a COM call on the link's property store.
    unsafe { store.Commit() }.ok()?;
    Some(link)
}

/// Arguments of entries the user removed; these must not be added back.
///
/// # Safety
/// COM must be initialized on this thread.
unsafe fn removed_args(removed: &IObjectArray) -> HashSet<String> {
    let mut out = HashSet::new();
    // SAFETY: COM is initialized per the contract; `removed` is a valid interface.
    let count = unsafe { removed.GetCount() }.unwrap_or(0);
    for i in 0..count {
        // SAFETY: as above; `i` is below the count.
        let Ok(link) = (unsafe { removed.GetAt::<IShellLinkW>(i) }) else {
            continue;
        };
        let mut buf = [0u16; 1024];
        // SAFETY: a COM call on a link from the array; buf is writable for the call.
        if unsafe { link.GetArguments(&mut buf) }.is_ok() {
            let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
            out.insert(String::from_utf16_lossy(&buf[..end]));
        }
    }
    out
}

/// The words of the jump list, in the user's language, and how a new window is asked for.
pub struct Labels<'a> {
    /// The favorites' category (named so it doesn't clash with Windows' own "Pinned").
    pub favorites: &'a str,
    /// The recent folders' category.
    pub recent: &'a str,
    /// The task that opens a new window.
    pub new_window: &'a str,
    /// The arguments that task starts arke.exe with.
    pub new_window_args: &'a str,
}

/// Replaces the jump list. Call from a background thread; initializes COM.
pub fn update(
    pinned: &[PathBuf],
    recent: &[PathBuf],
    labels: &Labels<'_>,
) -> Result<(), crate::error::PlatformError> {
    let exe = crate::paths::own_exe()?;
    let _com = crate::windows::fileops::Com::init()?;
    let folder_icon = (r"%SystemRoot%\System32\imageres.dll", 3);
    // Every COM call below runs on this thread, where COM is initialized; all interfaces are
    // created and used here.
    // SAFETY: as above.
    let list: ICustomDestinationList =
        unsafe { CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER) }?;
    let mut slots = 0u32;
    // SAFETY: as above; slots is a valid out pointer.
    let removed: IObjectArray = unsafe { list.BeginList(&raw mut slots) }?;
    // SAFETY: as above.
    let skip = unsafe { removed_args(&removed) };
    let category = |items: &[PathBuf], exclude: &[PathBuf]| -> Option<IObjectArray> {
        // SAFETY: as above.
        let col: IObjectCollection =
            unsafe { CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER) }
                .ok()?;
        let mut added = 0;
        for folder in items {
            if added >= MAX_PER_CATEGORY {
                break;
            }
            let args = args_for(folder);
            if skip.contains(&args) || exclude.contains(folder) {
                continue;
            }
            let tip = arke_core::path::shown_text(folder);
            // SAFETY: as above.
            let made = unsafe { link(&exe, &args, &title_for(folder), &tip, folder_icon) };
            if let Some(link) = made {
                // Ignored: the entry is left out; the rest of the list still goes in.
                // SAFETY: as above.
                let _ = unsafe { col.AddObject(&link) };
                added += 1;
            }
        }
        (added > 0).then(|| col.cast().ok()).flatten()
    };
    if let Some(arr) = category(pinned, &[]) {
        let name = wide(labels.favorites);
        // A removed entry makes the whole category fail. They are skipped above; if it
        // still fails, the category is left out.
        // SAFETY: as above; name outlives the call.
        let _ = unsafe { list.AppendCategory(PCWSTR(name.as_ptr()), &arr) };
    }
    if let Some(arr) = category(recent, pinned) {
        let name = wide(labels.recent);
        // Ignored: as above, a category that fails is left out.
        // SAFETY: as above; name outlives the call.
        let _ = unsafe { list.AppendCategory(PCWSTR(name.as_ptr()), &arr) };
    }
    // Task: new window (handed to the running instance when Arke stays resident), a window
    // even in single window mode.
    // SAFETY: as above.
    let tasks: IObjectCollection =
        unsafe { CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER) }?;
    let exe_icon = exe.display().to_string();
    let title = labels.new_window;
    let args = labels.new_window_args;
    // SAFETY: as above.
    let made = unsafe { link(&exe, args, title, title, (&exe_icon, 0)) };
    if let Some(new_window) = made {
        // Ignored: the list goes in without the task.
        // SAFETY: as above.
        let _ = unsafe { tasks.AddObject(&new_window) };
    }
    let tasks: IObjectArray = tasks.cast()?;
    // Ignored: the list goes in without its tasks.
    // SAFETY: as above.
    let _ = unsafe { list.AddUserTasks(&tasks) };
    // SAFETY: as above.
    Ok(unsafe { list.CommitList() }?)
}

/// Removes Arke's jump list (uninstall): the one of the AppUserModelID `app_id`
/// (`windows/app_id.rs`), and the one Windows kept under the ID it derived from the exe path, which
/// versions before 0.11 had. Call from a background thread; initializes COM.
pub fn clear(app_id: &str) -> Result<(), crate::error::PlatformError> {
    let _com = crate::windows::fileops::Com::init()?;
    // SAFETY: COM is initialized; the list is created and used on this thread.
    let list: ICustomDestinationList =
        unsafe { CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER) }?;
    // Ignored: there may be no list under the derived ID. A null ID is this process's own: the
    // derived one, as the uninstaller starts Arke before it takes its ID.
    // SAFETY: as above.
    let _ = unsafe { list.DeleteList(PCWSTR::null()) };
    let id = wide(app_id);
    // SAFETY: as above; id is NUL-terminated and outlives the call.
    Ok(unsafe { list.DeleteList(PCWSTR(id.as_ptr())) }?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_and_titles() {
        assert_eq!(
            args_for(Path::new(r"C:\Users\me\My Photos")),
            r#""C:\Users\me\My Photos""#
        );
        assert_eq!(title_for(Path::new(r"C:\Users\me\My Photos")), "My Photos");
        assert_eq!(title_for(Path::new(r"D:\")), r"D:\");
    }

    /// An archive is started with the path Arke knows it by, and named as its file.
    #[test]
    fn the_jump_list_names_archives_as_their_files() {
        let archive = Path::new("archive://C:/docs/my pack.zip!");
        assert_eq!(args_for(archive), r#""archive://C:/docs/my pack.zip!""#);
        assert_eq!(title_for(archive), "my pack.zip");
    }

    #[test]
    fn makes_a_titled_link() {
        let _com = crate::windows::fileops::Com::init().unwrap();
        // SAFETY: COM is initialized above.
        let made = unsafe {
            link(
                Path::new(r"C:\Windows\notepad.exe"),
                r#""C:\Temp""#,
                "Temp",
                r"C:\Temp",
                (r"%SystemRoot%\System32\imageres.dll", 3),
            )
        };
        assert!(made.is_some());
    }
}
