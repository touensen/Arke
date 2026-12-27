// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows' share panel for files, opened for one of Arke's own windows.
//!
//! "Share" in the Windows menu asks the window the menu is in for this panel, and Windows opens it
//! only for a window of the process asking. The menu host has none: the command always failed there
//! with "invalid window handle". So Arke opens the panel itself.

use std::path::PathBuf;

use windows::ApplicationModel::DataTransfer::{
    DataPackage, DataRequestedEventArgs, DataTransferManager,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::IDataTransferManagerInterop;
use windows::core::{HSTRING, Interface, Ref, factory};
use windows_collections::IIterable;

use crate::error::PlatformError;
use crate::types::WindowRef;

/// Opens the panel over `owner` to share `files`, called `title` there. Returns at once; the files
/// are opened in the background as the panel asks for them. Call on the window's thread.
pub fn share(files: Vec<PathBuf>, title: &str, owner: WindowRef) -> Result<(), PlatformError> {
    let window = HWND(owner.raw() as *mut _);
    let interop = factory::<DataTransferManager, IDataTransferManagerInterop>()?;
    // SAFETY: plain call for a live window of this process.
    let manager: DataTransferManager = unsafe { interop.GetForWindow(window) }?;
    let title = HSTRING::from(title);
    let files = parking_lot::Mutex::new(Some(files));
    // Told once what is shared: the window's next share brings a handler of its own.
    let token = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let mine = std::sync::Arc::clone(&token);
    let asked = TypedEventHandler::new(
        move |manager: Ref<DataTransferManager>, args: Ref<DataRequestedEventArgs>| {
            let Some(files) = files.lock().take() else {
                return Ok(());
            };
            if let Ok(manager) = manager.ok() {
                // Ignored: left in place it has nothing more to give.
                let _ =
                    manager.RemoveDataRequested(mine.load(std::sync::atomic::Ordering::Acquire));
            }
            let request = args.ok()?.Request()?;
            let data = request.Data()?;
            data.Properties()?.SetTitle(&title)?;
            let deferral = request.GetDeferral()?;
            crate::spawn_thread("share-files", move || {
                if let Err(err) = put(&data, &files) {
                    log::warn!("share: can't give the files: {err}");
                }
                // Ignored: the panel was closed meanwhile.
                let _ = deferral.Complete();
            });
            Ok(())
        },
    );
    token.store(
        manager.DataRequested(&asked)?,
        std::sync::atomic::Ordering::Release,
    );
    // SAFETY: as above.
    unsafe { interop.ShowShareUIForWindow(window) }?;
    Ok(())
}

/// Puts the files in what is shared. Background thread.
fn put(data: &DataPackage, files: &[PathBuf]) -> windows::core::Result<()> {
    // SAFETY: this background thread's own COM init; CoUninitialize only on success.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let result = (|| {
        let mut items: Vec<Option<IStorageItem>> = Vec::with_capacity(files.len());
        for file in files {
            let file =
                StorageFile::GetFileFromPathAsync(&HSTRING::from(file.as_os_str()))?.join()?;
            items.push(Some(file.cast()?));
        }
        data.SetStorageItemsReadOnly(&IIterable::from(items))
    })();
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    result
}
