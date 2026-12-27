// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Show in folder" while Arke is the folder handler: a stand-in for the Explorer window the caller
//! is waiting for.
//!
//! `SHOpenFolderAndSelectItems` (browsers' "Show in folder", VS Code's reveal, ...) starts the
//! folder's `open` verb and then looks the new window up in the shell's window list
//! (`IShellWindows`), asks it for its view and calls `IShellView::SelectItem` for every item to
//! select. Without a window to find it waits 20 s and gives up (`E_ABORT`), selecting nothing;
//! Chromium runs these one after another, so the next "Show in folder" waits behind it.
//!
//! While Arke handles a folder, this module registers a small invisible shell window for that
//! folder (`RegisterPending` + `Register`, like the Files app's launcher, `OpenInFolder.cpp`,
//! including its use of the desktop folder's `ParseDisplayName`; see [`folder_locations`]), answers the
//! caller's `SelectItem` calls and hands the collected items back. The window lives for a few
//! seconds at most, on its own thread with its own message loop; nothing is shown.
//!
//! Interfaces: `IWebBrowserApp` (what the list stores), `IServiceProvider` (how the caller reaches
//! the view) and `IShellView` (`SelectItem`); everything else only has to answer politely.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::{
    E_NOINTERFACE, E_NOTIMPL, E_POINTER, HWND, LPARAM, LRESULT, SHANDLE_PTR, VARIANT_BOOL,
    VARIANT_FALSE, VARIANT_TRUE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IBindCtx,
    IDispatch, IDispatch_Impl, IServiceProvider, IServiceProvider_Impl, ITypeInfo,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::IOleWindow_Impl;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{InitVariantFromBuffer, VARIANT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    _SVGIO, FOLDERSETTINGS, IFolderView, IFolderView_Impl, ILCombine, ILGetSize, ILIsEqual,
    IShellBrowser, IShellItem, IShellView, IShellView_Impl, IShellWindows, IWebBrowser_Impl,
    IWebBrowserApp, IWebBrowserApp_Impl, SHCreateItemFromIDList, SHGetDesktopFolder,
    SHParseDisplayName, SIGDN_FILESYSPATH, SVSI_EDIT, SVSI_ENSUREVISIBLE, SVSI_FOCUSED,
    SVSI_SELECT, SWC_BROWSER, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, MSG,
    RegisterClassW, SetTimer, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BSTR, GUID, IUnknown, Interface, PCWSTR, Ref, implement};

use self::com::StandIn;
use super::to_explorer::ItemId;

/// How long the stand-in window stays registered at most.
const LIFETIME: Duration = Duration::from_millis(3000);
/// After the last `SelectItem`, how long to wait for more items of the same call series.
const SETTLE: Duration = Duration::from_millis(200);

/// State shared between the COM object and the thread that pumps its messages.
#[derive(Default)]
struct Shared {
    /// Full paths the caller asked to select, in order.
    items: Mutex<Vec<PathBuf>>,
    /// When the last item arrived.
    last_item: Mutex<Option<Instant>>,
}

/// A folder's absolute item id list, freed on drop.
pub(crate) struct Pidl(pub(crate) *mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: allocated by the shell with the COM task allocator.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

#[expect(
    clippy::inline_always,
    clippy::ref_as_ptr,
    clippy::cast_possible_wrap,
    reason = "The macro-generated code and the shell's COM signatures trip several pedantic lints"
)]
#[cfg_attr(
    not(test),
    expect(
        clippy::wildcard_imports,
        reason = "the COM objects use most of the file's imports (test builds don't lint this)"
    )
)]
mod com {
    use super::*;

    /// The stand-in window's COM object.
    #[implement(IWebBrowserApp, IServiceProvider, IShellView, IFolderView)]
    pub(super) struct StandIn {
        pub(super) hwnd: HWND,
        pub(super) folder: Pidl,
        pub(super) shared: Arc<Shared>,
    }
    use windows::core::HRESULT;
    use windows::core::IUnknownImpl as _;

    type Res<T> = windows::core::Result<T>;

