// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Opening a file "from a folder view", so the program that opens it can step through the folder.
//!
//! File Explorer opens a file through its view's context menu with the view as the site. When the
//! file's handler is an app activated with a neighboring files query (Photos, Media Player), the
//! activation asks that site for the folder view (`SID_SFolderView`, `IFolderView2`) and builds the
//! query from the view's folder (`IPersistIDList`), sort columns, grouping and visible columns
//! (`IColumnManager`). Photos' previous and next arrows walk that query. A plain `ShellExecuteEx`
//! has no site and so no query: opened from Arke, Photos showed one picture and nothing else.
//!
//! [`site`] builds a stand-in view of the file's folder in Arke's sort order, handed to
//! `ShellExecuteEx` with `SEE_MASK_FLAG_HINST_IS_SITE`. What the activation reads is real; the
//! rest answers like a view whose only item, selected and focused, is the opened file.
//!
//! "Open with" › an app does the same ([`open_as_class`], #2172): File Explorer's submenu hands
//! the app its view as well, so Photos opened from it steps through the folder too.
//!
//! A folder's empty-space menu gets a site too ([`background_site`]): a view standing for the
//! folder. Windows' Sharing extension asks it for the selection when "Give access to" is filled,
//! and leaves the submenu empty without an answer.
//!
//! Windows' own commands on the items' menu ("Delete permanently", which people add to it
//! themselves) act on what is selected in the view, and say "Not implemented" without one: they
//! get a view whose selection is the menu's items just before they run ([`show_selection`],
//! #3000).

use std::ffi::c_void;
use std::path::Path;

use arke_core::{SortColumn, SortKey, wide};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER, HINSTANCE, HWND, LPARAM, POINT,
    PROPERTYKEY, RECT, S_FALSE,
};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_DateCreated, PKEY_DateModified, PKEY_FileAttributes, PKEY_ItemNameDisplay,
    PKEY_ItemTypeText, PKEY_Size,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoTaskMemFree, IPersist_Impl, IServiceProvider, IServiceProvider_Impl,
};
use windows::Win32::System::Ole::{IObjectWithSite, IOleWindow_Impl};
use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegOpenKeyExW};
use windows::Win32::UI::Controls::LPFNSVADDPROPSHEETPAGE;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    _SVGIO, BHID_SFObject, BHID_SFUIObject, CM_COLUMNINFO, CM_ENUM_FLAGS, FOLDERSETTINGS,
    FOLDERVIEWMODE, FVM_DETAILS, FVTEXTTYPE, IColumnManager, IColumnManager_Impl, IFolderView,
    IFolderView_Impl, IFolderView2, IFolderView2_Impl, ILClone, ILFindLastID, ILIsEqual,
    IPersistIDList, IPersistIDList_Impl, IShellBrowser, IShellItem, IShellItemArray, IShellView,
    IShellView_Impl, SEE_MASK_CLASSKEY, SEE_MASK_CLASSNAME, SEE_MASK_FLAG_HINST_IS_SITE,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHCreateItemFromIDList,
    SHCreateShellItemArrayFromShellItem, SHELLEXECUTEINFOW, SHParseDisplayName, SORT_ASCENDING,
    SORT_DESCENDING, SORTCOLUMN, SVGIO_BACKGROUND, SVGIO_SELECTION, SVGIO_TYPE_MASK, SVSI_FOCUSED,
    SVSI_SELECT, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{MSG, SW_SHOWNORMAL};
use windows::core::{
    BOOL, GUID, HRESULT, IUnknown, Interface, Owned, PCSTR, PCWSTR, Ref, implement,
};

/// The shell property a column sorts by, as the neighboring files query understands it.
/// `Extension` and `Type` both use the type text (Explorer's Type column): the query rejects
/// `System.FileExtension`, and Photos then gets no neighbors at all.
const fn property(column: SortColumn) -> PROPERTYKEY {
    match column {
        SortColumn::Name => PKEY_ItemNameDisplay,
        SortColumn::Modified => PKEY_DateModified,
        SortColumn::Created => PKEY_DateCreated,
        SortColumn::Type | SortColumn::Extension => PKEY_ItemTypeText,
        SortColumn::Attributes => PKEY_FileAttributes,
        // Windows' neighbors query has nothing read from the files (`SortColumn::is_read`): by
        // size is the nearest order.
        _ => PKEY_Size,
    }
}

fn same_key(a: &PROPERTYKEY, b: &PROPERTYKEY) -> bool {
    a.fmtid == b.fmtid && a.pid == b.pid
}

/// A sort's `keys` (`SortSpec::keys`) as the view's sort columns: in order, each property once,
/// ending with the name (Arke breaks ties by name).
pub(crate) fn sort_columns(keys: impl IntoIterator<Item = SortKey>) -> Vec<SORTCOLUMN> {
    let mut out: Vec<SORTCOLUMN> = Vec::new();
    let keys = keys
        .into_iter()
        .map(|k| (property(k.column), k.ascending))
        .chain(std::iter::once((PKEY_ItemNameDisplay, true)));
    for (propkey, ascending) in keys {
        if out.iter().any(|c| same_key(&c.propkey, &propkey)) {
            continue;
        }
        out.push(SORTCOLUMN {
            propkey,
            direction: if ascending {
                SORT_ASCENDING
            } else {
                SORT_DESCENDING
            },
        });
    }
    out
}

