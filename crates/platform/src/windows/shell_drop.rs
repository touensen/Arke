// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drops for the shell (#553): a drag from another program that lists files but names none.
//!
//! Some sources only work through the drop target of the folder in the shell, which runs the
//! folder's drag-and-drop handlers (`Directory\shellex\DragDropHandlers`) as File Explorer does on
//! any drop. Bandizip's "fast drag and drop" is one: its data object names no files, and its handler
//! learns the folder dropped on and extracts straight into it.
//!
//! Those handlers are third-party shell extensions, which stay out of Arke's process: the data
//! object is marshaled in Arke ([`marshal`]) and dropped on the folder in the menu host
//! ([`drop_on_folder`], `shell_host.rs`). The source is still inside its drag while this runs, so it
//! answers the host's calls on the data object itself.
//!
//! A paste of files a virtual machine's tools list but haven't brought over (#678) starts the same
//! way ([`bring_over_clipboard`]): only the shell's own copy makes the tools bring them over.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::Marshal::{
    CoMarshalInterface, CoReleaseMarshalData, CoUnmarshalInterface,
};
use windows::Win32::System::Com::{
    IDataObject, IStream, MSHCTX_LOCAL, MSHLFLAGS_NORMAL, STREAM_SEEK_CUR, STREAM_SEEK_SET,
};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    MK_ALT, OleGetClipboard, OleInitialize,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Shell::{
    ILFindLastID, ILFree, IShellFolder, SHBindToParent, SHCreateMemStream, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
};
use windows::core::{Interface, PCWSTR};

use crate::error::PlatformError;
use arke_core::wide;

#[cfg(test)]
mod fake_vm;
mod paste_data;
use paste_data::PasteData;

/// `data` marshaled for one use in another process on this machine (the menu host). Call on the
/// thread the drop came in on, while it is handled.
pub fn marshal(data: &IDataObject) -> Result<Vec<u8>, PlatformError> {
    // SAFETY: an empty memory stream; no arguments to keep alive.
    let stream = unsafe { SHCreateMemStream(None) }.ok_or(PlatformError::GlobalMemory)?;
    // SAFETY: plain COM calls; the stream and the data object outlive them.
    unsafe {
        CoMarshalInterface(
            &stream,
            &IDataObject::IID,
            data,
            MSHCTX_LOCAL.0 as u32,
            None,
            MSHLFLAGS_NORMAL.0 as u32,
        )
    }?;
    read_all(&stream).inspect_err(|_| {
        // The reference the marshaling holds is given back, since nobody will unmarshal it.
        if rewind(&stream).is_ok() {
            // SAFETY: the stream holds the marshaled data, from its start.
            let _ = unsafe { CoReleaseMarshalData(&stream) };
        }
    })
}

/// The `MK_` flags of the keys held, for [`drop_on_folder`].
pub fn held_keys(control: bool, shift: bool, alt: bool) -> u32 {
    [(control, MK_CONTROL.0), (shift, MK_SHIFT.0), (alt, MK_ALT)]
        .into_iter()
        .filter_map(|(held, flag)| held.then_some(flag))
        .fold(0, |keys, flag| keys | flag)
}

/// The effects a source allows (copy, move, link), for [`drop_on_folder`].
pub fn allowed_effects(copy: bool, moves: bool, link: bool) -> u32 {
    [
        (copy, DROPEFFECT_COPY.0),
        (moves, DROPEFFECT_MOVE.0),
        (link, DROPEFFECT_LINK.0),
    ]
    .into_iter()
    .filter_map(|(allowed, flag)| allowed.then_some(flag))
    .fold(0, |effects, flag| effects | flag)
}

fn rewind(stream: &IStream) -> windows::core::Result<()> {
    // SAFETY: plain COM call; no position wanted back.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }
}

/// What was written to `stream`, from its start.
fn read_all(stream: &IStream) -> Result<Vec<u8>, PlatformError> {
    let mut len = 0u64;
    // SAFETY: `len` receives the position, which is the length written.
    unsafe { stream.Seek(0, STREAM_SEEK_CUR, Some(&raw mut len)) }?;
    rewind(stream)?;
    let mut bytes =
        vec![0u8; usize::try_from(len).map_err(|_too_big| PlatformError::GlobalMemory)?];
    let mut read = 0u32;
    let want = u32::try_from(bytes.len()).map_err(|_too_big| PlatformError::GlobalMemory)?;
    // SAFETY: `bytes` has room for `want` bytes; `read` receives how many came.
    unsafe { stream.Read(bytes.as_mut_ptr().cast(), want, Some(&raw mut read)) }.ok()?;
    bytes.truncate(read as usize);
    Ok(bytes)
}

