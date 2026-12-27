// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A picture opened in Windows Photo Viewer from a folder view, so its previous and next go through
//! the folder in the view's order (#2172).
//!
//! Opened with one file, it goes through that file's folder by name. The stand-in view that gives
//! Photos the order (`viewsite.rs`) is of no use here: with any view of another program's it stays
//! on "Loading..." for good (#412), having asked it nothing. But it goes through several pictures
//! given at once in the order they come in, the first one shown first and the last one before it.
//! So it is given the folder's, in the view's order from the one opened on, by the drop target its
//! file types name, which is how the shell opens it too.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use arke_core::{Entry, Fs as _, RealFs, SortKey, SortSpec, wide};
use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IDataObject,
};
use windows::Win32::System::Ole::{DROPEFFECT_COPY, IDropTarget};
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_DROPTARGET, IEnumIDList, IShellFolder,
    SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHCreateDataObject, SHGDFIL_FINDDATA,
    SHGetDataFromIDListW, SHGetDesktopFolder, SHParseDisplayName,
};
use windows::core::{GUID, PCWSTR};

use crate::windows::assoc::associated;
use crate::windows::is_network_path;

/// What opens files dropped on it in Windows Photo Viewer.
static DROP_TARGET: GUID = GUID::from_u128(0xffe2_a43c_56b9_4bf5_9a79_cc6d_4285_608a);

/// The types Windows' own decoders read: the viewer says it can't show the others, a photo from a
/// camera or a drawing among them.
const SHOWN: [&str; 13] = [
    "bmp", "dib", "gif", "ico", "jfif", "jpe", "jpeg", "jpg", "jxr", "png", "tif", "tiff", "wdp",
];

/// An ID list the shell allocated, freed on drop.
struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

/// Opens `file` in Windows Photo Viewer among the pictures of its folder in the order of `keys`
/// (`SortSpec::keys`), when that is what the file type class `class` opens it with. `Ok(false)`,
/// with nothing opened, when it isn't, when there is no other picture, or on a share, where
/// listing the folder first could take long: it is to be opened as any file then. A background
/// thread with COM initialized (STA).
pub fn open_in_order(
    file: &Path,
    class: &str,
    keys: impl IntoIterator<Item = SortKey>,
) -> windows::core::Result<bool> {
    if !is_photo_viewer(class) || is_network_path(file) {
        return Ok(false);
    }
    let Some((folder, names)) = pictures(file, keys) else {
        return Ok(false);
    };
    let Some((folder, children)) = ids(&folder, &names)? else {
        return Ok(false);
    };
    let children: Vec<*const ITEMIDLIST> = children.iter().map(|id| id.0.cast_const()).collect();
    // SAFETY: the IDs are valid for the call; the data object keeps its own copies.
    let data: IDataObject = unsafe {
        SHCreateDataObject(
            Some(folder.0.cast_const()),
            Some(&children),
            None::<&IDataObject>,
        )
    }?;
    // SAFETY: plain COM call on this STA thread, for an object of Windows' own.
    let target: IDropTarget =
        unsafe { CoCreateInstance(&raw const DROP_TARGET, None, CLSCTX_INPROC_SERVER) }?;
    let at = POINTL::default();
    let mut effect = DROPEFFECT_COPY;
    // SAFETY: valid objects and out pointer, on the thread that made them.
    unsafe { target.DragEnter(&data, MK_LBUTTON, at, &raw mut effect) }?;
    effect = DROPEFFECT_COPY;
    // SAFETY: as above.
    unsafe { target.Drop(&data, MK_LBUTTON, at, &raw mut effect) }?;
    Ok(true)
}

/// Whether files of `class` open in Windows Photo Viewer.
fn is_photo_viewer(class: &str) -> bool {
    associated(
        class,
        ASSOCF_INIT_IGNOREUNKNOWN,
        ASSOCSTR_DROPTARGET,
        Some("open"),
    )
    .is_some_and(|id| {
        id.trim_matches(['{', '}'])
            .eq_ignore_ascii_case(&format!("{DROP_TARGET:?}"))
    })
}