/// An absolute item id list, freed on drop.
struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn parse(path: &Path) -> windows::core::Result<Self> {
        let name = arke_core::wide(path.as_os_str());
        let mut raw = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; raw receives a list owned by the returned Pidl.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut raw, 0, None) }?;
        Ok(Self(raw))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: allocated by the shell with the COM task allocator.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

/// The site for opening `file` from a view sorted by `keys` (`SortSpec::keys`): answers
/// `SID_SFolderView` with a stand-in view of the file's folder. `None` when the file or its folder
/// can't be parsed.
pub fn site(file: &Path, keys: impl IntoIterator<Item = SortKey>) -> Option<IServiceProvider> {
    let folder = Pidl::parse(file.parent()?).ok()?;
    let file = Pidl::parse(file).ok()?;
    let sort = sort_columns(keys);
    let mut columns: Vec<PROPERTYKEY> = vec![PKEY_ItemNameDisplay];
    for c in &sort {
        if !columns.iter().any(|k| same_key(k, &c.propkey)) {
            columns.push(c.propkey);
        }
    }
    let view: IFolderView2 = com::View {
        folder,
        file,
        sort,
        columns,
    }
    .into();
    Some(com::Site { view: view.into() }.into())
}

/// Whether a file whose default handler has ProgID `progid` is opened with a site
/// ([`site`]). Packaged apps (ProgIDs starting "AppX", as Windows registers them for a package's
/// file types: Photos, Media Player) read it for their neighboring files query (#200). Classic
/// handlers get none: handed a folder view, Windows Photo Viewer stays on "Loading..." for good
/// (#412). No handler, no site.
pub fn handler_wants_site(progid: Option<&str>) -> bool {
    progid
        .and_then(|p| p.get(..4))
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("AppX"))
}

/// What says how a file is opened, in place of the file's own type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Class {
    /// A file type's class (ProgID).
    Type(String),
    /// What Windows keeps for a program itself, by its file name (`HKCR\Applications`). Given by
    /// its key: by name it would be taken for a file of type `.exe`.
    Program(String),
}

/// Opens `file` with the `verb` (`None`: the default one) of `class`, not with the type's default
/// program, handing over `site` ([`site`]) when there is one. No message box on a failure. The
/// class must have a program of its own for the verb: for one that has none, the shell runs a
/// script itself (`open_with.rs`). A background thread with COM initialized (STA).
pub(crate) fn open_as_class(
    file: &Path,
    class: &Class,
    verb: Option<&str>,
    site: Option<&IServiceProvider>,
) -> windows::core::Result<()> {
    let (class, key) = match class {
        Class::Type(name) => (Some(wide(name)), None),
        Class::Program(name) => {
            let path = wide(format!(r"Applications\{name}"));
            let mut key = HKEY::default();
            // SAFETY: path is NUL-terminated; key receives a key owned by the Owned below.
            unsafe {
                RegOpenKeyExW(
                    HKEY_CLASSES_ROOT,
                    PCWSTR(path.as_ptr()),
                    None,
                    KEY_READ,
                    &raw mut key,
                )
            }
            .ok()?;
            // SAFETY: just opened, and closed only by this.
            (None, Some(unsafe { Owned::new(key) }))
        }
    };
    // Past `MAX_PATH`, by a form short enough (#645).
    let shown = crate::windows::long_path::shell_form(file);
    let name = wide(shown.as_os_str());
    let dir = shown.parent().map(|p| wide(p.as_os_str()));
    let verb = verb.map(wide);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or_default(),
        // NOASYNC: return only once the app has been handed the file, while the site still lives.
        // CLASSNAME, CLASSKEY: that app's class, not the type's default program.
        fMask: SEE_MASK_NOASYNC
            | SEE_MASK_FLAG_NO_UI
            | class.as_ref().map_or(0, |_| SEE_MASK_CLASSNAME)
            | key.as_ref().map_or(0, |_| SEE_MASK_CLASSKEY)
            | site.map_or(0, |_| SEE_MASK_FLAG_HINST_IS_SITE),
        lpVerb: verb.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpClass: class
            .as_ref()
            .map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
        hkeyClass: key.as_ref().map_or_else(HKEY::default, |k| **k),
        lpFile: PCWSTR(name.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        hInstApp: site.map_or_else(HINSTANCE::default, |s| HINSTANCE(s.as_raw())),
        ..Default::default()
    };
    // SAFETY: the strings, the key and the site outlive the call; the shell only borrows them.
    unsafe { ShellExecuteExW(&raw mut info) }
}

/// The site for `folder`'s empty-space context menu: answers `SID_SFolderView` with a view that
/// stands for the folder (File Explorer's view is that menu's site).
pub(crate) fn background_site(folder: &Path) -> Option<IServiceProvider> {
    let view: IFolderView = com::BackgroundView {
        folder: Pidl::parse(folder).ok()?,
    }
    .into();
    Some(com::Site { view: view.into() }.into())
}

/// Whether `verb` is a command of Windows' own (`Windows.PermanentDelete`, `Windows.CopyToMenu`,
/// ...: the names its command store gives them), which acts on a view's selection.
pub(crate) fn acts_on_selection(verb: &str) -> bool {
    verb.get(..8)
        .is_some_and(|start| start.eq_ignore_ascii_case("Windows."))
}

