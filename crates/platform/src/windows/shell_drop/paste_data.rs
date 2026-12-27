// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The data object [`super::bring_over_clipboard`] hands to the shell (#678).

#![expect(
    clippy::inline_always,
    clippy::ref_as_ptr,
    reason = "the macro-generated COM code trips these pedantic lints"
)]

use std::path::PathBuf;

use parking_lot::Mutex;
use windows::Win32::Foundation::{DV_E_FORMATETC, GlobalFree, S_OK};
use windows::Win32::System::Com::{
    FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA,
    STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
use windows::Win32::UI::Shell::{FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, FOF_SILENT, HDROP};
use windows::core::{BOOL, HRESULT, Ref, implement, w};

use crate::windows::fileops::clipboard::parse_hdrop;

/// The `FileOpFlags` the shell's copy of a [`PasteData`] runs with, should it copy after all: no
/// progress window, a taken name gets a new one. Errors are still shown.
const PASTE_FLAGS: u32 = FOF_SILENT.0 | FOF_NOCONFIRMMKDIR.0 | FOF_RENAMEONCOLLISION.0;

/// A data object as [`super::bring_over_clipboard`] hands it to the shell: every call goes to
/// `inner` until an answer to `CF_HDROP` lists files that are there, the ones the virtual
/// machine's tools have just brought over. They are kept in `brought`, and that answer and every
/// call after it are refused, so the shell gives up its copy without a word (checked in a VM: no
/// window, nothing written) and Arke copies them itself.
///
/// Only `IDataObject`: without `IDataObjectAsyncCapability` the shell copies within its `Drop`.
/// Not agile: `inner`, the clipboard's, belongs to the thread that got it.
#[implement(IDataObject, Agile = false)]
pub(super) struct PasteData {
    pub(super) inner: IDataObject,
    pub(super) brought: Mutex<Option<Vec<PathBuf>>>,
}

fn file_op_flags_format() -> u16 {
    // SAFETY: a constant, NUL-terminated name.
    u16::try_from(unsafe { RegisterClipboardFormatW(w!("FileOpFlags")) }).unwrap_or(0)
}

/// `PASTE_FLAGS` in a new block, for an answer to `FileOpFlags`.
fn flags_medium() -> windows::core::Result<STGMEDIUM> {
    // SAFETY: a new block of four bytes, freed by whoever takes the medium.
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of::<u32>()) }?;
    // SAFETY: the block was just made; unlocked below.
    let at = unsafe { GlobalLock(global) }.cast::<u32>();
    if at.is_null() {
        // SAFETY: made above, never handed on.
        let _ = unsafe { GlobalFree(Some(global)) };
        return Err(DV_E_FORMATETC.into());
    }
    // SAFETY: the block is locked and holds four bytes.
    unsafe { at.write_unaligned(PASTE_FLAGS) };
    // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
    // SAFETY: pairs with the GlobalLock above.
    let _ = unsafe { GlobalUnlock(global) };
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: global },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    })
}

/// The files `medium` (an answer to `CF_HDROP`) lists, when they are all there.
fn listed_there(medium: &STGMEDIUM) -> Option<Vec<PathBuf>> {
    if medium.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    // SAFETY: an HGLOBAL medium; its handle is the union's.
    let paths = parse_hdrop(HDROP(unsafe { medium.u.hGlobal }.0));
    (!paths.is_empty() && paths.iter().all(|p| p.is_absolute() && p.exists())).then_some(paths)
}

impl PasteData_Impl {
    fn given_up(&self) -> bool {
        self.brought.lock().is_some()
    }
}

impl IDataObject_Impl for PasteData_Impl {
    fn GetData(&self, format: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if self.given_up() {
            return Err(DV_E_FORMATETC.into());
        }
        // SAFETY: the caller passes a valid FORMATETC.
        let asked = unsafe { &*format };
        if asked.cfFormat == file_op_flags_format() && asked.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            return flags_medium();
        }
        // SAFETY: the caller's FORMATETC, passed on.
        let mut medium = unsafe { self.inner.GetData(format) }?;
        if asked.cfFormat == CF_HDROP.0
            && let Some(paths) = listed_there(&medium)
        {
            log::info!(
                "paste: {} brought over to {}; the shell's copy is given up",
                paths.len(),
                paths[0].parent().unwrap_or(&paths[0]).display()
            );
            *self.brought.lock() = Some(paths);
            // Not even this answer goes to the shell: VMware brings the files over within the
            // shell's copy, which goes on with the list it is given (checked in a VM, #678).
            // SAFETY: the medium came from GetData above and isn't used after this.
            unsafe { ReleaseStgMedium(&raw mut medium) };
            return Err(DV_E_FORMATETC.into());
        }
        Ok(medium)
    }

    fn GetDataHere(
        &self,
        format: *const FORMATETC,
        medium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        if self.given_up() {
            return Err(DV_E_FORMATETC.into());
        }
        // SAFETY: the caller's arguments, passed on.
        unsafe { self.inner.GetDataHere(format, medium) }
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        if self.given_up() {
            return DV_E_FORMATETC;
        }
        // SAFETY: the caller passes a valid FORMATETC.
        if unsafe { &*format }.cfFormat == file_op_flags_format() {
            return S_OK;
        }
        // SAFETY: the caller's FORMATETC, passed on.
        unsafe { self.inner.QueryGetData(format) }
    }

    fn GetCanonicalFormatEtc(&self, format: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: the caller's arguments, passed on.
        unsafe { self.inner.GetCanonicalFormatEtc(format, out) }
    }

    fn SetData(
        &self,
        format: *const FORMATETC,
        medium: *const STGMEDIUM,
        release: BOOL,
    ) -> windows::core::Result<()> {
        // SAFETY: the caller's arguments, passed on.
        unsafe { self.inner.SetData(format, medium, release.as_bool()) }
    }

    fn EnumFormatEtc(&self, direction: u32) -> windows::core::Result<IEnumFORMATETC> {
        // SAFETY: plain call, passed on.
        unsafe { self.inner.EnumFormatEtc(direction) }
    }

    fn DAdvise(
        &self,
        format: *const FORMATETC,
        advf: u32,
        sink: Ref<IAdviseSink>,
    ) -> windows::core::Result<u32> {
        // SAFETY: the caller's arguments, passed on.
        unsafe { self.inner.DAdvise(format, advf, sink.as_ref()) }
    }

    fn DUnadvise(&self, connection: u32) -> windows::core::Result<()> {
        // SAFETY: plain call, passed on.
        unsafe { self.inner.DUnadvise(connection) }
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        // SAFETY: plain call, passed on.
        unsafe { self.inner.EnumDAdvise() }
    }
}
