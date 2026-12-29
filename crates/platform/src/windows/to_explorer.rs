// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Opens in File Explorer what Arke doesn't show (Control Panel, phones, network places), as
//! Windows itself would without Arke.
//!
//! The item itself is handed over, not its name: some parsing names can't be read back, Windows'
//! own included. `control fonts` opens an item named `::{26EE...}\0\Fonts`, and given that text
//! `explorer.exe` shows Documents (#1003).
//!
//! It is opened with the machine's own folder class (`HKLM\Software\Classes\Folder`), so the folder
//! verbs "Open folders in Arke" registers for the user aren't asked and it never comes back to
//! Arke (#913).

use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider,
};
use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegOpenKeyExW};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, ILGetSize, IShellBrowser, IShellItem, IShellWindows,
    SBSP_DEFBROWSER, SEE_MASK_CLASSKEY, SEE_MASK_FLAG_NO_UI, SEE_MASK_IDLIST, SEE_MASK_NOASYNC,
    SHCreateItemFromIDList, SHELLEXECUTEINFOW, SHGetIDListFromObject, SHParseDisplayName,
    SID_STopLevelBrowser, SIGDN_DESKTOPABSOLUTEPARSING, ShellExecuteExW, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{Error, IUnknown, Interface as _, Owned, Param, w};

use super::takeover::{EXPLORER_CLASS, class_name, explorer_windows};

/// An item of the shell's: its absolute ID list, which can be kept and sent between threads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemId(Vec<u8>);

impl ItemId {
    /// The ID of a shell item.
    pub fn of(item: impl Param<IUnknown>) -> Option<Self> {
        // SAFETY: a live shell object; the list returned is ours and freed by `take`.
        let list = unsafe { SHGetIDListFromObject(item) }.ok()?;
        // SAFETY: the list was just allocated for us and isn't used after this.
        unsafe { Self::take(list) }
    }

    /// The absolute ID list, valid as long as `self`.
    pub(crate) fn list(&self) -> *const ITEMIDLIST {
        self.0.as_ptr().cast()
    }

    /// The item `name` (`shell:...`, `::{CLSID}`, a path) names. COM must be initialized.
    pub(crate) fn parse(name: &str) -> Option<Self> {
        let name = windows::core::HSTRING::from(name);
        let mut list = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; list is a valid out pointer.
        unsafe { SHParseDisplayName(&name, None, &raw mut list, 0, None) }.ok()?;
        // SAFETY: as in `of`.
        unsafe { Self::take(list) }
    }

    /// The item whose parsing name is `name`, among those the place it is in lists: for a name the
    /// shell gives but can't read back (Fonts in Control Panel). COM must be initialized.
    fn listed(name: &str) -> Option<Self> {
        let (place, _) = name.rsplit_once('\\')?;
        let name = name.strip_prefix("shell:").unwrap_or(name);
        let place = Self::parse(place)?;
        // SAFETY: a valid absolute ID list, alive through the call.
        let place: IShellItem = unsafe { SHCreateItemFromIDList(place.0.as_ptr().cast()) }.ok()?;
        // SAFETY: a live item.
        let list: IEnumShellItems = unsafe { place.BindToHandler(None, &BHID_EnumItems) }.ok()?;
        loop {
            let mut item = [None];
            // Ignored: at the end nothing is returned, whatever the answer.
            // SAFETY: one slot to fill, ours.
            let _ = unsafe { list.Next(&mut item, None) };
            let [Some(item)] = item else {
                return None;
            };
            // SAFETY: a live item.
            let Ok(text) = (unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }) else {
                continue;
            };
            // SAFETY: a NUL-terminated string the call allocated.
            let same =
                unsafe { text.to_string() }.is_ok_and(|text| text.eq_ignore_ascii_case(name));
            // SAFETY: allocated with the COM task allocator for us; not used after this.
            unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
            if same {
                return Self::of(&item);
            }
        }
    }

    /// Copies an absolute ID list.
    ///
    /// # Safety
    ///
    /// `list` is null or a valid ID list.
    pub(crate) unsafe fn copy(list: *const ITEMIDLIST) -> Option<Self> {
        if list.is_null() {
            return None;
        }
        // SAFETY: a valid list, by the caller.
        let len = unsafe { ILGetSize(Some(list)) } as usize;
        // SAFETY: the list is `len` bytes long, its terminator included.
        let bytes = unsafe { std::slice::from_raw_parts(list.cast::<u8>(), len) };
        Some(Self(bytes.to_vec()))
    }

    /// [`Self::copy`], then frees `list`.
    ///
    /// # Safety
    ///
    /// `list` is null or an ID list the shell allocated for the caller, not used after this.
    unsafe fn take(list: *mut ITEMIDLIST) -> Option<Self> {
        // SAFETY: by the caller.
        let id = unsafe { Self::copy(list) };
        // SAFETY: allocated with the COM task allocator (null is fine); freed once, here.
        unsafe { CoTaskMemFree(Some(list.cast_const().cast())) };
        id
    }

    /// Opens the item in File Explorer, or wherever Windows shows it (some Control Panel pages are
    /// in Settings now). `false` when Windows can't.
    pub fn open(self) -> bool {
        on_com_thread(move || self.run()).unwrap_or(false)
    }

    fn run(&self) -> bool {
        let mut class = HKEY::default();
        // SAFETY: the name is static; class is a valid out pointer.
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                w!(r"Software\Classes\Folder"),
                None,
                KEY_READ,
                &raw mut class,
            )
        };
        if opened.is_err() {
            return false;
        }
        // SAFETY: RegOpenKeyExW just opened this key for us; Owned closes it once.
        let class = unsafe { Owned::new(class) };
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_IDLIST | SEE_MASK_CLASSKEY | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            nShow: SW_SHOWNORMAL.0,
            lpIDList: self.0.as_ptr().cast_mut().cast(),
            hkeyClass: *class,
            ..Default::default()
        };
        // The window comes up in another process (File Explorer, Settings).
        crate::windows::process::allow_foreground();
        // SAFETY: the ID list (only read) and the key stay valid for the call.
        unsafe { ShellExecuteExW(&raw mut info) }.is_ok()
    }
}