/// Drops the data object `marshaled` (from [`marshal`]) on `folder`'s drop target in the shell,
/// as File Explorer would on a drop into it: `keys` are the `MK_` flags of the keys held (Ctrl,
/// Shift, Alt), `allowed` the effects the source allows. Returns once the drop target has taken
/// the drop or turned it down.
///
/// Runs on a thread of its own, which keeps pumping messages afterwards for handlers that go on
/// through them (as the menu thread does after a command): run it in the menu host.
pub fn drop_on_folder(
    marshaled: Vec<u8>,
    folder: PathBuf,
    keys: u32,
    allowed: u32,
) -> Result<(), PlatformError> {
    let (done, result) = flume::bounded(1);
    std::thread::Builder::new()
        .name("shell-drop".into())
        .spawn(move || {
            // SAFETY: first OLE call on this new thread; it is never uninitialized, since the
            // thread pumps messages until the process exits.
            let ole = unsafe { OleInitialize(None) };
            if let Err(err) = ole {
                let _ = done.send(Err(err.into()));
                return;
            }
            let _ = done.send(drop_now(&marshaled, &folder, keys, allowed));
            pump_forever();
        })?;
    result
        .recv()
        .map_err(|_hung_up| PlatformError::MenuThreadNoReply)?
}

fn drop_now(marshaled: &[u8], folder: &Path, keys: u32, allowed: u32) -> Result<(), PlatformError> {
    // SAFETY: the stream copies the bytes.
    let stream =
        unsafe { SHCreateMemStream(Some(marshaled)) }.ok_or(PlatformError::GlobalMemory)?;
    // SAFETY: the stream holds a marshaled IDataObject from `marshal`.
    let data: IDataObject = unsafe { CoUnmarshalInterface(&stream) }?;
    drop_data(&data, folder, keys, allowed)
}

/// Drops `data` on `folder`'s drop target in the shell, as [`drop_on_folder`] describes. STA
/// thread with OLE.
fn drop_data(
    data: &IDataObject,
    folder: &Path,
    keys: u32,
    allowed: u32,
) -> Result<(), PlatformError> {
    let target = drop_target_of(folder, HWND::default())?;
    let held = MODIFIERKEYS_FLAGS(keys | MK_LBUTTON.0);
    let at = POINTL::default();
    let mut effect = DROPEFFECT(allowed);
    // SAFETY: plain COM calls on this STA thread; `effect` is a valid in/out pointer.
    unsafe { target.DragEnter(data, held, at, &raw mut effect) }?;
    if effect != DROPEFFECT_NONE {
        effect = DROPEFFECT(allowed);
        // SAFETY: as above.
        unsafe { target.DragOver(held, at, &raw mut effect) }?;
    }
    if effect == DROPEFFECT_NONE {
        // SAFETY: ends the DragEnter above.
        let _ = unsafe { target.DragLeave() };
        log::info!("shell drop into {}: turned down", folder.display());
        return Err(PlatformError::DropRefused);
    }
    // SAFETY: as above; the button is up by now.
    unsafe { target.Drop(data, MODIFIERKEYS_FLAGS(keys), at, &raw mut effect) }?;
    log::info!(
        "shell drop into {}: taken (effect {})",
        folder.display(),
        effect.0
    );
    Ok(())
}

/// Has a virtual machine's tools bring over the files the clipboard lists (#678), and returns
/// where they are now, for Arke to copy them into `folder` itself. No call Arke makes on the
/// clipboard's data object makes the tools do it, not even the `GetData(CF_HDROP)` that does
/// within the shell's copy; the shell's copy always does. So the clipboard is dropped on
/// `folder`'s drop target, wrapped in a [`PasteData`] that gives the shell's copy up as soon as
/// the files are there (VMware brings them over within that one call). `None` if the shell
/// copied them itself all the same (no window of its own; a taken name gets a new one).
///
/// Runs on a thread of its own, which keeps pumping messages afterwards, as [`drop_on_folder`]
/// does: run it in the menu host. Returns once the files are brought over, however long that
/// takes.
pub fn bring_over_clipboard(folder: PathBuf) -> Result<Option<Vec<PathBuf>>, PlatformError> {
    let (done, result) = flume::bounded(1);
    std::thread::Builder::new()
        .name("shell-paste".into())
        .spawn(move || {
            // SAFETY: first OLE call on this new thread; it is never uninitialized, since the
            // thread pumps messages until the process exits.
            let ole = unsafe { OleInitialize(None) };
            if let Err(err) = ole {
                let _ = done.send(Err(err.into()));
                return;
            }
            // SAFETY: plain call; OLE is up on this thread.
            let brought = unsafe { OleGetClipboard() }
                .map_err(PlatformError::from)
                .and_then(|inner| bring_over(inner, &folder));
            let _ = done.send(brought);
            pump_forever();
        })?;
    result
        .recv()
        .map_err(|_hung_up| PlatformError::MenuThreadNoReply)?
}