/// The folder `file` is in, and the names of the pictures there in the order of `keys`, from
/// `file` on and around. `None` without others.
fn pictures(
    file: &Path,
    keys: impl IntoIterator<Item = SortKey>,
) -> Option<(PathBuf, Vec<String>)> {
    let folder = file.parent()?.to_path_buf();
    let opened = file.file_name()?.to_str()?;
    let listed = RealFs.read_dir(&folder).ok()?.filter_map(Result::ok);
    let names = in_order(listed.collect(), opened, keys)?;
    Some((folder, names))
}

/// The names of the pictures of `listed` in the order of `keys`, from `opened` on and around.
fn in_order(
    mut listed: Vec<Entry>,
    opened: &str,
    keys: impl IntoIterator<Item = SortKey>,
) -> Option<Vec<String>> {
    let extension = |name: &str| {
        let extension = Path::new(name).extension()?.to_str()?;
        Some(extension.to_ascii_lowercase())
    };
    let own = extension(opened);
    listed.retain(|entry| {
        let is_opened = entry.name.eq_ignore_ascii_case(opened);
        let extension = extension(&entry.name);
        let shown = extension == own
            || extension.is_some_and(|extension| SHOWN.contains(&extension.as_str()));
        is_opened || (shown && !entry.is_dir_like() && !entry.is_hidden())
    });
    spec_of(keys)?.sort(&mut listed);
    let first = listed
        .iter()
        .position(|entry| entry.name.eq_ignore_ascii_case(opened))?;
    listed.rotate_left(first);
    (listed.len() > 1).then(|| listed.iter().map(|entry| entry.name.to_string()).collect())
}

/// The sort by `keys`.
fn spec_of(keys: impl IntoIterator<Item = SortKey>) -> Option<SortSpec> {
    let mut keys = keys.into_iter();
    let first = keys.next()?;
    let mut spec = SortSpec::by(first.column, first.ascending, true);
    for (then, key) in spec.then.iter_mut().zip(keys) {
        *then = Some(key);
    }
    Some(spec)
}

/// The IDs of `folder` and of the items in it called `names`, in that order; those that are gone
/// are left out, but `None` when the first is. One listing, not a look at each: thousands of
/// pictures take a moment that way.
fn ids(folder: &Path, names: &[String]) -> windows::core::Result<Option<(Pidl, Vec<Pidl>)>> {
    let name = wide(folder.as_os_str());
    let mut raw = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated; raw receives a list owned by the Pidl below.
    unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut raw, 0, None) }?;
    let id = Pidl(raw);
    // SAFETY: plain COM call on this STA thread.
    let desktop = unsafe { SHGetDesktopFolder() }?;
    // SAFETY: as above; the folder's ID is valid.
    let shell: IShellFolder = unsafe { desktop.BindToObject(id.0, None) }?;
    let mut list: Option<IEnumIDList> = None;
    // The opened one may be hidden.
    let flags = (SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0).cast_unsigned();
    // SAFETY: as above; list is a valid out pointer.
    unsafe { shell.EnumObjects(HWND::default(), flags, &raw mut list) }.ok()?;
    let Some(list) = list else {
        return Ok(None);
    };
    let places: HashMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(place, name)| (name.as_str(), place))
        .collect();
    let mut found: Vec<Option<Pidl>> = names.iter().map(|_| None).collect();
    loop {
        let mut child = [std::ptr::null_mut::<ITEMIDLIST>()];
        let mut got = 0u32;
        // SAFETY: one slot to fill and a count, both ours; the child is owned by the Pidl below.
        if unsafe { list.Next(&mut child, Some(&raw mut got)) }.is_err() || got == 0 {
            break;
        }
        let child = Pidl(child[0]);
        if let Some(&place) = name_of(&shell, &child).and_then(|name| places.get(name.as_str())) {
            found[place] = Some(child);
        }
    }
    if found.first().is_none_or(Option::is_none) {
        return Ok(None);
    }
    Ok(Some((id, found.into_iter().flatten().collect())))
}