    impl IDispatch_Impl for StandIn_Impl {
        fn GetTypeInfoCount(&self) -> Res<u32> {
            Ok(0)
        }
        fn GetTypeInfo(&self, _: u32, _: u32) -> Res<ITypeInfo> {
            Err(E_NOTIMPL.into())
        }
        fn GetIDsOfNames(
            &self,
            _: *const GUID,
            _: *const PCWSTR,
            _: u32,
            _: u32,
            _: *mut i32,
        ) -> Res<()> {
            // DISP_E_UNKNOWNNAME
            Err(HRESULT(0x8002_0006_u32 as i32).into())
        }
        fn Invoke(
            &self,
            _: i32,
            _: *const GUID,
            _: u32,
            _: DISPATCH_FLAGS,
            _: *const DISPPARAMS,
            _: *mut VARIANT,
            _: *mut EXCEPINFO,
            _: *mut u32,
        ) -> Res<()> {
            // DISP_E_MEMBERNOTFOUND
            Err(HRESULT(0x8002_0003_u32 as i32).into())
        }
    }

    impl IWebBrowser_Impl for StandIn_Impl {
        fn GoBack(&self) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GoForward(&self) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GoHome(&self) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GoSearch(&self) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn Navigate(
            &self,
            _: &windows::core::BSTR,
            _: *const VARIANT,
            _: *const VARIANT,
            _: *const VARIANT,
            _: *const VARIANT,
        ) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn Refresh(&self) -> Res<()> {
            Ok(())
        }
        fn Refresh2(&self, _: *const VARIANT) -> Res<()> {
            Ok(())
        }
        fn Stop(&self) -> Res<()> {
            Ok(())
        }
        fn Application(&self) -> Res<IDispatch> {
            self.this_dispatch()
        }
        fn Parent(&self) -> Res<IDispatch> {
            self.this_dispatch()
        }
        fn Container(&self) -> Res<IDispatch> {
            self.this_dispatch()
        }
        fn Document(&self) -> Res<IDispatch> {
            self.this_dispatch()
        }
        fn TopLevelContainer(&self) -> Res<VARIANT_BOOL> {
            Ok(VARIANT_TRUE)
        }
        fn Type(&self) -> Res<BSTR> {
            Ok(BSTR::from("Arke"))
        }
        fn Left(&self) -> Res<i32> {
            Ok(0)
        }
        fn SetLeft(&self, _: i32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn Top(&self) -> Res<i32> {
            Ok(0)
        }
        fn SetTop(&self, _: i32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn Width(&self) -> Res<i32> {
            Ok(0)
        }
        fn SetWidth(&self, _: i32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn Height(&self) -> Res<i32> {
            Ok(0)
        }
        fn SetHeight(&self, _: i32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn LocationName(&self) -> Res<BSTR> {
            Ok(BSTR::new())
        }
        fn LocationURL(&self) -> Res<BSTR> {
            Ok(BSTR::new())
        }
        fn Busy(&self) -> Res<VARIANT_BOOL> {
            Ok(VARIANT_FALSE)
        }
    }

    impl IWebBrowserApp_Impl for StandIn_Impl {
        fn Quit(&self) -> Res<()> {
            Ok(())
        }
        fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Res<()> {
            Ok(())
        }
        fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetProperty(&self, _: &BSTR) -> Res<VARIANT> {
            Err(E_NOTIMPL.into())
        }
        fn Name(&self) -> Res<BSTR> {
            Ok(BSTR::from("Arke"))
        }
        fn HWND(&self) -> Res<SHANDLE_PTR> {
            Ok(SHANDLE_PTR(self.hwnd.0 as isize))
        }
        fn FullName(&self) -> Res<BSTR> {
            let exe = std::env::current_exe().unwrap_or_default();
            Ok(BSTR::from(exe.to_string_lossy().as_ref()))
        }
        fn Path(&self) -> Res<BSTR> {
            self.FullName()
        }
        fn Visible(&self) -> Res<VARIANT_BOOL> {
            Ok(VARIANT_FALSE)
        }
        fn SetVisible(&self, _: VARIANT_BOOL) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn StatusBar(&self) -> Res<VARIANT_BOOL> {
            Ok(VARIANT_FALSE)
        }
        fn SetStatusBar(&self, _: VARIANT_BOOL) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn StatusText(&self) -> Res<BSTR> {
            Ok(BSTR::new())
        }
        fn SetStatusText(&self, _: &BSTR) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn ToolBar(&self) -> Res<i32> {
            Ok(0)
        }
        fn SetToolBar(&self, _: i32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn MenuBar(&self) -> Res<VARIANT_BOOL> {
            Ok(VARIANT_FALSE)
        }
        fn SetMenuBar(&self, _: VARIANT_BOOL) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn FullScreen(&self) -> Res<VARIANT_BOOL> {
            Ok(VARIANT_FALSE)
        }
        fn SetFullScreen(&self, _: VARIANT_BOOL) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
    }

    impl IServiceProvider_Impl for StandIn_Impl {
        fn QueryService(
            &self,
            service: *const GUID,
            riid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> Res<()> {
            if riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            let unknown: IUnknown = self.to_interface();
            // SAFETY: riid and ppv are valid; QueryInterface fills ppv on success.
            let found = unsafe { unknown.query(riid, ppv) }.ok();
            // SAFETY: service is null or points to a GUID supplied by the caller for this call.
            let service = unsafe { service.as_ref() }.copied();
            // SAFETY: riid was checked for null above and points to the caller's GUID.
            let iid = unsafe { *riid };
            log::debug!(
                "shell window: QueryService({service:?}, {iid:?}): {}",
                if found.is_ok() { "ok" } else { "not supported" }
            );
            found
        }
    }

    impl IOleWindow_Impl for StandIn_Impl {
        fn GetWindow(&self) -> Res<HWND> {
            Ok(self.hwnd)
        }
        fn ContextSensitiveHelp(&self, _: windows::core::BOOL) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
    }

    impl IShellView_Impl for StandIn_Impl {
        fn TranslateAccelerator(
            &self,
            _: *const windows::Win32::UI::WindowsAndMessaging::MSG,
        ) -> HRESULT {
            E_NOTIMPL
        }
        fn EnableModeless(&self, _: windows::core::BOOL) -> Res<()> {
            Ok(())
        }
        fn UIActivate(&self, _: u32) -> Res<()> {
            Ok(())
        }
        fn Refresh(&self) -> Res<()> {
            Ok(())
        }
        fn CreateViewWindow(
            &self,
            _: Ref<IShellView>,
            _: *const FOLDERSETTINGS,
            _: Ref<IShellBrowser>,
            _: *const windows::Win32::Foundation::RECT,
        ) -> Res<HWND> {
            Err(E_NOTIMPL.into())
        }
        fn DestroyViewWindow(&self) -> Res<()> {
            Ok(())
        }
        fn GetCurrentInfo(&self) -> Res<FOLDERSETTINGS> {
            Ok(FOLDERSETTINGS::default())
        }
        fn AddPropertySheetPages(
            &self,
            _: u32,
            _: windows::Win32::UI::Controls::LPFNSVADDPROPSHEETPAGE,
            _: LPARAM,
        ) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SaveViewState(&self) -> Res<()> {
            Ok(())
        }
        fn SelectItem(&self, item: *const ITEMIDLIST, flags: u32) -> Res<()> {
            let wanted =
                (SVSI_SELECT.0 | SVSI_FOCUSED.0 | SVSI_ENSUREVISIBLE.0 | SVSI_EDIT.0) as u32;
            if item.is_null() || flags & wanted == 0 {
                return Ok(());
            }
            self.record(item, flags)
        }
        fn GetItemObject(&self, _: &_SVGIO, riid: *const GUID, ppv: *mut *mut c_void) -> Res<()> {
            if riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            // The background object is the folder view (multi-item selection goes through it).
            let unknown: IUnknown = self.to_interface();
            // SAFETY: riid and ppv are valid; QueryInterface fills ppv on success.
            unsafe { unknown.query(riid, ppv) }.ok()
        }
    }

    impl IFolderView_Impl for StandIn_Impl {
        fn GetCurrentViewMode(&self) -> Res<u32> {
            Ok(1)
        }
        fn SetCurrentViewMode(&self, _: u32) -> Res<()> {
            Ok(())
        }
        fn GetFolder(&self, _: *const GUID, _: *mut *mut c_void) -> Res<()> {
            Err(E_NOINTERFACE.into())
        }
        fn Item(&self, _: i32) -> Res<*mut ITEMIDLIST> {
            Err(E_NOTIMPL.into())
        }
        fn ItemCount(&self, _: &_SVGIO) -> Res<i32> {
            Ok(0)
        }
        fn Items(&self, _: &_SVGIO, _: *const GUID, _: *mut *mut c_void) -> Res<()> {
            Err(E_NOINTERFACE.into())
        }
        fn GetSelectionMarkedItem(&self) -> Res<i32> {
            Ok(-1)
        }
        fn GetFocusedItem(&self) -> Res<i32> {
            Ok(-1)
        }
        fn GetItemPosition(&self, _: *const ITEMIDLIST) -> Res<windows::Win32::Foundation::POINT> {
            Err(E_NOTIMPL.into())
        }
        fn GetSpacing(&self, _: *mut windows::Win32::Foundation::POINT) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetDefaultSpacing(&self) -> Res<windows::Win32::Foundation::POINT> {
            Err(E_NOTIMPL.into())
        }
        fn GetAutoArrange(&self) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SelectItem(&self, _: i32, _: u32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SelectAndPositionItems(
            &self,
            count: u32,
            items: *const *const ITEMIDLIST,
            _: *const windows::Win32::Foundation::POINT,
            flags: u32,
        ) -> Res<()> {
            if items.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: the caller passes `count` item id list pointers, and items isn't null.
            let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
            for &item in items {
                self.record(item, flags)?;
            }
            Ok(())
        }
    }

    impl StandIn_Impl {
        /// Notes that the caller selected the child item `item` of the folder.
        fn record(&self, item: *const ITEMIDLIST, flags: u32) -> Res<()> {
            let wanted =
                (SVSI_SELECT.0 | SVSI_FOCUSED.0 | SVSI_ENSUREVISIBLE.0 | SVSI_EDIT.0) as u32;
            if item.is_null() || flags & wanted == 0 {
                return Ok(());
            }
            // SAFETY: the folder's list is owned by self and item is a valid child item id list
            // for the call; the combined list is freed below.
            let full = unsafe { ILCombine(Some(self.folder.0.cast_const()), Some(item)) };
            if full.is_null() {
                return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
            }
            // SAFETY: full is a valid absolute item id list; the item keeps its own copy.
            let shell_item: Res<IShellItem> = unsafe { SHCreateItemFromIDList(full) };
            // SAFETY: ILCombine allocated full with the COM allocator; it is not used after this.
            unsafe { CoTaskMemFree(Some(full.cast_const().cast())) };
            let shell_item = shell_item?;
            // SAFETY: plain call on a valid shell item; the name is freed below.
            let name = unsafe { shell_item.GetDisplayName(SIGDN_FILESYSPATH) }?;
            // SAFETY: GetDisplayName returned a NUL-terminated string.
            let path = unsafe { name.to_string() }.ok().map(PathBuf::from);
            // SAFETY: the shell allocated name with the COM allocator; it is not used after this.
            unsafe { CoTaskMemFree(Some(name.0.cast_const().cast())) };
            log::info!("shell window: item selected (flags {flags:#x}): {path:?}");
            if let Some(path) = path {
                self.shared.items.lock().push(path);
                *self.shared.last_item.lock() = Some(Instant::now());
            }
            Ok(())
        }

        fn this_dispatch(&self) -> Res<IDispatch> {
            let unknown: IUnknown = self.to_interface();
            unknown.cast()
        }
    }
}

/// The thread's hidden window; messages are only needed so the window is a real one.
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: forwards to the default procedure with the same arguments.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// Handle to the running stand-in window.
pub struct Linger(JoinHandle<()>);

impl Linger {
    /// Waits until the window's lifetime is over (a forwarding process must stay alive that long to
    /// pass on a late selection).
    pub fn wait(self) {
        let _ = self.0.join();
    }
}

/// Registers the stand-in window for `folder` and, once the caller selected items in it, calls
/// `deliver(folder, items)` from the window's thread. `None` when no thread could be started.
/// A file (a `.7z` someone opens with Arke) is no folder a caller selects in: no window is
/// registered for it, which would tell the shell that file is open as a folder (#913).
pub fn start(
    folder: PathBuf,
    deliver: impl FnOnce(PathBuf, Vec<PathBuf>) + Send + 'static,
) -> Option<Linger> {
    start_for(folder, None, deliver)
}

/// [`start`] for a caller that handed over the folder itself, `asked`: the window is registered
/// under that item id list too, whatever the caller made it from (#1336).
pub fn start_for(
    folder: PathBuf,
    asked: Option<ItemId>,
    deliver: impl FnOnce(PathBuf, Vec<PathBuf>) + Send + 'static,
) -> Option<Linger> {
    std::thread::Builder::new()
        .name("shell-window".into())
        .spawn(move || {
            // On this thread, so the request it comes with isn't held up by the look.
            if std::fs::metadata(&folder).is_ok_and(|meta| !meta.is_dir()) {
                log::info!("shell window: none for a file, {}", folder.display());
                return;
            }
            let items = run(&folder, asked.as_ref());
            if !items.is_empty() {
                deliver(folder, items);
            }
        })
        .ok()
        .map(Linger)
}

/// Runs the message loop; returns what the caller selected.
fn run(folder: &std::path::Path, asked: Option<&ItemId>) -> Vec<PathBuf> {
    // SAFETY: first COM call on this thread; paired with CoUninitialize below when it succeeds.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let items = register_and_wait(folder, asked).unwrap_or_else(|err| {
        log::info!("shell window for {}: {err}", folder.display());
        Vec::new()
    });
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    items
}

/// The folder's item id lists the caller may look the window up by. `SHParseDisplayName` and the
/// desktop folder's `ParseDisplayName` (what Chromium and Electron use for "Show in folder") give
/// different lists for anything under the user profile (Downloads, projects), and the shell's
/// window list only finds a window registered with the very list the caller has: with just one
/// of them the caller waits 20 s, gives up and nothing is selected (#6). A caller that starts from
/// the known folder Downloads has a third one (#1336), so the list it handed over, `asked`, comes
/// first. All that differ are registered.
fn folder_locations(name: PCWSTR, asked: Option<&ItemId>) -> windows::core::Result<Vec<Pidl>> {
    fn add(out: &mut Vec<Pidl>, list: Pidl) {
        // SAFETY: both lists are valid and owned by their Pidl for the call.
        let same = |known: &Pidl| unsafe { ILIsEqual(known.0.cast_const(), list.0.cast_const()) };
        if !list.0.is_null() && !out.iter().any(|known| same(known).as_bool()) {
            out.push(list);
        }
    }
    let mut out = Vec::new();
    if let Some(asked) = asked {
        // SAFETY: duplicates a valid list with the COM allocator.
        add(
            &mut out,
            Pidl(unsafe { ILCombine(Some(asked.list()), None) }),
        );
    }
    let mut raw = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated; raw receives an allocated item id list.
    unsafe { SHParseDisplayName(name, None, &raw mut raw, 0, None) }?;
    add(&mut out, Pidl(raw));
    // SAFETY: plain shell call.
    if let Ok(desktop) = unsafe { SHGetDesktopFolder() } {
        let mut raw = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; raw receives an allocated item id list, owned by the
        // Pidl that wraps it below.
        let parsed = unsafe {
            desktop.ParseDisplayName(
                HWND::default(),
                None::<&IBindCtx>,
                name,
                None,
                &raw mut raw,
                std::ptr::null_mut(),
            )
        };
        if parsed.is_ok() {
            add(&mut out, Pidl(raw));
        }
    }
    Ok(out)
}

/// One registration in the shell's window list: a hidden window and the object answering for it.
/// Revokes what was registered and destroys the window on drop, also when `register` stops
/// part way, so the shell's window list never points at a dead window. Dropped on the thread
/// that created the window.
struct Registration {
    windows: IShellWindows,
    hwnd: HWND,
    /// Kept alive until the registration is revoked (dropped after `drop` has run).
    stand_in: Option<IWebBrowserApp>,
    pending: Option<i32>,
    cookie: Option<i32>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // A registration left behind would point the shell's window list at a dead window, so a
        // failure is logged; revoking a cookie twice is harmless.
        if let Some(cookie) = self.cookie {
            // SAFETY: valid interface; the cookie came from Register.
            if let Err(err) = unsafe { self.windows.Revoke(cookie) } {
                log::debug!("shell window: revoking the registration failed: {err}");
            }
        }
        if let Some(pending) = self.pending
            && self.cookie != Some(pending)
        {
            // SAFETY: valid interface; the cookie came from RegisterPending.
            if let Err(err) = unsafe { self.windows.Revoke(pending) } {
                log::debug!("shell window: revoking the pending registration failed: {err}");
            }
        }
        // SAFETY: the window was created by register on this thread, which drops this.
        if let Err(err) = unsafe { DestroyWindow(self.hwnd) } {
            log::debug!("shell window: destroying the window failed: {err}");
        }
    }
}

/// Creates a hidden, cloaked window and registers a stand-in for `location` with it.
fn register(
    windows: &IShellWindows,
    location: &Pidl,
    shared: &Arc<Shared>,
) -> windows::core::Result<Registration> {
    let class = windows::core::w!("ArkeShellWindow");
    // SAFETY: the module handle of this executable; not freed.
    let instance = unsafe { GetModuleHandleW(None) }?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // Registering twice (a second window or folder in this process) fails harmlessly.
    // SAFETY: registers a window class of this module; the window procedure is defined above and
    // the class name is a static string.
    unsafe { RegisterClassW(&raw const wc) };
    // SAFETY: the class was registered above (now or by an earlier window); the strings are static.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WINDOW_EX_STYLE(0),
            class,
            windows::core::w!("Arke"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }?;
    // From here on every way out of this function, errors included, cleans up through it.
    let mut registration = Registration {
        windows: windows.clone(),
        hwnd,
        stand_in: None,
        pending: None,
        cookie: None,
    };
    let cloak: i32 = 1;
    // SAFETY: cloaks our own window; the attribute value outlives the call.
    let cloaked = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const cloak).cast(),
            size_of::<i32>() as u32,
        )
    };
    // The window is never shown, so an uncloaked one still stays invisible; worth a note only.
    if let Err(err) = cloaked {
        log::debug!("shell window: cloaking the window failed: {err}");
    }
    let stand_in: IWebBrowserApp = StandIn {
        hwnd,
        folder: Pidl({
            // The object keeps its own copy of the folder's item id list.
            // SAFETY: duplicates a valid list with the COM allocator.
            unsafe { ILCombine(Some(location.0.cast_const()), None) }
        }),
        shared: Arc::clone(shared),
    }
    .into();
    let dispatch: IDispatch = stand_in.cast()?;
    registration.stand_in = Some(stand_in);
    // SAFETY: location is a valid item id list.
    let size = unsafe { ILGetSize(Some(location.0.cast_const())) };
    // SAFETY: the list is valid for size bytes; the variant owns a copy.
    let variant = unsafe { InitVariantFromBuffer(location.0.cast_const().cast(), size) }?;
    let empty = VARIANT::default();
    // SAFETY: plain call, no arguments.
    let thread = unsafe { GetCurrentThreadId() }.cast_signed();
    // SAFETY: valid interface; the variants outlive the call.
    let pending = unsafe {
        windows.RegisterPending(thread, &raw const variant, &raw const empty, SWC_BROWSER)
    }?;
    registration.pending = Some(pending);
    // SAFETY: valid interface; the list keeps its own reference to the dispatch object.
    let cookie = unsafe { windows.Register(&dispatch, hwnd.0 as i32, SWC_BROWSER) }?;
    registration.cookie = Some(cookie);
    // SAFETY: valid interface; the variant outlives the call.
    unsafe { windows.OnNavigate(cookie, &raw const variant) }?;
    Ok(registration)
}

fn register_and_wait(
    folder: &std::path::Path,
    asked: Option<&ItemId>,
) -> windows::core::Result<Vec<PathBuf>> {
    let name: Vec<u16> = arke_core::wide(folder);
    let locations = folder_locations(PCWSTR(name.as_ptr()), asked)?;
    // SAFETY: standard COM activation of the shell's window list.
    let windows: IShellWindows =
        unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER) }?;
    let shared = Arc::new(Shared::default());
    let mut registrations = Vec::new();
    for location in &locations {
        match register(&windows, location, &shared) {
            Ok(registration) => registrations.push(registration),
            Err(err) if !registrations.is_empty() => {
                log::info!("shell window: second registration failed: {err}");
            }
            Err(err) => return Err(err),
        }
    }
    let registered = Instant::now();
    log::info!(
        "shell window registered for {} ({} item id lists)",
        folder.display(),
        registrations.len()
    );

    // SAFETY: a thread timer, so WM_TIMER arrives in this thread's queue.
    let lifetime = unsafe {
        SetTimer(
            None,
            0,
            u32::try_from(LIFETIME.as_millis()).unwrap_or(3000),
            None,
        )
    };
    // SAFETY: a thread timer, so WM_TIMER arrives in this thread's queue.
    let tick = unsafe { SetTimer(None, 0, 50, None) };
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out pointer; blocks until a message arrives.
        if unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 <= 0 {
            break;
        }
        if msg.message == WM_TIMER && msg.hwnd.0.is_null() {
            let settled = shared
                .last_item
                .lock()
                .is_some_and(|at| at.elapsed() >= SETTLE);
            if msg.wParam.0 == lifetime || (msg.wParam.0 == tick && settled) {
                break;
            }
        }
        // The result only says whether a character message was posted; nothing to do either way.
        // SAFETY: msg came from GetMessageW.
        let _ = unsafe { TranslateMessage(&raw const msg) };
        // SAFETY: msg came from GetMessageW.
        unsafe { DispatchMessageW(&raw const msg) };
    }
    // Best-effort cleanup: the thread ends right after, which takes its timers with it.
    // SAFETY: a thread timer set above.
    let _ = unsafe { KillTimer(None, lifetime) };
    // SAFETY: a thread timer set above.
    let _ = unsafe { KillTimer(None, tick) };
    // Revokes the registrations and destroys their windows.
    drop(registrations);
    let items = std::mem::take(&mut *shared.items.lock());
    log::info!(
        "shell window for {}: {} items selected, closed after {} ms",
        folder.display(),
        items.len(),
        registered.elapsed().as_millis()
    );
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::fileops::Com;

    /// #1336: a caller may have made its item id list for the folder in a way of its own (from
    /// the known folder Downloads), and finds only a window registered under that very list.
    #[test]
    fn the_callers_own_list_is_registered_too() {
        let _com = Com::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let name = arke_core::wide(dir.path());
        let name = PCWSTR(name.as_ptr());
        let by_name = folder_locations(name, None).unwrap().len();
        assert!((1..=2).contains(&by_name));

        // Any other list will do for one the names don't give.
        let own = ItemId::parse(r"C:\").unwrap();
        let lists = folder_locations(name, Some(&own)).unwrap();
        assert_eq!(lists.len(), by_name + 1);
        // SAFETY: both lists are valid and alive through the call.
        assert!(unsafe { ILIsEqual(lists[0].0.cast_const(), own.list()) }.as_bool());

        // One the names give as well is registered once.
        let same = ItemId::parse(&dir.path().to_string_lossy()).unwrap();
        let lists = folder_locations(name, Some(&same)).unwrap();
        assert_eq!(lists.len(), by_name);
    }
}