/// [`bring_over_clipboard`]'s drop of `inner` on `folder`, on an STA thread with OLE.
fn bring_over(inner: IDataObject, folder: &Path) -> Result<Option<Vec<PathBuf>>, PlatformError> {
    let started = std::time::Instant::now();
    let data: IDataObject = PasteData {
        inner,
        brought: parking_lot::Mutex::new(None),
    }
    .into();
    let dropped = drop_data(&data, folder, 0, DROPEFFECT_COPY.0);
    // SAFETY: `data` is the PasteData made above, on this thread.
    let paste = unsafe { windows::core::AsImpl::<PasteData>::as_impl(&data) };
    let brought = paste.brought.lock().take();
    log::info!(
        "paste: the shell's drop of the clipboard on {} over in {:?}: {}",
        folder.display(),
        started.elapsed(),
        match (&brought, &dropped) {
            (Some(_), _) => "brought over, given up",
            (None, Ok(())) => "copied by the shell",
            (None, Err(_)) => "failed",
        }
    );
    match brought {
        // Given up on purpose: the shell's refusal is no failure.
        Some(paths) => Ok(Some(paths)),
        None => dropped.map(|()| None),
    }
}

/// The drop target of `path` in the shell (a folder, or a Send To target), as File Explorer
/// drops on it.
pub(crate) fn drop_target_of(path: &Path, owner: HWND) -> windows::core::Result<IDropTarget> {
    ui_object_of(path, owner)
}

/// The UI object `T` (`IDropTarget`, `IContextMenu`, ...) of `path` in the shell, from its
/// parent folder's `GetUIObjectOf`, as File Explorer asks for it.
pub(crate) fn ui_object_of<T: Interface>(path: &Path, owner: HWND) -> windows::core::Result<T> {
    let name = wide(path.as_os_str());
    let mut pidl = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated; the PIDL is freed below.
    unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }?;
    let object = (|| {
        // SAFETY: pidl is a valid absolute PIDL until it is freed below.
        let parent: IShellFolder = unsafe { SHBindToParent(pidl, None) }?;
        // SAFETY: as above; `child` points into it.
        let child = [unsafe { ILFindLastID(pidl) }.cast_const()];
        // SAFETY: plain COM call; child is valid for the call.
        unsafe { parent.GetUIObjectOf(owner, &child, None) }
    })();
    // SAFETY: allocated by SHParseDisplayName and freed once, here; `child` is gone with the
    // closure.
    unsafe { ILFree(Some(pidl.cast_const())) };
    object
}

