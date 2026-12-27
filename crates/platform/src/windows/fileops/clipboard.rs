// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The file clipboard, in the formats Explorer reads and writes (CF_HDROP and Preferred
//! DropEffect, or the shell's own data object), and owned global memory for it.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

use arke_core::wide;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{PCWSTR, w};

use super::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, lazy_clipboard};
use crate::error::PlatformError;
use crate::types::{ClipboardData, ClipboardFiles};
use crate::windows::long_path;

/// CF_HDROP payload: a DROPFILES header plus a double-NUL-terminated list of wide paths.
pub fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    // SAFETY: DROPFILES is a #[repr(C)] plain-data struct; reading its bytes is sound.
    let header_bytes = unsafe {
        std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<DROPFILES>())
    };
    let mut bytes = header_bytes.to_vec();
    for path in paths {
        for unit in wide(path.as_os_str()) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes
}

/// Owned HGLOBAL. Call `release` once ownership passes to the system; otherwise freed on drop.
pub struct Global(Option<HGLOBAL>);

impl Global {
    /// Movable global memory holding a copy of `bytes`.
    pub fn new(bytes: &[u8]) -> Result<Self, PlatformError> {
        // SAFETY: allocates movable global memory, owned by the guard below.
        let h = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }?;
        // Freed on drop until released, also when it can't be locked below.
        let global = Self(Some(h));
        // SAFETY: h was just allocated; unlocked below.
        let ptr = unsafe { GlobalLock(h) }.cast::<u8>();
        if ptr.is_null() {
            return Err(PlatformError::ClipboardLock);
        }
        // SAFETY: the locked block has room for bytes.len() bytes and doesn't overlap bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(h) };
        Ok(global)
    }

    /// The memory, as clipboard and data object calls take it; `None` once released.
    pub fn handle(&self) -> Option<HANDLE> {
        self.0.map(|h| HANDLE(h.0))
    }

    /// The system owns the memory now: it isn't freed on drop.
    pub const fn release(&mut self) {
        self.0 = None;
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            // A failure leaves the block allocated; there is nothing else to do in a drop.
            // SAFETY: h was allocated here and not handed to the system.
            let _ = unsafe { GlobalFree(Some(h)) };
        }
    }
}

/// Paths in an HDROP.
pub(crate) fn parse_hdrop(hdrop: HDROP) -> Vec<PathBuf> {
    // SAFETY: hdrop is valid CF_HDROP memory; u32::MAX queries the count.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    (0..count)
        .map(|i| {
            // SAFETY: hdrop is valid CF_HDROP memory and i a valid index; no buffer queries the
            // length.
            let len = unsafe { DragQueryFileW(hdrop, i, None) } as usize;
            let mut buf = vec![0u16; len + 1];
            // SAFETY: as above; the buffer is sized from the reported length.
            let n = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) } as usize;
            PathBuf::from(OsString::from_wide(&buf[..n.min(len)]))
        })
        .collect()
}

/// Open clipboard, closed on drop.
pub(super) struct OpenedClipboard;