/// Gives `to` (a menu, or a command run on its own) a view whose selection is `items`, in the
/// window `owner`, as File Explorer's view is the site of its menus. One that has a site keeps it
/// (an empty-space menu's, [`background_site`]).
pub(crate) fn show_selection(to: &impl Interface, items: IShellItemArray, owner: HWND) {
    let Ok(to) = to.cast::<IObjectWithSite>() else {
        return;
    };
    // SAFETY: plain COM call on the thread that made it.
    if unsafe { to.GetSite::<IUnknown>() }.is_ok() {
        return;
    }
    let view: IShellView = com::Selection { items, owner }.into();
    let site: IServiceProvider = com::Site { view: view.into() }.into();
    // SAFETY: as above; it keeps its own reference.
    if let Err(err) = unsafe { to.SetSite(&site) } {
        log::debug!("a Windows command gets no view: {err}");
    }
}

#[expect(
    clippy::inline_always,
    clippy::ref_as_ptr,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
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

    type Res<T> = windows::core::Result<T>;

    /// What a caller of `ShellExecuteEx` is asked for: only the folder view.
    #[implement(IServiceProvider)]
    pub(super) struct Site {
        pub(super) view: IUnknown,
    }

    impl IServiceProvider_Impl for Site_Impl {
        fn QueryService(
            &self,
            service: *const GUID,
            riid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> Res<()> {
            if service.is_null() || riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            // Logged: whether the program opened asked for the view, and for what, is what a
            // report of its previous and next not following Arke's order needs (#2172).
            // SAFETY: checked non-null above.
            let asked = unsafe { *service };
            // SAFETY: as above.
            let as_what = unsafe { *riid };
            log::debug!("view site asked for {asked:?} as {as_what:?}");
            // SID_SFolderView is IID_IFolderView.
            if asked != IFolderView::IID {
                return Err(E_NOINTERFACE.into());
            }
            // SAFETY: riid and ppv are valid; QueryInterface fills ppv on success.
            unsafe { self.view.query(riid, ppv) }.ok()
        }
    }

    /// A view in the window `owner` whose selection is `items`; nothing else of it is there.
    #[implement(IShellView)]
    pub(super) struct Selection {
        pub(super) items: IShellItemArray,
        pub(super) owner: HWND,
    }

    impl IOleWindow_Impl for Selection_Impl {
        fn GetWindow(&self) -> Res<HWND> {
            Ok(self.owner)
        }
        fn ContextSensitiveHelp(&self, _: BOOL) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
    }

    impl IShellView_Impl for Selection_Impl {
        fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
            S_FALSE
        }
        fn EnableModeless(&self, _: BOOL) -> Res<()> {
            Ok(())
        }
        fn UIActivate(&self, _: u32) -> Res<()> {
            Ok(())
        }
        /// Arke's list follows the folder by itself.
        fn Refresh(&self) -> Res<()> {
            Ok(())
        }
        fn CreateViewWindow(
            &self,
            _: Ref<IShellView>,
            _: *const FOLDERSETTINGS,
            _: Ref<IShellBrowser>,
            _: *const RECT,
        ) -> Res<HWND> {
            Err(E_NOTIMPL.into())
        }
        fn DestroyViewWindow(&self) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetCurrentInfo(&self) -> Res<FOLDERSETTINGS> {
            Err(E_NOTIMPL.into())
        }
        fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SaveViewState(&self) -> Res<()> {
            Ok(())
        }
        fn SelectItem(&self, _: *const ITEMIDLIST, _: u32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        /// The selection as `riid`: the items themselves, or what they bind to together
        /// (`IContextMenu`, `IDataObject`, ...).
        fn GetItemObject(
            &self,
            flags: &_SVGIO,
            riid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> Res<()> {
            if riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            if flags.0 & SVGIO_TYPE_MASK.0 != SVGIO_SELECTION.0 {
                return Err(E_NOTIMPL.into());
            }
            // SAFETY: riid and ppv are valid.
            if unsafe { self.items.query(riid, ppv) }.is_ok() {
                return Ok(());
            }
            // SAFETY: as above; BindToHandler fills ppv on success.
            unsafe {
                (Interface::vtable(&self.items).BindToHandler)(
                    self.items.as_raw(),
                    std::ptr::null_mut(),
                    &BHID_SFUIObject,
                    riid,
                    ppv,
                )
            }
            .ok()
        }
    }

    /// A view of `folder` for its empty-space menu, standing for the folder itself.
    #[implement(IFolderView)]
    pub(super) struct BackgroundView {
        pub(super) folder: Pidl,
    }

    impl BackgroundView_Impl {
        /// The folder as `riid`: the item itself, or what it binds to as an item of its parent
        /// (`ui`: `IDataObject`, ...) or as a folder (`IShellFolder`).
        fn folder_as(&self, riid: *const GUID, ppv: *mut *mut c_void, ui: bool) -> Res<()> {
            if riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            // SAFETY: the list is valid for the object's lifetime.
            let folder: IShellItem = unsafe { SHCreateItemFromIDList(self.folder.0) }?;
            // SAFETY: riid and ppv are valid.
            if unsafe { folder.query(riid, ppv) }.is_ok() {
                return Ok(());
            }
            // SAFETY: riid is non-null.
            if unsafe { *riid } == IShellItemArray::IID {
                // SAFETY: plain shell call on a valid item.
                let array: IShellItemArray =
                    unsafe { SHCreateShellItemArrayFromShellItem(&folder) }?;
                // SAFETY: riid and ppv are valid.
                return unsafe { array.query(riid, ppv) }.ok();
            }
            let bind = if ui { &BHID_SFUIObject } else { &BHID_SFObject };
            // SAFETY: as above; BindToHandler fills ppv on success.
            unsafe {
                (Interface::vtable(&folder).BindToHandler)(
                    folder.as_raw(),
                    std::ptr::null_mut(),
                    bind,
                    riid,
                    ppv,
                )
            }
            .ok()
        }
    }

    impl IFolderView_Impl for BackgroundView_Impl {
        fn GetCurrentViewMode(&self) -> Res<u32> {
            Ok(FVM_DETAILS.0 as u32)
        }
        fn SetCurrentViewMode(&self, _: u32) -> Res<()> {
            Ok(())
        }
        fn GetFolder(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Res<()> {
            self.folder_as(riid, ppv, false)
        }
        fn Item(&self, _: i32) -> Res<*mut ITEMIDLIST> {
            Err(E_INVALIDARG.into())
        }
        /// The "selection" is the folder itself (see `Items`), one item; nothing else is listed.
        fn ItemCount(&self, flags: &_SVGIO) -> Res<i32> {
            Ok(i32::from(flags.0 & SVGIO_TYPE_MASK.0 == SVGIO_SELECTION.0))
        }
        /// What the empty-space menu is for, the background or the "selection", is the folder
        /// itself. Sharing asks for the selection and fills "Give access to" for the folder, the
        /// same items as on the folder's own menu; with an empty selection it leaves it empty
        /// (checked by hand with `give_access_to_lists_its_items`). The folder's items aren't
        /// listed.
        fn Items(&self, flags: &_SVGIO, riid: *const GUID, ppv: *mut *mut c_void) -> Res<()> {
            let kind = flags.0 & SVGIO_TYPE_MASK.0;
            if kind == SVGIO_BACKGROUND.0 || kind == SVGIO_SELECTION.0 {
                return self.folder_as(riid, ppv, true);
            }
            if !ppv.is_null() {
                // SAFETY: ppv is a valid out pointer supplied by the caller.
                unsafe { *ppv = std::ptr::null_mut() };
            }
            Err(E_FAIL.into())
        }
        fn GetSelectionMarkedItem(&self) -> Res<i32> {
            Err(E_FAIL.into())
        }
        fn GetFocusedItem(&self) -> Res<i32> {
            Err(E_FAIL.into())
        }
        fn GetItemPosition(&self, _: *const ITEMIDLIST) -> Res<POINT> {
            Err(E_NOTIMPL.into())
        }
        fn GetSpacing(&self, _: *mut POINT) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetDefaultSpacing(&self) -> Res<POINT> {
            Err(E_NOTIMPL.into())
        }
        fn GetAutoArrange(&self) -> Res<()> {
            Err(S_FALSE.into())
        }
        fn SelectItem(&self, _: i32, _: u32) -> Res<()> {
            Ok(())
        }
        fn SelectAndPositionItems(
            &self,
            _: u32,
            _: *const *const ITEMIDLIST,
            _: *const POINT,
            _: u32,
        ) -> Res<()> {
            Ok(())
        }
    }

    /// A view of `folder` sorted by `sort`, whose only item, selected and focused, is `file`.
    #[implement(IFolderView2, IPersistIDList, IColumnManager)]
    pub(super) struct View {
        pub(super) folder: Pidl,
        pub(super) file: Pidl,
        pub(super) sort: Vec<SORTCOLUMN>,
        pub(super) columns: Vec<PROPERTYKEY>,
    }

    impl View_Impl {
        fn file_item(&self) -> Res<IShellItem> {
            // SAFETY: the list is valid for the object's lifetime.
            unsafe { SHCreateItemFromIDList(self.file.0) }
        }

        /// The file as `riid`: the item itself, or what it binds to (`IDataObject`, ...).
        fn file_as(&self, riid: *const GUID, ppv: *mut *mut c_void, ui: bool) -> Res<()> {
            if riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            let item = self.file_item()?;
            // SAFETY: riid and ppv are valid.
            if unsafe { item.query(riid, ppv) }.is_ok() {
                return Ok(());
            }
            if !ui {
                return Err(E_NOINTERFACE.into());
            }
            // SAFETY: as above; BindToHandler fills ppv on success.
            unsafe {
                (Interface::vtable(&item).BindToHandler)(
                    item.as_raw(),
                    std::ptr::null_mut(),
                    &BHID_SFUIObject,
                    riid,
                    ppv,
                )
            }
            .ok()
        }
    }

    impl IFolderView_Impl for View_Impl {
        fn GetCurrentViewMode(&self) -> Res<u32> {
            Ok(FVM_DETAILS.0 as u32)
        }
        fn SetCurrentViewMode(&self, _: u32) -> Res<()> {
            Ok(())
        }
        fn GetFolder(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Res<()> {
            if riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            // SAFETY: the list is valid for the object's lifetime.
            let folder: IShellItem = unsafe { SHCreateItemFromIDList(self.folder.0) }?;
            // SAFETY: riid and ppv are valid.
            if unsafe { folder.query(riid, ppv) }.is_ok() {
                return Ok(());
            }
            // IShellFolder and friends.
            // SAFETY: as above; BindToHandler fills ppv on success.
            unsafe {
                (Interface::vtable(&folder).BindToHandler)(
                    folder.as_raw(),
                    std::ptr::null_mut(),
                    &BHID_SFObject,
                    riid,
                    ppv,
                )
            }
            .ok()
        }
        fn Item(&self, index: i32) -> Res<*mut ITEMIDLIST> {
            if index != 0 {
                return Err(E_INVALIDARG.into());
            }
            // SAFETY: the file's list is valid for the object's lifetime; this only reads it.
            let last = unsafe { ILFindLastID(self.file.0) };
            // SAFETY: last points into that list; the caller frees the copy.
            let child = unsafe { ILClone(last) };
            if child.is_null() {
                return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
            }
            Ok(child)
        }
        fn ItemCount(&self, _: &_SVGIO) -> Res<i32> {
            Ok(1)
        }
        /// The selection and the whole view are the same single file.
        fn Items(&self, _: &_SVGIO, riid: *const GUID, ppv: *mut *mut c_void) -> Res<()> {
            if riid.is_null() || ppv.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: ppv is a valid out pointer supplied by the caller.
            unsafe { *ppv = std::ptr::null_mut() };
            // SAFETY: riid is non-null.
            if unsafe { *riid } == IShellItemArray::IID {
                let array: IShellItemArray =
                    // SAFETY: plain shell call on a valid item.
                    unsafe { SHCreateShellItemArrayFromShellItem(&self.file_item()?) }?;
                // SAFETY: riid and ppv are valid.
                return unsafe { array.query(riid, ppv) }.ok();
            }
            self.file_as(riid, ppv, true)
        }
        fn GetSelectionMarkedItem(&self) -> Res<i32> {
            Ok(0)
        }
        fn GetFocusedItem(&self) -> Res<i32> {
            Ok(0)
        }
        fn GetItemPosition(&self, _: *const ITEMIDLIST) -> Res<POINT> {
            Err(E_NOTIMPL.into())
        }
        fn GetSpacing(&self, _: *mut POINT) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetDefaultSpacing(&self) -> Res<POINT> {
            Err(E_NOTIMPL.into())
        }
        fn GetAutoArrange(&self) -> Res<()> {
            Err(S_FALSE.into())
        }
        fn SelectItem(&self, _: i32, _: u32) -> Res<()> {
            Ok(())
        }
        fn SelectAndPositionItems(
            &self,
            _: u32,
            _: *const *const ITEMIDLIST,
            _: *const POINT,
            _: u32,
        ) -> Res<()> {
            Ok(())
        }
    }

    impl IFolderView2_Impl for View_Impl {
        fn SetGroupBy(&self, _: *const PROPERTYKEY, _: BOOL) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetGroupBy(&self, key: *mut PROPERTYKEY, ascending: *mut BOOL) -> Res<()> {
            // Not grouped: S_FALSE with an empty key, as Explorer answers.
            if !key.is_null() {
                // SAFETY: the caller's out pointer, given, is valid.
                unsafe { *key = PROPERTYKEY::default() };
            }
            if !ascending.is_null() {
                // SAFETY: as above.
                unsafe { *ascending = true.into() };
            }
            Err(S_FALSE.into())
        }
        fn SetViewProperty(
            &self,
            _: *const ITEMIDLIST,
            _: *const PROPERTYKEY,
            _: *const PROPVARIANT,
        ) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetViewProperty(&self, _: *const ITEMIDLIST, _: *const PROPERTYKEY) -> Res<PROPVARIANT> {
            Err(E_NOTIMPL.into())
        }
        fn SetTileViewProperties(&self, _: *const ITEMIDLIST, _: &PCWSTR) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SetExtendedTileViewProperties(&self, _: *const ITEMIDLIST, _: &PCWSTR) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SetText(&self, _: FVTEXTTYPE, _: &PCWSTR) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SetCurrentFolderFlags(&self, _: u32, _: u32) -> Res<()> {
            Ok(())
        }
        fn GetCurrentFolderFlags(&self) -> Res<u32> {
            Ok(0)
        }
        fn GetSortColumnCount(&self) -> Res<i32> {
            Ok(self.sort.len() as i32)
        }
        fn SetSortColumns(&self, _: *const SORTCOLUMN, _: i32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetSortColumns(&self, out: *mut SORTCOLUMN, count: i32) -> Res<()> {
            if out.is_null() {
                return Err(E_POINTER.into());
            }
            let n = usize::try_from(count).unwrap_or(0).min(self.sort.len());
            // SAFETY: the caller's array holds `count` columns; at most that many are written.
            unsafe { std::ptr::copy_nonoverlapping(self.sort.as_ptr(), out, n) };
            Ok(())
        }
        fn GetItem(&self, index: i32, riid: *const GUID, ppv: *mut *mut c_void) -> Res<()> {
            if index != 0 {
                return Err(E_INVALIDARG.into());
            }
            self.file_as(riid, ppv, false)
        }
        fn GetVisibleItem(&self, _: i32, _: BOOL) -> Res<i32> {
            Err(S_FALSE.into())
        }
        fn GetSelectedItem(&self, start: i32) -> Res<i32> {
            if start <= 0 {
                Ok(0)
            } else {
                Err(S_FALSE.into())
            }
        }
        fn GetSelection(&self, _: BOOL) -> Res<IShellItemArray> {
            // SAFETY: plain shell call on a valid item.
            unsafe { SHCreateShellItemArrayFromShellItem(&self.file_item()?) }
        }
        fn GetSelectionState(&self, pidl: *const ITEMIDLIST) -> Res<u32> {
            let selected = !pidl.is_null() && {
                // SAFETY: the file's list is valid for the object's lifetime; this only reads it.
                let last = unsafe { ILFindLastID(self.file.0) };
                // SAFETY: last points into that list and pidl is the caller's; both only read.
                unsafe { ILIsEqual(last, pidl) }.as_bool()
            };
            Ok(if selected {
                (SVSI_SELECT.0 | SVSI_FOCUSED.0) as u32
            } else {
                0
            })
        }
        fn InvokeVerbOnSelection(&self, _: &PCSTR) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn SetViewModeAndIconSize(&self, _: FOLDERVIEWMODE, _: i32) -> Res<()> {
            Ok(())
        }
        fn GetViewModeAndIconSize(&self, mode: *mut FOLDERVIEWMODE, size: *mut i32) -> Res<()> {
            if !mode.is_null() {
                // SAFETY: the caller's out pointer, given, is valid.
                unsafe { *mode = FVM_DETAILS };
            }
            if !size.is_null() {
                // SAFETY: as above.
                unsafe { *size = 16 };
            }
            Ok(())
        }
        fn SetGroupSubsetCount(&self, _: u32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetGroupSubsetCount(&self) -> Res<u32> {
            Err(E_NOTIMPL.into())
        }
        fn SetRedraw(&self, _: BOOL) -> Res<()> {
            Ok(())
        }
        fn IsMoveInSameFolder(&self) -> Res<()> {
            Err(S_FALSE.into())
        }
        fn DoRename(&self) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
    }

    impl IPersist_Impl for View_Impl {
        fn GetClassID(&self) -> Res<GUID> {
            Err(E_NOTIMPL.into())
        }
    }

    impl IPersistIDList_Impl for View_Impl {
        fn SetIDList(&self, _: *const ITEMIDLIST) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetIDList(&self) -> Res<*mut ITEMIDLIST> {
            // SAFETY: the folder's list is valid; the caller frees the copy.
            let copy = unsafe { ILClone(self.folder.0) };
            if copy.is_null() {
                return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
            }
            Ok(copy)
        }
    }

    impl IColumnManager_Impl for View_Impl {
        fn SetColumnInfo(&self, _: *const PROPERTYKEY, _: *const CM_COLUMNINFO) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetColumnInfo(&self, _: *const PROPERTYKEY, _: *mut CM_COLUMNINFO) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetColumnCount(&self, _: CM_ENUM_FLAGS) -> Res<u32> {
            Ok(self.columns.len() as u32)
        }
        fn GetColumns(&self, _: CM_ENUM_FLAGS, out: *mut PROPERTYKEY, count: u32) -> Res<()> {
            if out.is_null() {
                return Err(E_POINTER.into());
            }
            let n = (count as usize).min(self.columns.len());
            // SAFETY: the caller's array holds `count` keys; at most that many are written.
            unsafe { std::ptr::copy_nonoverlapping(self.columns.as_ptr(), out, n) };
            Ok(())
        }
        fn SetColumns(&self, _: *const PROPERTYKEY, _: u32) -> Res<()> {
            Err(E_NOTIMPL.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::SortSpec;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{GPFIDL_DEFAULT, SHGetPathFromIDListEx};

    fn key(c: &SORTCOLUMN) -> (u32, i32) {
        assert_eq!(
            c.propkey.fmtid, PKEY_ItemNameDisplay.fmtid,
            "all used keys share this set"
        );
        (c.propkey.pid, c.direction.0)
    }

    #[test]
    fn sort_columns_follow_the_spec_and_end_with_the_name() {
        let by_date = SortSpec::by(SortColumn::Modified, false, false);
        assert_eq!(
            sort_columns(by_date.keys())
                .iter()
                .map(key)
                .collect::<Vec<_>>(),
            [(PKEY_DateModified.pid, -1), (PKEY_ItemNameDisplay.pid, 1)]
        );
        // A name sort keeps its own direction and doesn't repeat the name.
        let by_name = SortSpec::by(SortColumn::Name, false, false);
        assert_eq!(
            sort_columns(by_name.keys())
                .iter()
                .map(key)
                .collect::<Vec<_>>(),
            [(PKEY_ItemNameDisplay.pid, -1)]
        );
    }

    #[test]
    fn sort_columns_keep_secondary_keys_once() {
        let mut spec = SortSpec::by(SortColumn::Type, true, false);
        spec.then[0] = Some(SortKey {
            column: SortColumn::Extension,
            ascending: false,
        });
        spec.then[1] = Some(SortKey {
            column: SortColumn::Size,
            ascending: false,
        });
        // Type and Extension share the type text, so the second is dropped.
        assert_eq!(
            sort_columns(spec.keys())
                .iter()
                .map(key)
                .collect::<Vec<_>>(),
            [
                (PKEY_ItemTypeText.pid, 1),
                (PKEY_Size.pid, -1),
                (PKEY_ItemNameDisplay.pid, 1)
            ]
        );
    }

    #[test]
    fn only_packaged_handlers_get_a_site() {
        assert!(handler_wants_site(Some(
            "AppX43hnxtbyyps62jhe9sqpdzxn1790zetc"
        )));
        assert!(handler_wants_site(Some(
            "appx6eg8h5sxqq90pv53845wmnbewywdqq5h"
        )));
        for classic in [
            "PhotoViewer.FileAssoc.Tiff",
            "Word.Document.12",
            "pngfile",
            "App",
            "",
        ] {
            assert!(!handler_wants_site(Some(classic)), "{classic}");
        }
        assert!(!handler_wants_site(None));
    }

    #[test]
    fn every_column_has_a_property() {
        for column in [
            SortColumn::Name,
            SortColumn::Modified,
            SortColumn::Type,
            SortColumn::Size,
            SortColumn::Created,
            SortColumn::Extension,
            SortColumn::Attributes,
        ] {
            let p = property(column);
            assert_ne!(p.pid, 0, "{column:?}");
        }
    }

    /// The site answers what the activation reads: the view of the file's folder with Arke's sort.
    #[test]
    fn site_reports_the_folder_and_sort_of_the_view() {
        // SAFETY: COM for this test thread; paired below.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let file = dir.join("b.png");
        std::fs::write(&file, b"x").unwrap();
        {
            let spec = SortSpec::by(SortColumn::Size, true, false);
            let site = site(&file, spec.keys()).expect("site");
            // SAFETY: valid service id.
            let view: IFolderView2 = unsafe { site.QueryService(&IFolderView::IID) }.unwrap();
            // Other services are not offered.
            // SAFETY: as above.
            let refused = unsafe { site.QueryService::<IShellItem>(&IShellItem::IID) };
            assert!(refused.is_err());

            // SAFETY: plain call on a valid view.
            assert_eq!(unsafe { view.GetSortColumnCount() }.unwrap(), 2);
            let mut cols = [SORTCOLUMN::default(); 2];
            // SAFETY: valid view; cols outlives the call.
            unsafe { view.GetSortColumns(&mut cols) }.unwrap();
            assert_eq!(
                cols.iter().map(key).collect::<Vec<_>>(),
                [(PKEY_Size.pid, 1), (PKEY_ItemNameDisplay.pid, 1)]
            );
            // SAFETY: plain call on a valid view.
            assert_eq!(unsafe { view.GetSelectedItem(0) }.unwrap(), 0);

            let persist: IPersistIDList = view.cast().unwrap();
            // SAFETY: plain call on a valid object; the id list is freed below.
            let pidl = unsafe { persist.GetIDList() }.unwrap();
            let mut buf = [0u16; 1024];
            // SAFETY: pidl is the valid id list from above; buf outlives the call.
            let ok = unsafe { SHGetPathFromIDListEx(pidl, &mut buf, GPFIDL_DEFAULT) }.as_bool();
            // SAFETY: the id list was allocated with the COM task allocator, and is not used
            // after this.
            unsafe { CoTaskMemFree(Some(pidl.cast_const().cast())) };
            assert!(ok);
            let len = buf.iter().position(|&c| c == 0).unwrap();
            let got = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len]));
            assert_eq!(got.canonicalize().unwrap(), dir.canonicalize().unwrap());

            let columns: IColumnManager = view.cast().unwrap();
            // SAFETY: plain call on a valid object.
            let n = unsafe { columns.GetColumnCount(windows::Win32::UI::Shell::CM_ENUM_VISIBLE) }
                .unwrap();
            assert_eq!(n, 2, "name and size");

            // SAFETY: plain call on a valid view.
            let selection = unsafe { view.GetSelection(false) }.unwrap();
            // SAFETY: plain call on a valid array.
            assert_eq!(unsafe { selection.GetCount() }.unwrap(), 1);
            // SAFETY: plain call on a valid array.
            let item = unsafe { selection.GetItemAt(0) }.unwrap();
            // SAFETY: plain call on a valid item; the string is freed below.
            let name = unsafe { item.GetDisplayName(windows::Win32::UI::Shell::SIGDN_FILESYSPATH) }
                .unwrap();
            // SAFETY: a valid string from the shell.
            let path = unsafe { name.to_string() }.unwrap();
            // SAFETY: allocated by the shell with the COM task allocator, and not used after this.
            unsafe { CoTaskMemFree(Some(name.0.cast_const().cast())) };
            assert_eq!(
                std::path::Path::new(&path).canonicalize().unwrap(),
                file.canonicalize().unwrap()
            );
        }
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }

    /// Windows' own commands on the items' menu find the items selected in a view, with a menu for
    /// them (#3000); a menu that has a view keeps its own.
    #[test]
    fn a_menu_is_given_a_view_with_its_items_selected() {
        use windows::Win32::UI::Shell::{BHID_SFUIObject, IContextMenu, SVGIO_ALLVIEW};
        // SAFETY: COM for this test thread; paired below.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let tmp_dir = tempfile::tempdir().unwrap();
        let file = tmp_dir.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        {
            let pidl = Pidl::parse(&file).unwrap();
            // SAFETY: the list is valid for the call.
            let item: IShellItem = unsafe { SHCreateItemFromIDList(pidl.0) }.unwrap();
            // SAFETY: plain shell call on a valid item.
            let items: IShellItemArray =
                unsafe { SHCreateShellItemArrayFromShellItem(&item) }.unwrap();
            // SAFETY: plain call on a valid array.
            let menu: IContextMenu =
                unsafe { items.BindToHandler(None, &BHID_SFUIObject) }.unwrap();
            let site_of = || {
                let with_site: IObjectWithSite = menu.cast().unwrap();
                // SAFETY: plain call on a valid menu.
                unsafe { with_site.GetSite::<IServiceProvider>() }
            };
            assert!(site_of().is_err());

            show_selection(&menu, items.clone(), HWND::default());
            let site = site_of().unwrap();
            // SAFETY: valid service id.
            let view: IShellView = unsafe { site.QueryService(&IFolderView::IID) }.unwrap();
            // SAFETY: plain call on a valid view.
            let selected: IShellItemArray = unsafe { view.GetItemObject(SVGIO_SELECTION) }.unwrap();
            // SAFETY: plain call on a valid array.
            assert_eq!(unsafe { selected.GetCount() }.unwrap(), 1);
            // SAFETY: plain call on a valid view.
            assert!(unsafe { view.GetItemObject::<IContextMenu>(SVGIO_SELECTION) }.is_ok());
            // SAFETY: plain call on a valid view.
            assert!(unsafe { view.GetItemObject::<IShellItemArray>(SVGIO_ALLVIEW) }.is_err());

            show_selection(&menu, items, HWND::default());
            assert_eq!(site_of().unwrap(), site, "it has a view already");
        }
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        assert!(acts_on_selection("Windows.PermanentDelete"));
        assert!(acts_on_selection("windows.permanentdelete"));
        assert!(!acts_on_selection("WindowsTerminal"));
        assert!(!acts_on_selection("delete"));
    }

    /// The empty-space menu's view: its selection, its background and its folder are the folder,
    /// and the selection's count agrees with its items (it used to say none were selected while
    /// handing out the folder).
    #[test]
    fn background_view_stands_for_the_folder_with_a_consistent_selection() {
        use windows::Win32::System::Com::IDataObject;
        use windows::Win32::UI::Shell::{IShellFolder, SIGDN_FILESYSPATH, SVGIO_ALLVIEW};
        // SAFETY: COM for this test thread; paired below.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        {
            let site = background_site(&dir).expect("site");
            // SAFETY: valid service id.
            let view: IFolderView = unsafe { site.QueryService(&IFolderView::IID) }.unwrap();
            let path_of = |item: &IShellItem| {
                // SAFETY: plain call on a valid item; the string is freed below.
                let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.unwrap();
                // SAFETY: a valid string from the shell.
                let path = unsafe { name.to_string() }.unwrap();
                // SAFETY: allocated by the shell with the COM task allocator.
                unsafe { CoTaskMemFree(Some(name.0.cast_const().cast())) };
                std::path::PathBuf::from(path).canonicalize().unwrap()
            };
            let folder = dir.canonicalize().unwrap();
            // The count and the items agree: one, the folder.
            // SAFETY: plain call on a valid view.
            assert_eq!(unsafe { view.ItemCount(SVGIO_SELECTION) }.unwrap(), 1);
            // SAFETY: plain call on a valid view.
            let selection: IShellItemArray = unsafe { view.Items(SVGIO_SELECTION) }.unwrap();
            // SAFETY: plain call on a valid array.
            assert_eq!(unsafe { selection.GetCount() }.unwrap(), 1);
            // SAFETY: plain call on a valid array.
            assert_eq!(path_of(&unsafe { selection.GetItemAt(0) }.unwrap()), folder);
            // SAFETY: plain call on a valid view.
            let _: IDataObject = unsafe { view.Items(SVGIO_SELECTION) }.unwrap();
            // The folder's own items aren't listed.
            // SAFETY: plain call on a valid view.
            assert_eq!(unsafe { view.ItemCount(SVGIO_ALLVIEW) }.unwrap(), 0);
            // SAFETY: plain call on a valid view.
            assert!(unsafe { view.Items::<IShellItemArray>(SVGIO_ALLVIEW) }.is_err());
            // SAFETY: plain call on a valid view.
            let background: IShellItem = unsafe { view.Items(SVGIO_BACKGROUND) }.unwrap();
            assert_eq!(path_of(&background), folder);
            // SAFETY: plain call on a valid view.
            let array: IShellItemArray = unsafe { view.Items(SVGIO_BACKGROUND) }.unwrap();
            // SAFETY: plain call on a valid array.
            assert_eq!(unsafe { array.GetCount() }.unwrap(), 1);
            // SAFETY: plain call on a valid array.
            assert_eq!(path_of(&unsafe { array.GetItemAt(0) }.unwrap()), folder);
            // SAFETY: plain call on a valid view.
            let _: IDataObject = unsafe { view.Items(SVGIO_BACKGROUND) }.unwrap();
            // SAFETY: plain call on a valid view.
            let _: IShellFolder = unsafe { view.GetFolder() }.unwrap();
            // SAFETY: plain call on a valid view.
            assert!(unsafe { view.Item(0) }.is_err());
        }
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}
