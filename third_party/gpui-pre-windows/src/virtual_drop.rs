//! Arke: drops of virtual files.
//!
//! Some sources don't list files on disk (`CF_HDROP`). They describe each item with
//! `FileGroupDescriptorW` (or the ANSI `FileGroupDescriptor`) and hand over its bytes through
//! `FileContents` when asked: Outlook attachments, images dragged out of a browser, files inside a
//! zip folder, a phone's files. GPUI's drop events only carry paths, so such a drop lists one
//! marker path, [`VIRTUAL_DROP_ROOT`], and while the drop is dispatched the data object can be
//! taken with [`take_dropped_data_object`]. A data object that also lists files on disk is
//! dropped as those files, as before.
//!
//! A source that lists files but names none (an archive manager that extracts straight into the
//! folder it is dropped on, Bandizip's "fast drag and drop", #553) works only through the drop
//! target of the folder in the shell, which runs the folder's drag-and-drop handlers as File
//! Explorer does. Such a drop lists the marker [`SHELL_DROP_ROOT`], and its data object can be
//! taken the same way, to hand on to that drop target.
//!
//! A source that only makes the files it lists once the drop has returned (a browser downloads
//! what a web page drags out then, [`makes_files_later`]) is dropped as virtual files too: the app
//! asks it for them in the background.
//!
//! A source that makes its files as the drop asks for them, before it returns (an archive manager
//! extracts them then), and a drop that can wait for them (`drop_effect.rs`): the drop lists the
//! places they will have, and its data object can be taken the same way, to ask on another thread.
//! The source deletes the files once the drop returns, so the app waits for them, handling
//! messages, in [`before_drop_returns`].
//!
//! When a drag offers none of these, its formats are logged, so a report says what the source
//! offered.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use windows::{
    Win32::{
        Foundation::S_OK,
        System::{
            Com::{
                CoTaskMemFree, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
            },
            DataExchange::{GetClipboardFormatNameW, RegisterClipboardFormatW},
            Ole::CF_HDROP,
        },
        UI::Shell::IDataObjectAsyncCapability,
    },
    core::{BOOL, Interface as _, w},
};

/// The one path a drop of virtual files lists.
pub const VIRTUAL_DROP_ROOT: &str = r"\\?\virtual-drop";

thread_local! {
    /// The data object of the virtual drop being dispatched.
    static DROPPED: RefCell<Option<IDataObject>> = const { RefCell::new(None) };
    /// What [`before_drop_returns`] was given while a drop was dispatched.
    static WAIT: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// The one path a drop for the shell's drop target lists (see the module docs).
pub const SHELL_DROP_ROOT: &str = r"\\?\shell-drop";

/// Whether these dropped paths are a drop of virtual files (see the module docs).
pub fn is_virtual_drop(paths: &[PathBuf]) -> bool {
    matches!(paths, [only] if only.as_path() == Path::new(VIRTUAL_DROP_ROOT))
}

/// Whether these dropped paths are a drop for the shell's drop target (see the module docs).
pub fn is_shell_drop(paths: &[PathBuf]) -> bool {
    matches!(paths, [only] if only.as_path() == Path::new(SHELL_DROP_ROOT))
}

/// The data object of a drop of virtual files or for the shell, while that drop is being
/// dispatched (inside the `on_drop` handler, on the thread that received it). `None` afterwards
/// or once taken.
pub fn take_dropped_data_object() -> Option<IDataObject> {
    DROPPED.with(|dropped| dropped.borrow_mut().take())
}

/// Runs `wait` once the drop being dispatched was handled, before it returns to its source. The
/// app isn't borrowed then, so `wait` can handle messages (`handle_message`) until what the drop
/// needs of its source is there.
pub fn before_drop_returns(wait: impl FnOnce() + 'static) {
    WAIT.with(|cell| *cell.borrow_mut() = Some(Box::new(wait)));
}

/// The wait the drop just dispatched asked for.
pub(crate) fn take_wait() -> Option<Box<dyn FnOnce()>> {
    WAIT.with(|cell| cell.borrow_mut().take())
}

/// What a drop of `data` lists: its files on disk, else the marker of virtual files, else `None`.
pub fn drop_paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    // SAFETY: `data` is a live data object; the helper only queries and reads it.
    unsafe { crate::window::dropped_paths(data) }.map(|paths| paths.into_vec())
}

/// Runs `dispatch` with `data` available to [`take_dropped_data_object`].
pub(crate) fn offered_while<R>(data: &IDataObject, dispatch: impl FnOnce() -> R) -> R {
    DROPPED.with(|dropped| *dropped.borrow_mut() = Some(data.clone()));
    let result = dispatch();
    DROPPED.with(|dropped| dropped.borrow_mut().take());
    result
}

/// `FileGroupDescriptorW` and `FileGroupDescriptor`.
fn descriptor_formats() -> [u16; 2] {
    static FORMATS: OnceLock<[u16; 2]> = OnceLock::new();
    *FORMATS.get_or_init(|| {
        // SAFETY: registering a format name has no preconditions.
        unsafe {
            [
                RegisterClipboardFormatW(w!("FileGroupDescriptorW")) as u16,
                RegisterClipboardFormatW(w!("FileGroupDescriptor")) as u16,
            ]
        }
    })
}