impl OpenedClipboard {
    /// Retries for about 0.5 s while another app holds the clipboard.
    pub(super) fn open(owner: Option<HWND>) -> Result<Self, PlatformError> {
        for _ in 0..25 {
            // SAFETY: owner is None or a window created on this thread.
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(PlatformError::ClipboardBusy)
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: pairs with a successful OpenClipboard.
        if let Err(err) = unsafe { CloseClipboard() } {
            // Nothing to do in a drop, but a clipboard left open blocks every other program.
            log::warn!("clipboard: closing it failed: {err}");
        }
    }
}

/// Hidden window used only as clipboard owner; SetClipboardData fails after OpenClipboard(NULL).
struct MessageWindow(HWND);

impl MessageWindow {
    fn new() -> Result<Self, PlatformError> {
        // SAFETY: creates a message-only window (parent HWND_MESSAGE) with the built-in STATIC class.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("arke-clipboard"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }?;
        Ok(Self(hwnd))
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // A message-only window with no state; if it can't be destroyed it goes with the thread.
        // SAFETY: self.0 was created by this struct on the same thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

pub(super) fn drop_effect_format() -> u32 {
    // SAFETY: the argument is a static wide string.
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

/// Shell data object, the same kind Explorer puts on the clipboard (CF_HDROP, Shell IDList
/// Array, file names, ...) plus Preferred DropEffect. Needed for Explorer's "Paste shortcut"
/// and apps like Outlook that only accept shell formats. Parsing network paths can block, so
/// call from a background thread with COM initialized.
pub(crate) fn shell_data_object(
    paths: &[PathBuf],
    cut: bool,
) -> Result<windows::Win32::System::Com::IDataObject, PlatformError> {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Com::{
        CoTaskMemFree, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0,
        TYMED_HGLOBAL,
    };
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        BHID_DataObject, IShellItemArray, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    };
    /// Parsed PIDLs, freed together.
    struct Pidls(Vec<*mut ITEMIDLIST>);
    impl Drop for Pidls {
        fn drop(&mut self) {
            for pidl in &self.0 {
                // SAFETY: allocated by SHParseDisplayName with CoTaskMemAlloc; freed once each.
                unsafe { CoTaskMemFree(Some(pidl.cast_const().cast())) };
            }
        }
    }
    if paths.is_empty() {
        return Err(PlatformError::ClipboardEmpty);
    }
    let mut pidls = Pidls(Vec::with_capacity(paths.len()));
    for path in paths {
        // Past `MAX_PATH`, by a form the shell can parse (#645).
        let name = wide(long_path::shell_form(path).as_os_str());
        let mut pidl = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; pidl is an out variable owned by Pidls on success.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }?;
        pidls.0.push(pidl);
    }
    let list: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|p| p.cast_const()).collect();
    // SAFETY: the PIDLs in list stay alive (Pidls) for the call; the array keeps its own copies.
    let array: IShellItemArray = unsafe { SHCreateShellItemArrayFromIDLists(&list) }?;
    // SAFETY: plain call on a valid array; the data object keeps its own copies.
    let object: IDataObject = unsafe { array.BindToHandler(None, &BHID_DataObject) }?;
    // Explorer uses COPY|LINK for copy and MOVE for cut.
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    let mut mem = Global::new(&effect.to_le_bytes())?;
    let Some(handle) = mem.handle() else {
        return Err(PlatformError::GlobalMemory);
    };
    let format = FORMATETC {
        cfFormat: u16::try_from(drop_effect_format()).unwrap_or_default(),
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        u: STGMEDIUM_0 {
            hGlobal: HGLOBAL(handle.0),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // SAFETY: format and medium are valid for the call; with fRelease = true the data object
    // owns the memory on success.
    unsafe {
        object.SetData(
            std::ptr::from_ref(&format),
            std::ptr::from_ref(&medium),
            true,
        )
    }?;
    mem.release();
    Ok(object)
}

/// Puts a shell data object on the clipboard and flushes it (`OleFlushClipboard`) so the
/// data no longer depends on this thread or object staying alive.
fn set_clipboard_shell(files: &ClipboardFiles) -> Result<(), PlatformError> {
    use windows::Win32::System::Ole::{
        OleFlushClipboard, OleInitialize, OleSetClipboard, OleUninitialize,
    };
    // SAFETY: OLE init on this background thread, paired with OleUninitialize only on success.
    unsafe { OleInitialize(None) }?;
    let result = (|| {
        let object = shell_data_object(&files.paths, files.cut)?;
        // SAFETY: object is a valid data object; OLE is initialized on this thread.
        unsafe { OleSetClipboard(&object) }?;
        // SAFETY: OLE is initialized on this thread, which put the object on the clipboard.
        unsafe { OleFlushClipboard() }.map_err(PlatformError::from)
    })();
    // SAFETY: pairs with the successful OleInitialize above.
    unsafe { OleUninitialize() };
    result
}

/// Puts `files` on the clipboard, cut or copied, the way File Explorer does; returns the
/// clipboard's sequence number after it.
pub fn set_clipboard_files(files: &ClipboardFiles) -> Result<u32, PlatformError> {
    // Paths and drop effect at once, shell IDs only when a program asks for them: nothing is
    // parsed here, so thousands of files cost no more than a few.
    match lazy_clipboard::set(files) {
        Ok(seq) => return Ok(seq),
        Err(err) => log::info!("clipboard without delayed rendering: {err}"),
    }
    // Otherwise the shell data object (most formats); if e.g. a path can't be parsed, fall back
    // to a hand-built CF_HDROP.
    match set_clipboard_shell(files) {
        // SAFETY: only reads the sequence number.
        Ok(()) => return Ok(unsafe { GetClipboardSequenceNumber() }),
        Err(err) => log::info!("clipboard falling back to CF_HDROP: {err}"),
    }
    let mut hdrop = Global::new(&hdrop_bytes(&files.paths))?;
    // Explorer uses COPY|LINK for copy and MOVE for cut.
    let effect = if files.cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    let mut effect_mem = Global::new(&effect.to_le_bytes())?;
    let window = MessageWindow::new()?;
    {
        let _clipboard = OpenedClipboard::open(Some(window.0))?;
        // SAFETY: the clipboard is open on this thread.
        unsafe { EmptyClipboard() }?;
        // SAFETY: the clipboard is open on this thread; after SetClipboardData succeeds the
        // system owns the memory, hence release.
        unsafe { SetClipboardData(u32::from(CF_HDROP.0), hdrop.handle()) }?;
        hdrop.release();
        // SAFETY: as above.
        match unsafe { SetClipboardData(drop_effect_format(), effect_mem.handle()) } {
            Ok(_) => effect_mem.release(),
            // The files are on the clipboard; without the effect a paste copies them, even after
            // a cut.
            Err(err) => log::warn!("clipboard: no drop effect for the files: {err}"),
        }
    }
    // SAFETY: only reads the sequence number.
    Ok(unsafe { GetClipboardSequenceNumber() })
}

/// Before Arke exits: renders the clipboard formats no program has asked for yet, so the files
/// stay pasteable in full after Arke is gone. Does nothing if Arke put no files on the clipboard.
/// (Remote items, virtual files that can't be read without Arke, are the app's to take off.)
pub fn render_clipboard_on_quit() {
    lazy_clipboard::render_all_now();
}

/// Once Arke's last window closed and it waits in the background: makes the clipboard formats no
/// program has asked for yet and puts them there, on the clipboard's own thread, without waiting.
/// Programs reading the clipboard meanwhile (a paste, a Remote Desktop connection passing a copy
/// on) then never wait for Arke (#1888). Does nothing if Arke put no files on the clipboard.
pub fn render_clipboard_in_background() {
    lazy_clipboard::render_all_soon();
}

/// Puts `text` on the clipboard.
pub fn set_clipboard_text(text: &str) -> Result<(), PlatformError> {
    let units = wide(text);
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
    let mut mem = Global::new(&bytes)?;
    let window = MessageWindow::new()?;
    let _clipboard = OpenedClipboard::open(Some(window.0))?;
    // SAFETY: the clipboard is open on this thread.
    unsafe { EmptyClipboard() }?;
    // SAFETY: the clipboard is open on this thread; the system owns the memory on success.
    unsafe { SetClipboardData(u32::from(CF_UNICODETEXT.0), mem.handle()) }?;
    mem.release();
    Ok(())
}

/// The files on the clipboard, and its sequence number; `None` when it holds none.
pub fn clipboard_files() -> Result<Option<(ClipboardFiles, u32)>, PlatformError> {
    // SAFETY: only queries the sequence number; the clipboard isn't opened.
    let seq = unsafe { GetClipboardSequenceNumber() };
    // Files Arke put there itself are known without opening it, which another program may hold
    // for a long while ([`lazy_clipboard::own_files`]).
    if let Some(files) = lazy_clipboard::own_files() {
        return Ok(Some((files, seq)));
    }
    // SAFETY: only queries the format; the clipboard isn't opened.
    let available = unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_ok();
    if !available {
        return Ok(None);
    }
    let _clipboard = OpenedClipboard::open(None)?;
    // The handles belong to the clipboard and are only read before it closes, never freed.
    // SAFETY: the clipboard is open.
    let Ok(handle) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else {
        return Ok(None);
    };
    let paths = parse_hdrop(HDROP(handle.0));
    // SAFETY: the clipboard is open.
    let cut = unsafe { GetClipboardData(drop_effect_format()) }
        .ok()
        .and_then(|h| {
            // SAFETY: clipboard memory, read while the clipboard is open.
            unsafe { global_u32(HGLOBAL(h.0)) }
        })
        .is_some_and(|effect| effect & DROPEFFECT_MOVE != 0);
    Ok((!paths.is_empty()).then_some((ClipboardFiles { paths, cut }, seq)))
}

/// The `u32` at the start of a block of global memory, `None` when the block is shorter (any
/// program can put a block of any size under the drop-effect format) or can't be locked.
///
/// # Safety
/// `mem` must be a valid HGLOBAL that stays valid during the call.
unsafe fn global_u32(mem: HGLOBAL) -> Option<u32> {
    // SAFETY: a valid HGLOBAL, as the caller guarantees.
    if unsafe { GlobalSize(mem) } < 4 {
        return None;
    }
    // SAFETY: a valid HGLOBAL, as the caller guarantees; unlocked below.
    let ptr = unsafe { GlobalLock(mem) }.cast::<u32>();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the block is locked and at least 4 bytes long; read unaligned.
    let value = unsafe { ptr.read_unaligned() };
    // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
    // SAFETY: pairs with the GlobalLock above.
    let _ = unsafe { GlobalUnlock(mem) };
    Some(value)
}

/// Empties the clipboard if it still holds what it held at sequence number `seq` (cut files
/// that were moved).
pub fn clear_clipboard_if(seq: u32) {
    // SAFETY: only reads the sequence number. Clear only if unchanged, so content copied
    // later is kept.
    if unsafe { GetClipboardSequenceNumber() } != seq {
        return;
    }
    if let Ok(_clipboard) = OpenedClipboard::open(None) {
        // SAFETY: the clipboard is open.
        if let Err(err) = unsafe { EmptyClipboard() } {
            // The moved files stay on the clipboard; a paste of them finds nothing to move.
            log::debug!("clipboard: clearing it failed: {err}");
        }
    }
}

/// The clipboard's sequence number, which changes whenever its content does.
pub fn clipboard_seq() -> u32 {
    // SAFETY: only reads the sequence number; non-blocking.
    unsafe { GetClipboardSequenceNumber() }
}

/// Whether the clipboard offers files, on disk or virtual. Doesn't open it.
pub fn clipboard_has_files() -> bool {
    clipboard_has_paths() || crate::windows::virtual_drop::clipboard_has_virtual_files()
}

/// Whether the clipboard offers files with paths of their own. Doesn't open it.
pub fn clipboard_has_paths() -> bool {
    offers(u32::from(CF_HDROP.0))
}

/// The registered `PNG` clipboard format, which programs that keep a picture's transparency offer.
fn png_format() -> u32 {
    static FORMAT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *FORMAT.get_or_init(|| {
        // SAFETY: the argument is a static wide string.
        unsafe { RegisterClipboardFormatW(w!("PNG")) }
    })
}

/// Whether a clipboard format is offered. Doesn't open the clipboard.
fn offers(format: u32) -> bool {
    // SAFETY: only checks format availability; non-blocking.
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

/// Whether the clipboard offers a picture or text (#675). A format check only: the clipboard
/// isn't opened and nothing is read, so it is fine to ask while a menu opens.
pub fn clipboard_has_data() -> bool {
    offers(png_format()) || offers(u32::from(CF_DIB.0)) || offers(u32::from(CF_UNICODETEXT.0))
}

/// The picture or text on the clipboard (a picture first, as the more specific of the two);
/// `None` when it holds neither, or only empty text. Background thread.
pub fn clipboard_data() -> Result<Option<ClipboardData>, PlatformError> {
    let (png, dib, text) = (
        png_format(),
        u32::from(CF_DIB.0),
        u32::from(CF_UNICODETEXT.0),
    );
    if !(offers(png) || offers(dib) || offers(text)) {
        return Ok(None);
    }
    let _clipboard = OpenedClipboard::open(None)?;
    // The handles belong to the clipboard and are only read before it closes, never freed.
    let read = |format: u32| {
        // SAFETY: the clipboard is open.
        let handle = unsafe { GetClipboardData(format) }.ok()?;
        // SAFETY: clipboard memory, read while the clipboard is open.
        unsafe { global_bytes(HGLOBAL(handle.0)) }
    };
    if offers(png)
        && let Some(bytes) = read(png)
    {
        return Ok(Some(ClipboardData::Png(bytes)));
    }
    if offers(dib)
        && let Some(bytes) = read(dib)
    {
        return Ok(Some(ClipboardData::Dib(bytes)));
    }
    if offers(text)
        && let Some(bytes) = read(text)
    {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|&unit| unit != 0)
            .collect();
        if !units.is_empty() {
            return Ok(Some(ClipboardData::Text(String::from_utf16_lossy(&units))));
        }
    }
    Ok(None)
}

/// A copy of a block of global memory, `None` when it can't be locked.
///
/// # Safety
/// `mem` must be a valid HGLOBAL that stays valid during the call.
unsafe fn global_bytes(mem: HGLOBAL) -> Option<Vec<u8>> {
    // SAFETY: a valid HGLOBAL, as the caller guarantees.
    let size = unsafe { GlobalSize(mem) };
    // SAFETY: a valid HGLOBAL, as the caller guarantees; unlocked below.
    let ptr = unsafe { GlobalLock(mem) }.cast::<u8>();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the block is locked and `size` bytes long.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
    // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
    // SAFETY: pairs with the GlobalLock above.
    let _ = unsafe { GlobalUnlock(mem) };
    Some(bytes)
}

#[cfg(test)]
mod shell_clipboard_tests {
    use super::*;
    use crate::windows::fileops::Com;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};

    /// Shell data object, inspected without the clipboard: CF_HDROP with the same paths,
    /// Shell IDList Array, and the cut marker.
    #[test]
    fn shell_data_object_has_files_ids_and_the_cut_flag() {
        let tmp_dir = crate::windows::long_tempdir("arke-clip-");
        let dir = tmp_dir.path().to_path_buf();
        let a = dir.join("a.txt");
        // Non-ASCII on purpose: paths must survive the data object intact.
        let b = dir.join("b 報告.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let _com = Com::init().unwrap();
        let object = shell_data_object(&[a.clone(), b.clone()], true).unwrap();
        let format = |cf: u16| FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        };
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) };
        // SAFETY: format is valid for the call.
        let offered = unsafe { object.QueryGetData(&format(ids as u16)) };
        assert!(offered.is_ok(), "Shell IDList Array");
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(CF_HDROP.0)) }.unwrap();
        // SAFETY: a CF_HDROP medium holds an HGLOBAL.
        let hdrop = unsafe { medium.u.hGlobal };
        let paths = parse_hdrop(HDROP(hdrop.0));
        assert_eq!(paths, [a, b]);
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
        // SAFETY: format is valid for the call; the HGLOBAL is only read.
        let effect = unsafe { object.GetData(&format(drop_effect_format() as u16)) }.unwrap();
        // SAFETY: a drop effect medium holds an HGLOBAL.
        let effect = unsafe { effect.u.hGlobal };
        // SAFETY: a valid HGLOBAL; unlocked below.
        let ptr = unsafe { GlobalLock(effect) }.cast::<u32>();
        // SAFETY: the block is locked and holds the drop effect; read unaligned.
        let value = unsafe { ptr.read_unaligned() };
        assert_eq!(value & DROPEFFECT_MOVE, DROPEFFECT_MOVE, "cut");
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(effect) };
    }

    /// CF_HDROP round trip without touching the system clipboard.
    #[test]
    fn hdrop_round_trip() {
        // Non-ASCII and spaces on purpose: the UTF-16 encoding is what's under test.
        let paths = vec![
            PathBuf::from(r"C:\Users\測試\報告 2026.docx"),
            PathBuf::from(r"\\server\share\a b.txt"),
        ];
        let global = Global::new(&hdrop_bytes(&paths)).unwrap();
        let parsed = parse_hdrop(HDROP(global.0.unwrap().0));
        assert_eq!(parsed, paths);
    }

    /// A drop-effect block shorter than a `u32`, as another program may put on the clipboard,
    /// reads as no effect instead of past its end.
    #[test]
    fn short_drop_effect_is_ignored() {
        let short = Global::new(&[2, 0]).unwrap();
        // SAFETY: a valid HGLOBAL, alive until the end of the test.
        assert_eq!(unsafe { global_u32(short.0.unwrap()) }, None);
        let full = Global::new(&DROPEFFECT_MOVE.to_le_bytes()).unwrap();
        // SAFETY: a valid HGLOBAL, alive until the end of the test.
        let read = unsafe { global_u32(full.0.unwrap()) };
        assert_eq!(read, Some(DROPEFFECT_MOVE));
    }
}
