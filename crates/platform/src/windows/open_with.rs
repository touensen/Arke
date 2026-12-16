//! The apps a file's "Open with" submenu lists (#821): the ones Windows recommends for the
//! file's type, as File Explorer's submenu lists them, and opening the file with one of them.
//!
//! Only the menu host calls these (`arke.exe --shell-host`, the app's `shell_host.rs`), never
//! Arke's own process: opening a file with an app (`IAssocHandler::Invoke`) may create the app's
//! own COM objects in the process that asks, and Arke loads nothing third-party. The list comes
//! from the registry (`SHAssocEnumHandlers`); each app's icon is sent as where it is (a file and
//! an index), for Arke to read as data. Both run on a thread of the host, in an STA of their own.

use std::path::Path;

use arke_core::wide;
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::UI::Shell::{
    ASSOC_FILTER_RECOMMENDED, BHID_DataObject, IAssocHandler, IShellItem, SHAssocEnumHandlers,
    SHCreateItemFromParsingName,
};
use windows::core::{PCWSTR, PWSTR};

use crate::error::PlatformError;
use crate::types::AssocApp;
use crate::windows::fileops::Com;
use crate::windows::long_path;

/// At most this many apps are listed: File Explorer's submenu has a handful.
const MOST: usize = 16;

/// The apps Windows recommends for `path`'s type, in its order. Empty for a file without an
/// extension. Menu host only, on a background thread.
pub fn recommended_apps(path: &Path) -> Result<Vec<AssocApp>, PlatformError> {
    let _com = Com::init()?;
    let Some(ext) = dotted_extension(path) else {
        return Ok(Vec::new());
    };
    Ok(handlers(&ext)?.iter().filter_map(app_of).collect())
}

/// Opens `path` with the app Windows names `id` (an [`AssocApp::id`] from
/// [`recommended_apps`]), as File Explorer's "Open with" submenu does. `Ok(false)` when Windows
/// no longer offers that app for the file's type. Menu host only, on a background thread.
pub fn open_with_app(path: &Path, id: &str) -> Result<bool, PlatformError> {
    let _com = Com::init()?;
    let Some(ext) = dotted_extension(path) else {
        return Ok(false);
    };
    let Some(handler) = handlers(&ext)?.into_iter().find(|handler| {
        // SAFETY: plain COM call on this STA thread; the string is freed by `take`.
        unsafe { handler.GetName() }
            .ok()
            .map(take)
            .is_some_and(|name| name.eq_ignore_ascii_case(id))
    }) else {
        return Ok(false);
    };
    // Past `MAX_PATH`, by a form short enough (#645).
    let file = wide(long_path::shell_form(path).as_os_str());
    // SAFETY: COM is initialized on this thread; `file` is NUL-terminated and outlives the call.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(file.as_ptr()), None) }?;
    // SAFETY: plain COM call on this STA thread.
    let data: IDataObject = unsafe { item.BindToHandler(None, &BHID_DataObject) }?;
    // SAFETY: plain COM call; the handler starts its app with the file.
    unsafe { handler.Invoke(&data) }?;
    Ok(true)
}

/// `path`'s extension with its dot (`.txt`), as Windows' associations are keyed. A name that
/// starts with its only dot (`.gitignore`) is all extension to Windows.
fn dotted_extension(path: &Path) -> Option<String> {
    if let Some(ext) = path.extension() {
        let ext = ext.to_str()?;
        return (!ext.is_empty()).then(|| format!(".{ext}"));
    }
    let name = path.file_name()?.to_str()?;
    (name.len() > 1 && name.starts_with('.')).then(|| name.to_owned())
}

/// The apps Windows recommends for the type `ext` (`.txt`), at most [`MOST`].
fn handlers(ext: &str) -> windows::core::Result<Vec<IAssocHandler>> {
    let ext = wide(ext);
    // SAFETY: COM is initialized on this thread; `ext` is NUL-terminated and outlives the call.
    let list = unsafe { SHAssocEnumHandlers(PCWSTR(ext.as_ptr()), ASSOC_FILTER_RECOMMENDED) }?;
    let mut found = Vec::new();
    while found.len() < MOST {
        let mut one: [Option<IAssocHandler>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: plain COM call; `one` has room for the one handler asked for, and `fetched`
        // is a valid out pointer. S_FALSE (none left) is a success with nothing fetched.
        unsafe { list.Next(&mut one, Some(&raw mut fetched)) }?;
        match one {
            [Some(handler)] if fetched == 1 => found.push(handler),
            _ => break,
        }
    }
    Ok(found)
}

/// The app `handler` stands for, with where its icon is; `None` when Windows has no name for it.
fn app_of(handler: &IAssocHandler) -> Option<AssocApp> {
    // SAFETY: plain COM calls on this STA thread; the strings are freed by `take`.
    let id = take(unsafe { handler.GetName() }.ok()?);
    // SAFETY: as above.
    let name = take(unsafe { handler.GetUIName() }.ok()?);
    if id.is_empty() || name.is_empty() {
        return None;
    }
    // A handler that gives no icon location (or fails to) shows its program's own icon, when the
    // program is known by its path.
    let icon = icon_of(handler).or_else(|| exe_icon(&id));
    Some(AssocApp { id, name, icon })
}

/// The icon of the program `id` names, when `id` is the path of an `.exe` (the first icon in
/// it, as File Explorer shows a program): where a handler's own icon location is missing. `None`
/// for anything else (a packaged app's name, a relative name).
fn exe_icon(id: &str) -> Option<(String, i32)> {
    let path = Path::new(id);
    let is_exe = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    (is_exe && path.is_absolute()).then(|| (id.to_owned(), 0))
}

/// Where `handler`'s icon is: the file and the index. A packaged app's is a reference into its
/// package (`@{…}`), not a file: none then.
fn icon_of(handler: &IAssocHandler) -> Option<(String, i32)> {
    let mut file = PWSTR::null();
    let mut index = 0i32;
    // SAFETY: plain COM call on this STA thread; both are valid out pointers.
    unsafe { handler.GetIconLocation(&raw mut file, &raw mut index) }.ok()?;
    let file = take(file);
    (!file.is_empty() && !file.starts_with('@')).then_some((file, index))
}

/// A string a COM call allocated, freed.
fn take(text: PWSTR) -> String {
    if text.0.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated string allocated with CoTaskMemAlloc, not freed yet.
    let s = unsafe { text.to_string() }.unwrap_or_default();
    // SAFETY: as above; freed once, here.
    unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
    s
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{dotted_extension, exe_icon};

    #[test]
    fn a_program_path_gives_its_first_icon() {
        assert_eq!(
            exe_icon(r"C:\Tools\Edit\edit.EXE"),
            Some((r"C:\Tools\Edit\edit.EXE".to_owned(), 0))
        );
        assert_eq!(exe_icon("notepad.exe"), None);
        assert_eq!(exe_icon("Microsoft.Photos_8wekyb3d8bbwe!App"), None);
        assert_eq!(exe_icon(r"C:\Tools\readme.txt"), None);
    }

    #[test]
    fn the_type_is_the_extension_with_its_dot() {
        assert_eq!(
            dotted_extension(Path::new(r"C:\a\notes.txt")).as_deref(),
            Some(".txt")
        );
        assert_eq!(
            dotted_extension(Path::new(r"C:\a\b.tar.gz")).as_deref(),
            Some(".gz")
        );
        assert_eq!(dotted_extension(Path::new(r"C:\a\README")), None);
        assert_eq!(
            dotted_extension(Path::new(r"C:\a\.gitignore")).as_deref(),
            Some(".gitignore")
        );
    }
}