/// A File Explorer window something is opened in: what goes back to File Explorer is shown in that
/// one, as without Arke, rather than in one more for each folder gone into (#3004).
#[derive(Clone, Copy, Debug)]
pub struct Window(isize);

impl Window {
    /// The window in front, when it is one of File Explorer's. What tells the folder verb where it
    /// was called from can't be asked: Windows refuses that during the call, and File Explorer
    /// takes it back right after.
    pub fn in_front() -> Option<Self> {
        // SAFETY: plain call; the handle is only compared and asked about.
        let front = unsafe { GetForegroundWindow() };
        (class_name(front) == EXPLORER_CLASS).then_some(Self(front.0 as isize))
    }

    /// Goes to `id` in the window, in the tab in front, or in a new window if that is what File
    /// Explorer is set to do. An error when it can't.
    pub fn browse(self, id: &ItemId) -> windows::core::Result<()> {
        let id = id.clone();
        // The windows are asked for their handles, which COM allows no other kind of thread.
        on_com_thread(move || {
            let browser = self.browser()?;
            crate::windows::process::allow_foreground();
            // SAFETY: a live object; the ID list, an absolute one, stays valid for the call.
            unsafe { browser.BrowseObject(id.list(), SBSP_DEFBROWSER) }
        })
        .unwrap_or_else(|| Err(E_FAIL.into()))
    }

    /// What shows folders in the window: of the tab in front, where it has tabs.
    fn browser(&self) -> windows::core::Result<IShellBrowser> {
        let frame = HWND(self.0 as *mut _);
        // Windows 11: each tab is a window of its own in the frame, the one in front first.
        // SAFETY: takes any window handle, also one that is gone by now; the name is static.
        let tab = unsafe { FindWindowExW(Some(frame), None, w!("ShellTabWindowClass"), None) };
        // SAFETY: standard COM activation of the shell's window list in the user's own session.
        let windows: IShellWindows =
            unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER) }?;
        for (hwnd, app) in explorer_windows(&windows) {
            if hwnd != self.0 {
                continue;
            }
            let services: IServiceProvider = app.cast()?;
            // SAFETY: a live object; the service is one that is known by this id.
            let browser: IShellBrowser = unsafe { services.QueryService(&SID_STopLevelBrowser) }?;
            let Ok(tab) = tab else {
                return Ok(browser);
            };
            // SAFETY: a live object.
            if unsafe { browser.GetWindow() }? == tab {
                return Ok(browser);
            }
        }
        Err(Error::new(E_FAIL, "not in the list of windows"))
    }
}

/// Opens the place `name` names (`shell:::{CLSID}...`, `::{CLSID}...`) like [`ItemId::open`].
/// `false` when the shell can't read the name or open the place.
pub fn open_named(name: &str) -> bool {
    let name = name.to_owned();
    on_com_thread(move || {
        ItemId::parse(&name)
            .or_else(|| ItemId::listed(&name))
            .is_some_and(|id| id.run())
    })
    .unwrap_or(false)
}

/// Runs `f` on a thread of its own with COM set up as the shell wants it, and waits for it. `None`
/// when there was no thread, or it panicked.
fn on_com_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    std::thread::Builder::new()
        .name("to-explorer".into())
        .spawn(move || {
            // SAFETY: first COM call on this thread; paired with CoUninitialize when it succeeds.
            let com =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            let done = f();
            if com.is_ok() {
                // SAFETY: pairs with the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            done
        })
        .ok()?
        .join()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An item keeps its ID, and a name the shell can't read has none. Opens nothing.
    #[test]
    fn places_are_read_by_name() {
        let (panel, same) = on_com_thread(|| {
            (
                ItemId::parse("shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}"),
                ItemId::parse("::{26EE0668-A00A-44D7-9371-BEB064C98683}"),
            )
        })
        .unwrap();
        assert!(panel.is_some_and(|id| id.0.len() > 2) && same.is_some());
        // Date and Time, found in the list of All Control Panel Items.
        let clock = on_com_thread(|| {
            ItemId::listed(
                r"shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}\0\::{E2E7934B-DCE5-43C4-9576-7FE4F75E7480}",
            )
        });
        assert!(clock.flatten().is_some());
        assert!(!open_named(
            r"::{26EE0668-A00A-44D7-9371-BEB064C98683}\0\arke-test-nowhere"
        ));
    }
}