/// Pumps this thread's messages until the process exits.
pub(crate) fn pump_forever() {
    let mut msg = MSG::default();
    // SAFETY: standard message loop; msg is a valid output buffer.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {
        // SAFETY: msg came from GetMessageW.
        let _ = unsafe { TranslateMessage(&raw const msg) };
        // SAFETY: as above.
        unsafe { DispatchMessageW(&raw const msg) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};
    use windows::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW};

    #[test]
    fn keys_and_effects_are_their_flags() {
        assert_eq!(held_keys(false, false, false), 0);
        assert_eq!(
            held_keys(true, true, true),
            MK_CONTROL.0 | MK_SHIFT.0 | MK_ALT
        );
        assert_eq!(allowed_effects(true, false, false), DROPEFFECT_COPY.0);
        assert_eq!(
            allowed_effects(true, true, true),
            (DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK).0
        );
    }

    /// The source of a drag: a file's own data object (the shell's) on an STA thread of its own
    /// that keeps answering calls, as a program inside its drag does, until `done` is set.
    fn source(file: PathBuf, done: Arc<AtomicBool>) -> (Vec<u8>, std::thread::JoinHandle<()>) {
        let (tx, rx) = flume::bounded(1);
        let thread = std::thread::spawn(move || {
            // SAFETY: this new thread joins an STA for the shell calls below.
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            {
                let name = wide(file.as_os_str());
                // SAFETY: name is NUL-terminated.
                let item: IShellItem =
                    unsafe { SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None) }.unwrap();
                // SAFETY: plain COM call.
                let data: IDataObject =
                    unsafe { item.BindToHandler(None, &BHID_DataObject) }.unwrap();
                tx.send(marshal(&data).unwrap()).unwrap();
                let mut msg = MSG::default();
                while !done.load(Ordering::SeqCst) {
                    // SAFETY: msg is a valid output buffer.
                    while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        // SAFETY: msg came from PeekMessageW.
                        unsafe { DispatchMessageW(&raw const msg) };
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            if com.is_ok() {
                // SAFETY: pairs with the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
        });
        (rx.recv().unwrap(), thread)
    }

    /// [`bring_over`] of `inner` (made on the thread) into `dest`, on an STA thread of its own:
    /// where the files are, `None` if the shell copied them itself.
    fn bring_over_on_thread(
        inner: impl FnOnce() -> IDataObject + Send + 'static,
        dest: &Path,
    ) -> Option<Vec<PathBuf>> {
        let dest = dest.to_path_buf();
        std::thread::spawn(move || {
            // SAFETY: first OLE call on this new thread, paired below.
            unsafe { OleInitialize(None) }.unwrap();
            let brought = bring_over(inner(), &dest).unwrap();
            // SAFETY: pairs with OleInitialize above.
            unsafe { windows::Win32::System::Ole::OleUninitialize() };
            brought
        })
        .join()
        .unwrap()
    }

    fn names_in(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// #678: files a virtual machine's tools bring over only within the shell's copy (see
    /// `fake_vm.rs`). The shell's drop target makes them do it, its copy is given up once they are
    /// there, and they are found where the tools put them: the destination is left for Arke to
    /// copy into.
    #[test]
    fn files_a_vm_brings_over_in_the_shells_copy_are_found_and_left_to_copy() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        // The batch folder of an earlier copy is there; the files are never in it.
        let staging = dir.path().join("VMwareDnD");
        let earlier = staging.join("2bb06846");
        std::fs::create_dir_all(&earlier).unwrap();
        let written_to = staging.join("ed4e6011");
        let files = vec![
            ("a.bin".to_owned(), vec![7u8; 300_000]),
            ("b.txt".to_owned(), b"hello".to_vec()),
        ];
        let vm = fake_vm::FakeVm::new(
            files.clone(),
            earlier,
            written_to.clone(),
            std::time::Duration::from_millis(300),
        );
        let expected = vm.paths_in(&written_to);
        let brought = bring_over_on_thread(move || vm.into(), &dest);
        assert_eq!(brought, Some(expected));
        for (name, body) in &files {
            assert_eq!(&std::fs::read(written_to.join(name)).unwrap(), body);
        }
        assert!(
            names_in(&dest).is_empty(),
            "the shell copied nothing: {:?}",
            names_in(&dest)
        );
    }

    /// Files the clipboard lists that are there from the start: given up at once too, with them,
    /// and nothing is written by the shell.
    #[test]
    fn files_already_there_are_found_without_the_shell_copying() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "hello").unwrap();
        let name = wide(file.as_os_str());
        let brought = bring_over_on_thread(
            move || {
                // SAFETY: name is NUL-terminated.
                let item: IShellItem =
                    unsafe { SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None) }.unwrap();
                // SAFETY: plain COM call.
                unsafe { item.BindToHandler(None, &BHID_DataObject) }.unwrap()
            },
            &dest,
        );
        // The shell may spell the temp folder its own way (long names).
        let brought = brought.unwrap();
        assert_eq!(brought.len(), 1);
        assert_eq!(brought[0].file_name(), file.file_name());
        assert!(names_in(&dest).is_empty());
    }

    /// A data object marshaled and dropped on another folder through the shell's drop target
    /// lands there.
    #[test]
    fn a_marshaled_drop_lands_in_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("src");
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let file = from.join("a.txt");
        std::fs::write(&file, "hello").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let (marshaled, thread) = source(file, Arc::clone(&done));
        assert!(!marshaled.is_empty());
        let dropped = drop_on_folder(
            marshaled,
            dest.clone(),
            held_keys(true, false, false),
            allowed_effects(true, true, false),
        );
        // The shell may copy in the background of the drop; give it a moment.
        let copied = dest.join("a.txt");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while dropped.is_ok() && !copied.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        done.store(true, Ordering::SeqCst);
        thread.join().unwrap();
        dropped.unwrap();
        // Ctrl held: a copy, as File Explorer makes.
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "hello");
        assert!(from.join("a.txt").exists());
    }
}