/// The file name in `child`, an item of `folder`: from the ID, nothing on the disk is looked at.
fn name_of(folder: &IShellFolder, child: &Pidl) -> Option<String> {
    let mut data = WIN32_FIND_DATAW::default();
    let size = i32::try_from(size_of::<WIN32_FIND_DATAW>()).ok()?;
    // SAFETY: child is a valid item of folder; data is a buffer of the size given.
    unsafe {
        SHGetDataFromIDListW(
            folder,
            child.0.cast_const(),
            SHGDFIL_FINDDATA,
            (&raw mut data).cast(),
            size,
        )
    }
    .ok()?;
    let end = data.cFileName.iter().position(|&c| c == 0)?;
    String::from_utf16(&data.cFileName[..end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::{EntryKind, SortColumn};

    /// The pictures in the view's order, from the one opened on and around; what the viewer can't
    /// show, folders and hidden files aren't among them, but the one opened always is.
    #[test]
    fn pictures_go_round_from_the_one_opened() {
        const HIDDEN: u32 = 0x2;
        let file = |name: &str, size| Entry::new(name, EntryKind::File, size, None, 0);
        let listed = || {
            vec![
                file("p1.jpg", 30),
                file("p2.PNG", 20),
                file("p10.jpg", 10),
                file("notes.txt", 1),
                file("raw.cr2", 2),
                Entry::new("p3.jpg", EntryKind::Dir, 0, None, 0),
                Entry::new("secret.jpg", EntryKind::File, 5, None, HIDDEN),
            ]
        };
        let by = |column, ascending| SortSpec::by(column, ascending, false);
        let order = |opened: &str, spec: SortSpec| in_order(listed(), opened, spec.keys());
        let down = by(SortColumn::Name, false);
        assert_eq!(
            order("p2.png", down),
            Some(vec!["p2.PNG".into(), "p1.jpg".into(), "p10.jpg".into()])
        );
        assert_eq!(
            order("p1.jpg", by(SortColumn::Size, true)),
            Some(vec!["p1.jpg".into(), "p10.jpg".into(), "p2.PNG".into()])
        );
        let hidden = order("secret.jpg", down).unwrap();
        assert_eq!((hidden[0].as_str(), hidden.len()), ("secret.jpg", 4));
        assert_eq!(order("gone.jpg", down), None);
        let alone = vec![file("p1.jpg", 1), file("a.txt", 1)];
        assert_eq!(in_order(alone, "p1.jpg", down.keys()), None);
    }

    #[test]
    fn only_photo_viewers_classes_are_its() {
        assert!(!is_photo_viewer("txtfile"));
        assert!(!is_photo_viewer("NoSuchClass.arke-test"));
    }

    /// The IDs come in the order asked for, whatever the folder's own order is.
    #[test]
    fn ids_are_in_the_order_asked_for() {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        // SAFETY: COM for this test thread; paired below.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        {
            let names = ["b.jpg", "gone.jpg", "a.jpg", "c.jpg"].map(str::to_owned);
            let (folder, children) = ids(dir.path(), &names).unwrap().expect("listed");
            // SAFETY: plain COM call on this STA thread.
            let desktop = unsafe { SHGetDesktopFolder() }.unwrap();
            // SAFETY: as above; the folder's ID is valid.
            let shell: IShellFolder = unsafe { desktop.BindToObject(folder.0, None) }.unwrap();
            let found: Vec<_> = children
                .iter()
                .map(|child| name_of(&shell, child).unwrap())
                .collect();
            assert_eq!(found, ["b.jpg", "a.jpg", "c.jpg"]);
            assert!(ids(dir.path(), &["gone.jpg".to_owned()]).unwrap().is_none());
        }
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}