/// Whether `data` describes virtual files.
pub(crate) fn offers_virtual_files(data: &IDataObject) -> bool {
    descriptor_formats().into_iter().any(|format| {
        let query = FORMATETC {
            cfFormat: format,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // SAFETY: `query` lives for the call.
        format != 0 && unsafe { data.QueryGetData(&query) } == S_OK
    })
}

/// Whether `data` lists files (`CF_HDROP`) that it only hands over to a drop that told it it
/// finishes later (`IDataObjectAsyncCapability`), once the drop has returned: a browser downloads
/// what a web page drags out then. Only asked of a drag that handed over no files.
pub(crate) fn makes_files_later(data: &IDataObject) -> bool {
    let Ok(capability) = data.cast::<IDataObjectAsyncCapability>() else {
        return false;
    };
    // SAFETY: plain call on a live interface.
    let finishes_later = unsafe { capability.GetAsyncMode() }.is_ok_and(BOOL::as_bool);
    let query = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: `query` lives for the call.
    finishes_later && unsafe { data.QueryGetData(&query) } == S_OK
}

/// Whether `CF_HDROP` is among the formats `data` lists. Some sources (WinSCP) list it and hand it
/// over, while `QueryGetData` says they don't have it.
pub(crate) fn lists_files(data: &IDataObject) -> bool {
    listed_formats(data)
        .iter()
        .any(|&(format, _)| format == CF_HDROP.0)
}

/// The formats `data` lists and their media, at most 64.
fn listed_formats(data: &IDataObject) -> Vec<(u16, u32)> {
    // SAFETY: enumerating is read-only; each FORMATETC's target device is freed as documented.
    unsafe {
        let Ok(list) = data.EnumFormatEtc(DATADIR_GET.0 as u32) else {
            return Vec::new();
        };
        let mut formats = Vec::new();
        while formats.len() < 64 {
            let mut one = [FORMATETC::default()];
            let mut fetched = 0;
            if list.Next(&mut one, Some(&mut fetched)) != S_OK || fetched == 0 {
                break;
            }
            let [format] = one;
            if !format.ptd.is_null() {
                CoTaskMemFree(Some(format.ptd as _));
            }
            formats.push((format.cfFormat, format.tymed));
        }
        formats
    }
}

/// The formats `data` offers, by name, at most 64 (for a log line).
fn format_names(data: &IDataObject) -> Vec<String> {
    let name = |format: u16| {
        let mut name = [0u16; 128];
        // SAFETY: `name` is valid for the call, which writes at most its length.
        let len = unsafe { GetClipboardFormatNameW(u32::from(format), &mut name) };
        if len > 0 {
            String::from_utf16_lossy(&name[..len as usize])
        } else {
            standard_format_name(format)
        }
    };
    listed_formats(data)
        .into_iter()
        .map(|(format, tymed)| format!("{} (tymed {tymed})", name(format)))
        .collect()
}

/// The name of a predefined clipboard format, which `GetClipboardFormatNameW` doesn't know.
fn standard_format_name(format: u16) -> String {
    match format {
        1 => "CF_TEXT".to_owned(),
        2 => "CF_BITMAP".to_owned(),
        8 => "CF_DIB".to_owned(),
        13 => "CF_UNICODETEXT".to_owned(),
        15 => "CF_HDROP".to_owned(),
        16 => "CF_LOCALE".to_owned(),
        17 => "CF_DIBV5".to_owned(),
        other => other.to_string(),
    }
}

/// Logs the formats `data` offers (a drag nothing here can take).
pub(crate) fn log_formats(data: &IDataObject) {
    log::info!(
        "drag offers no files; formats: {}",
        format_names(data).join(", ")
    );
}

/// What a drop takes from a data object, for the log: `paths` is what the drop lists.
fn describe_choice(offers_virtual: bool, paths: &[PathBuf]) -> String {
    if is_virtual_drop(paths) {
        "virtual files (FileGroupDescriptor + FileContents)".to_owned()
    } else if is_shell_drop(paths) {
        "CF_HDROP naming no files: handed to the folder's shell drop target".to_owned()
    } else if offers_virtual {
        format!(
            "CF_HDROP, {} path(s); virtual files are offered too and left unused",
            paths.len()
        )
    } else {
        format!("CF_HDROP, {} path(s)", paths.len())
    }
}

/// Logs the formats a drop offers and which of them it takes, so a report says what the source
/// handed over (a source can offer real files and virtual ones at once, and the two end up with
/// different attributes).
pub(crate) fn log_drop(data: &IDataObject, paths: &[PathBuf]) {
    log::info!(
        "drop offers: {}; taking: {}",
        format_names(data).join(", "),
        describe_choice(offers_virtual_files(data), paths)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_which_format_a_drop_takes() {
        let marker = [PathBuf::from(VIRTUAL_DROP_ROOT)];
        let files = [PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")];
        assert!(describe_choice(true, &marker).starts_with("virtual files"));
        assert_eq!(describe_choice(false, &files), "CF_HDROP, 2 path(s)");
        assert!(describe_choice(true, &files).contains("left unused"));
        let shell = [PathBuf::from(SHELL_DROP_ROOT)];
        assert!(describe_choice(false, &shell).contains("shell drop target"));
        assert!(is_shell_drop(&shell) && !is_virtual_drop(&shell));
        assert!(!is_shell_drop(&marker) && !is_shell_drop(&files));
    }

    #[test]
    fn names_the_predefined_formats() {
        assert_eq!(standard_format_name(15), "CF_HDROP");
        assert_eq!(standard_format_name(999), "999");
    }
}
