// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drag image shown under the cursor when dragging to other apps (`IDragSourceHelper`).
//!
//! Uses the caller's thumbnail, else the system icon for the file type
//! (`SHGFI_USEFILEATTRIBUTES` looks at the extension only, so no file is opened and no
//! third-party icon handler loads). `.exe`/`.lnk`/`.ico` use their own icon, as in the
//! list ([`crate::windows::icons::file_icon`]). Multiple items get a count badge.
//!
//! [`compose`] runs on a background thread; the UI thread only wraps the pixels in a
//! bitmap for Windows ([`attach`]).

use std::path::Path;

use arke_core::thumbs::Thumbnail;
use windows::Win32::Foundation::{COLORREF, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, FW_SEMIBOLD, FillRect, GetTextExtentPoint32W, HBITMAP, HGDIOBJ, OUT_DEFAULT_PRECIS,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    CLSID_DragDropHelper, DSH_ALLOWDROPDESCRIPTIONTEXT, IDO_SHGIOI_LINK, IDragSourceHelper,
    IDragSourceHelper2, SHDRAGIMAGE, SHFILEINFOW, SHGFI_SYSICONINDEX, SHGFI_TYPENAME,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetIconOverlayIndexW, SHGetImageList,
    SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL,
};
use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
use windows::core::{Interface, Owned, PCWSTR, w};

use crate::types::DragImage;
use crate::windows::fileops::Com;
use crate::windows::icons::{file_icon, icon_pixels};
use arke_core::wide;

/// Longest side of the image, about what Explorer uses.
const SIDE: u32 = 96;
/// Count badge height, horizontal padding, and how far it overhangs the image.
const BADGE_H: u32 = 22;
const BADGE_PAD: u32 = 7;
const BADGE_OVERHANG: u32 = 6;

/// Builds the drag image. Call from a background thread.
pub fn compose(
    base: Option<Thumbnail>,
    path: &Path,
    is_dir: bool,
    own_icon: bool,
    count: usize,
    badge: [u8; 3],
) -> Option<DragImage> {
    let base = base
        .or_else(|| own_icon.then(|| file_icon(path, SIDE)).flatten())
        .or_else(|| type_icon(path, is_dir))?;
    let base = fit(base)?;
    let mut canvas = Canvas::around(&base, count > 1);
    canvas.draw(&base, 0, 0);
    if count > 1
        && let Some(mark) = badge_pixels(count, badge)
    {
        let x = canvas.width - mark.width;
        let y = canvas.height - mark.height;
        canvas.draw(&mark, x, y);
    }
    Some(canvas.finish())
}

/// Attaches the image to the drag data. Call on the UI thread before the drag starts.
/// On failure the drag still works, just without an image.
pub(crate) fn attach(data: &IDataObject, image: &DragImage) {
    let (Ok(width), Ok(height)) = (i32::try_from(image.width), i32::try_from(image.height)) else {
        return;
    };
    if image.bgra.len() != (image.width * image.height * 4) as usize {
        return;
    }
    let info = bitmap_info(width, height);
    let mut bits = std::ptr::null_mut();
    // SAFETY: a 32-bit top-down DIB as `info` describes it; bits is a valid out pointer.
    let Ok(bitmap) = (unsafe {
        CreateDIBSection(
            None,
            &raw const info,
            DIB_RGB_COLORS,
            &raw mut bits,
            None,
            0,
        )
    }) else {
        return;
    };
    // SAFETY: a new bitmap that only this function holds: deleted on drop when anything below
    // fails, handed to the helper when it is taken.
    let bitmap = unsafe { Owned::new(bitmap) };
    if bits.is_null() {
        return;
    }
    // SAFETY: bits points to width*height*4 bytes, exactly the size of image.bgra.
    unsafe {
        std::ptr::copy_nonoverlapping(image.bgra.as_ptr(), bits.cast::<u8>(), image.bgra.len());
    }
    // SAFETY: plain COM activation on this thread.
    let helper: windows::core::Result<IDragSourceHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) };
    let Ok(helper) = helper else {
        return;
    };
    // Lets drop targets show descriptions like "Copy to Desktop".
    if let Ok(helper2) = helper.cast::<IDragSourceHelper2>() {
        // Ignored: without it drop targets show no description; the drag works the same.
        // SAFETY: a COM call on the helper made above.
        let _ = unsafe { helper2.SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT.0.cast_unsigned()) };
    }
    let drag = SHDRAGIMAGE {
        sizeDragImage: SIZE {
            cx: width,
            cy: height,
        },
        // Cursor at the bottom center, as in Explorer.
        ptOffset: POINT {
            x: width / 2,
            y: height - height / 8,
        },
        hbmpDragImage: *bitmap,
        // Use the alpha channel, no color key.
        crColorKey: COLORREF(0xFFFF_FFFF),
    };
    // SAFETY: drag and its bitmap are valid for the call.
    if unsafe { helper.InitializeFromBitmap(&raw const drag, data) }.is_ok() {
        // The helper owns the bitmap now.
        std::mem::forget(bitmap);
    }
}

fn bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative: top-down.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// System icon for this file type or folder, from name and attributes only.
fn type_icon(path: &Path, is_dir: bool) -> Option<Thumbnail> {
    let _com = Com::init().ok()?;
    // Pass only the extension; the real location and existence don't matter.
    let name = if is_dir {
        std::ffi::OsString::from("folder")
    } else {
        path.extension().map_or_else(
            || std::ffi::OsString::from("file"),
            |ext| {
                let mut s = std::ffi::OsString::from("file.");
                s.push(ext);
                s
            },
        )
    };
    let attributes = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    index_icon(icon_index(&name, attributes.0)?)
}

/// Windows' icon for files of type `ext` (no dot) as its file association gives it, or `None`
/// when no program registered one and Windows would show its blank document: the theme's icon
/// is better then. Like [`type_icon`], only the extension is looked at (no file read, no
/// per-file icon handler loaded), so it's the same for every file of that type.
///
/// `px` is the physical size it is drawn at: the system image list whose icons are that size is
/// asked first (Windows' own 16/32/48 px frame, no resampling), then the next larger ones to shrink
/// from; 0 takes the largest.
pub fn registered_type_icon(ext: &str, px: u32) -> Option<Thumbnail> {
    let _com = Com::init().ok()?;
    let index = icon_index(std::ffi::OsStr::new(&format!("file.{ext}")), 0x80)?;
    // A type nothing registered: Windows' blank document.
    let blank = icon_index(std::ffi::OsStr::new("file.arke-unregistered-type"), 0x80)?;
    if index == blank {
        return None;
    }
    let mut icon = sized_icon(index, px)?;
    if crate::windows::icons::is_link_extension(std::ffi::OsStr::new(ext)) {
        crate::windows::icons::add_link_arrow(&mut icon, px);
    }
    Some(icon)
}

/// Windows' type name for files with extension `ext` (no dot), as File Explorer's Type column
/// has it ("AutoCAD Drawing"), but only for an extension some program registered: for any other
/// Windows makes up "EXT File" in its own display language, which would replace Arke's translated
/// one. Only the extension is looked at (a dummy name; no file is read), so network shares stay
/// cheap. Background thread.
pub fn registered_type_name(ext: &str) -> Option<String> {
    type_name_if_registered(ext, extension_is_registered, shell_type_name)
}

/// `name(ext)` when `registered(ext)`.
fn type_name_if_registered(
    ext: &str,
    registered: impl Fn(&str) -> bool,
    name: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if registered(ext) { name(ext) } else { None }
}

/// Whether a program registered files with extension `ext`: a ProgID under `HKCR\.ext`, an entry
/// in its `OpenWithProgids`, or a choice the user made.
fn extension_is_registered(ext: &str) -> bool {
    registry::classes_default(&format!(".{ext}")).is_some_and(|prog_id| !prog_id.is_empty())
        || registry::user_choice(ext).is_some()
        || registry::classes_key_exists(&format!(r".{ext}\OpenWithProgids"))
}

/// Windows' name for the type of `ext`, from the shell.
fn shell_type_name(ext: &str) -> Option<String> {
    thread_local! {
        /// COM for the thread's life: the shell may load handlers that need an apartment.
        static COM: Option<Com> = Com::init().ok();
    }
    COM.with(|_| ());
    let name = wide(format!("x.{ext}"));
    let mut info = SHFILEINFOW::default();
    // SAFETY: name is NUL-terminated; info is a correctly sized out struct. With
    // USEFILEATTRIBUTES the file is not accessed.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0x80),
            Some(&raw mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = info
        .szTypeName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szTypeName.len());
    Some(String::from_utf16_lossy(&info.szTypeName[..len]))
}

/// The `DefaultIcon` registered for files of type `ext` (no dot): the default value of
/// `HKCR\<ProgId>\DefaultIcon`, with the ProgId the user chose for the extension, else the one
/// from `HKCR\.<ext>`. Read only. Background thread.
pub fn registered_default_icon(ext: &str) -> Option<String> {
    let prog_id = registry::user_choice(ext)
        .or_else(|| registry::classes_default(&format!(".{ext}")))
        .filter(|id| !id.is_empty())?;
    registry::classes_default(&format!(r"{prog_id}\DefaultIcon"))
}

/// Whether a thumbnail provider is registered for files of type `ext` (no dot), by the type
/// itself, its program or its perceived type: the lookup File Explorer does before it asks for a
/// thumbnail. `IThumbnailProvider`, or the older `IExtractImage` that fonts (and Office without
/// its newer provider) still use; the thumbnail host's `IShellItemImageFactory` asks either
/// (#777). Only the registration is read: no provider is loaded and no file is touched.
/// Background thread.
pub fn has_thumbnail_handler(ext: &str) -> bool {
    /// `IThumbnailProvider`'s and `IExtractImage`'s interface ids, the names of the `ShellEx`
    /// keys they register under.
    const PROVIDERS: [&str; 2] = [
        "{E357FCCD-A995-4576-B01F-234630154E96}",
        "{BB2E617C-0920-11D1-9A0B-00C04FC2D6C1}",
    ];
    PROVIDERS
        .iter()
        .any(|iid| shell_extension_registered(ext, iid))
}

/// Whether files dropped on a file of type `ext` (no dot) run it with them, as File Explorer does
/// for a script: something takes drops on the type (`ShellEx\DropHandler`), and the command that
/// opens it hands arguments on (`%*`). An archive's handler, which would add the files to it,
/// isn't one of these. Only the registration is read. Background thread.
pub fn runs_with_dropped_files(ext: &str) -> bool {
    use windows::Win32::UI::Shell::ASSOCSTR_COMMAND;
    shell_extension_registered(ext, "DropHandler")
        && registered(ext, ASSOCSTR_COMMAND, None).is_some_and(|command| command.contains("%*"))
}

/// Whether the shell extension `name` (a `ShellEx` key name) is registered for type `ext`.
fn shell_extension_registered(ext: &str, name: &str) -> bool {
    use windows::Win32::UI::Shell::ASSOCSTR_SHELLEXTENSION;
    registered(ext, ASSOCSTR_SHELLEXTENSION, Some(name)).is_some()
}

/// What is registered as `what` (with its `extra`) for files of type `ext`, by the type itself,
/// its program or its perceived type; `None` for nothing.
fn registered(
    ext: &str,
    what: windows::Win32::UI::Shell::ASSOCSTR,
    extra: Option<&str>,
) -> Option<String> {
    use windows::Win32::UI::Shell::ASSOCF_NONE;
    super::assoc::associated(&format!(".{ext}"), ASSOCF_NONE, what, extra)
}

/// Read-only registry access for the type lookups.
mod registry {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
        RegGetValueW, RegOpenKeyExW,
    };
    use windows::core::{Owned, PCWSTR};

    use arke_core::wide;

    /// Text of `value` (`None`: the default value) of `key` under `root`.
    fn string(root: HKEY, key: &str, value: Option<&str>) -> Option<String> {
        let key = wide(key);
        let value = value.map(wide);
        let mut buf = vec![0u16; 520];
        let mut bytes = u32::try_from(buf.len() * 2).ok()?;
        // SAFETY: key and value are NUL-terminated; buf has `bytes` writable bytes; a string
        // value is read and nothing is written to the registry.
        let code = unsafe {
            RegGetValueW(
                root,
                PCWSTR(key.as_ptr()),
                value
                    .as_ref()
                    .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&raw mut bytes),
            )
        };
        if code.0 != 0 {
            return None;
        }
        let len = (bytes as usize / 2).min(buf.len());
        let text = String::from_utf16_lossy(&buf[..len]);
        Some(text.trim_end_matches('\0').to_owned())
    }

    /// Default value (text) of `HKEY_CLASSES_ROOT\<key>`.
    pub(super) fn classes_default(key: &str) -> Option<String> {
        string(HKEY_CLASSES_ROOT, key, None)
    }

    /// The ProgID the user chose to open files with extension `ext`.
    pub(super) fn user_choice(ext: &str) -> Option<String> {
        let key = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.{ext}\UserChoice"
        );
        string(HKEY_CURRENT_USER, &key, Some("ProgId")).filter(|id| !id.is_empty())
    }

    /// Whether `HKEY_CLASSES_ROOT\<key>` exists.
    pub(super) fn classes_key_exists(key: &str) -> bool {
        let key = wide(key);
        let mut handle = HKEY::default();
        // SAFETY: key is NUL-terminated; handle is a valid out pointer; opened for reading only
        // and closed right away.
        let code = unsafe {
            RegOpenKeyExW(
                HKEY_CLASSES_ROOT,
                PCWSTR(key.as_ptr()),
                None,
                KEY_READ,
                &raw mut handle,
            )
        };
        if code.0 != 0 {
            return false;
        }
        // SAFETY: RegOpenKeyExW opened a new key that only this function holds; closed right
        // away.
        drop(unsafe { Owned::new(handle) });
        true
    }
}

/// Index in the system image list of the icon for `name` with `attributes`, from the name's
/// extension only (`SHGFI_USEFILEATTRIBUTES`: the file isn't accessed).
pub(crate) fn icon_index(name: &std::ffi::OsStr, attributes: u32) -> Option<i32> {
    let name = wide(name);
    let mut info = SHFILEINFOW::default();
    // SAFETY: name is NUL-terminated; info is a correctly sized out struct. With
    // USEFILEATTRIBUTES the file is not accessed.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(attributes),
            Some(&raw mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES,
        )
    };
    (ok != 0).then_some(info.iIcon)
}

/// The system image list's icon at `index`, as large as Windows has it.
fn index_icon(index: i32) -> Option<Thumbnail> {
    pick_icon(
        [SHIL_JUMBO, SHIL_EXTRALARGE, SHIL_LARGE]
            .into_iter()
            .map(|list| list_icon(list, index)),
    )
}

/// Nominal sides of the system image lists, smallest first.
const LIST_SIDES: [u32; 4] = [16, 32, 48, 256];

/// The image list of nominal side `side` (one of [`LIST_SIDES`]).
pub(crate) const fn list_of_size(side: u32) -> u32 {
    match side {
        16 => SHIL_SMALL,
        32 => SHIL_LARGE,
        48 => SHIL_EXTRALARGE,
        _ => SHIL_JUMBO,
    }
}

/// The lists to try, in order, for an icon drawn `px` pixels wide: the smallest list at least that
/// big (an exact fit needs no resampling), then the bigger ones (to shrink from), and last the
/// smaller ones, biggest first. 0 means as large as possible, the way Windows' drag image wants it.
pub(crate) fn list_sizes_for(px: u32) -> Vec<u32> {
    if px == 0 {
        return vec![256, 48, 32];
    }
    let mut sizes: Vec<u32> = LIST_SIDES.into_iter().filter(|&s| s >= px).collect();
    sizes.extend(LIST_SIDES.into_iter().rev().filter(|&s| s < px));
    sizes
}

/// The system image list's icon at `index` for one drawn `px` pixels wide ([`list_sizes_for`]).
pub(crate) fn sized_icon(index: i32, px: u32) -> Option<Thumbnail> {
    pick_icon(
        list_sizes_for(px)
            .into_iter()
            .map(|side| list_icon(list_of_size(side), index)),
    )
}

/// The first of `icons` (largest list first) whose picture fills its bitmap
/// ([`Thumbnail::fills_canvas`]). A type whose icon exists only at small sizes gets that icon
/// placed in a corner (or the middle) of the larger lists' bitmaps, and drawn from there at list
/// size it shrinks to a dot, so those are skipped. When none fills its bitmap, the one with the
/// largest picture, cropped to it.
fn pick_icon(icons: impl IntoIterator<Item = Option<Thumbnail>>) -> Option<Thumbnail> {
    let mut best: Option<(u32, Thumbnail)> = None;
    for icon in icons.into_iter().flatten() {
        let Some((x, y, w, h)) = icon.content_box() else {
            continue;
        };
        let side = w.max(h);
        if icon.fills_canvas() {
            return Some(icon);
        }
        if best.as_ref().is_none_or(|(most, _)| side > *most) {
            best = Some((side, crop(&icon, x, y, w, h)));
        }
    }
    best.map(|(_, icon)| icon)
}

/// The part of `image` in the given box.
fn crop(image: &Thumbnail, x: u32, y: u32, w: u32, h: u32) -> Thumbnail {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let start = ((row * image.width + x) * 4) as usize;
        rgba.extend_from_slice(&image.rgba[start..start + (w * 4) as usize]);
    }
    Thumbnail {
        width: w,
        height: h,
        rgba,
    }
}

/// The shell's shortcut arrow as a picture the size of an icon in the list nearest `px`: transparent
/// except for the arrow in the bottom-left corner, the overlay File Explorer draws on `.lnk` and
/// `.url` files. `None` when the shell has no such overlay.
pub(crate) fn link_overlay(px: u32) -> Option<Thumbnail> {
    let id = i32::try_from(IDO_SHGIOI_LINK).ok()?;
    // SAFETY: no icon path is given; the shell answers with the index of its shortcut overlay.
    let overlay = unsafe { SHGetIconOverlayIndexW(PCWSTR::null(), id) };
    if overlay <= 0 {
        return None;
    }
    list_sizes_for(px).into_iter().find_map(|side| {
        let list = list_of_size(side);
        // SAFETY: the system image list is a process-wide COM object.
        let images: IImageList = unsafe { SHGetImageList(i32::try_from(list).ok()?) }.ok()?;
        // SAFETY: a COM call on the image list.
        let index = unsafe { images.GetOverlayImage(overlay) }.ok()?;
        list_icon(list, index)
    })
}

pub(crate) fn list_icon(list: u32, index: i32) -> Option<Thumbnail> {
    let list = i32::try_from(list).ok()?;
    // SAFETY: the system image list is a process-wide COM object.
    let images: IImageList = unsafe { SHGetImageList(list) }.ok()?;
    // SAFETY: a COM call on the image list.
    let icon = unsafe { images.GetIcon(index, ILD_TRANSPARENT.0) }.ok()?;
    // SAFETY: GetIcon made a new icon that only this function holds; destroyed on drop.
    let icon = unsafe { Owned::new(icon) };
    let mut parts = ICONINFO::default();
    // SAFETY: icon is a valid icon; parts is a valid out struct.
    unsafe { GetIconInfo(*icon, &raw mut parts) }.ok()?;
    // SAFETY: GetIconInfo made both bitmaps for this caller; deleted on drop, after they are
    // read.
    let color = unsafe { Owned::new(parts.hbmColor) };
    // SAFETY: as above.
    let mask = unsafe { Owned::new(parts.hbmMask) };
    icon_pixels(*color, *mask)
}

/// Shrinks to fit [`SIDE`]; smaller images are not enlarged.
fn fit(image: Thumbnail) -> Option<Thumbnail> {
    let longest = image.width.max(image.height);
    if longest == 0 {
        return None;
    }
    if longest <= SIDE {
        return Some(image);
    }
    let width = (image.width * SIDE / longest).max(1);
    let height = (image.height * SIDE / longest).max(1);
    let source = image::RgbaImage::from_raw(image.width, image.height, image.rgba)?;
    let scaled = image::imageops::resize(
        &source,
        width,
        height,
        image::imageops::FilterType::Triangle,
    );
    Some(Thumbnail {
        width,
        height,
        rgba: scaled.into_raw(),
    })
}

/// Straight-alpha RGBA canvas, converted to premultiplied BGRA for Windows at the end.
struct Canvas {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    fn around(base: &Thumbnail, with_badge: bool) -> Self {
        let extra = if with_badge { BADGE_OVERHANG } else { 0 };
        // Leave room for the badge even on tiny images.
        let min = if with_badge { BADGE_H * 2 } else { 1 };
        let width = (base.width + extra).max(min);
        let height = (base.height + extra).max(min);
        Self {
            width,
            height,
            rgba: vec![0; (width * height * 4) as usize],
        }
    }

    /// Composites `image` over the canvas (source-over).
    fn draw(&mut self, image: &Thumbnail, left: u32, top: u32) {
        for y in 0..image.height.min(self.height.saturating_sub(top)) {
            for x in 0..image.width.min(self.width.saturating_sub(left)) {
                let s = ((y * image.width + x) * 4) as usize;
                let d = (((top + y) * self.width + left + x) * 4) as usize;
                let (Some(src), Some(dst)) =
                    (image.rgba.get(s..s + 4), self.rgba.get_mut(d..d + 4))
                else {
                    continue;
                };
                let sa = u32::from(src[3]);
                let da = u32::from(dst[3]);
                let out_a = sa + da * (255 - sa) / 255;
                if out_a == 0 {
                    continue;
                }
                for c in 0..3 {
                    let v = (u32::from(src[c]) * sa + u32::from(dst[c]) * da * (255 - sa) / 255)
                        / out_a;
                    dst[c] = v.min(255) as u8;
                }
                dst[3] = out_a.min(255) as u8;
            }
        }
    }

    fn finish(self) -> DragImage {
        let mut bgra = self.rgba;
        for p in bgra.as_chunks_mut::<4>().0 {
            let a = u16::from(p[3]);
            let r = (u16::from(p[0]) * a / 255) as u8;
            let g = (u16::from(p[1]) * a / 255) as u8;
            let b = (u16::from(p[2]) * a / 255) as u8;
            p[0] = b;
            p[1] = g;
            p[2] = r;
        }
        DragImage {
            width: self.width,
            height: self.height,
            bgra,
        }
    }
}

/// Count badge: white text on a `color` pill. GDI draws the text on an opaque fill and
/// the rounded ends are computed here, since GDI doesn't write alpha.
fn badge_pixels(count: usize, color: [u8; 3]) -> Option<Thumbnail> {
    let text: Vec<u16> = if count > 9999 {
        "9999+".encode_utf16().collect()
    } else {
        count.to_string().encode_utf16().collect()
    };
    let fill =
        COLORREF(u32::from(color[0]) | (u32::from(color[1]) << 8) | (u32::from(color[2]) << 16));
    // The memory DC, DIB, font and brush are created and freed here.
    // SAFETY: no pointers; the DC is freed with DeleteDC below.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    // SAFETY: the face name is a static NUL-terminated string; the font is freed below.
    let font = unsafe {
        CreateFontW(
            -13,
            0,
            0,
            0,
            FW_SEMIBOLD.0.cast_signed(),
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        )
    };
    // SAFETY: dc is the live memory DC; the old font is selected back before it is freed.
    let old_font = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
    let mut extent = SIZE::default();
    // SAFETY: text and extent outlive the call.
    let _ = unsafe { GetTextExtentPoint32W(dc, &text, &raw mut extent) };
    let width = (u32::try_from(extent.cx).unwrap_or(0) + BADGE_PAD * 2).max(BADGE_H);
    let height = BADGE_H;
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    // No early return here: a size that doesn't fit an i32 leaves no bitmap, and the font
    // and DC are still restored and freed below.
    let bitmap: Option<HBITMAP> = i32::try_from(width)
        .ok()
        .zip(i32::try_from(height).ok())
        .and_then(|(w, h)| {
            let info = bitmap_info(w, h);
            // SAFETY: info and bits outlive the call; bits then points to the DIB's
            // width*height*4 bytes, valid until the bitmap is deleted.
            unsafe {
                CreateDIBSection(
                    Some(dc),
                    &raw const info,
                    DIB_RGB_COLORS,
                    &raw mut bits,
                    None,
                    0,
                )
            }
            .ok()
        });
    let mut result = None;
    if let Some(bitmap) = bitmap
        && !bits.is_null()
    {
        // SAFETY: dc and bitmap are live; the old bitmap is selected back before the DIB
        // is deleted.
        let old_bitmap = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
        // SAFETY: no pointers; the brush is deleted below.
        let brush = unsafe { CreateSolidBrush(fill) };
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width.cast_signed(),
            bottom: height.cast_signed(),
        };
        // SAFETY: dc and brush are live; rect outlives the call.
        unsafe { FillRect(dc, &raw const rect, brush) };
        // SAFETY: dc is the live memory DC.
        unsafe { SetBkMode(dc, TRANSPARENT) };
        // SAFETY: dc is the live memory DC.
        unsafe { SetTextColor(dc, COLORREF(0x00FF_FFFF)) };
        let mut text = text;
        // SAFETY: dc is live; text and rect outlive the call.
        unsafe {
            DrawTextW(
                dc,
                &mut text,
                &raw mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            )
        };
        // SAFETY: no arguments; makes GDI finish drawing before the bits are read.
        let _ = unsafe { windows::Win32::Graphics::Gdi::GdiFlush() };
        let len = (width * height * 4) as usize;
        // SAFETY: bits points to the DIB's width*height*4 bytes, still alive (the bitmap is
        // deleted below) and no longer written now that GDI is flushed.
        let bgr = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), len) }.to_vec();
        // SAFETY: puts the DC's own bitmap back, so the DIB is no longer selected.
        unsafe { SelectObject(dc, old_bitmap) };
        // SAFETY: the brush was created above and is not selected into any DC.
        let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
        // SAFETY: the DIB is no longer selected, and bgr holds a copy of its bits.
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        result = Some(pill(width, height, &bgr));
    }
    // SAFETY: puts the DC's own font back, so the font is no longer selected.
    unsafe { SelectObject(dc, old_font) };
    // SAFETY: the font was created above and is no longer selected.
    let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
    // SAFETY: the DC was created above and nothing uses it after this.
    let _ = unsafe { DeleteDC(dc) };
    result
}

/// Cuts opaque BGR pixels into an antialiased pill shape.
fn pill(width: u32, height: u32, bgr: &[u8]) -> Thumbnail {
    let radius = height as f32 / 2.;
    let mut rgba = vec![0u8; bgr.len()];
    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            // Distance to the segment between the two circle centers.
            let cx = px.clamp(radius, width as f32 - radius);
            let distance = ((px - cx).powi(2) + (py - radius).powi(2)).sqrt();
            let coverage = (radius - distance + 0.5).clamp(0., 1.);
            rgba[i] = bgr[i + 2];
            rgba[i + 1] = bgr[i + 1];
            rgba[i + 2] = bgr[i];
            rgba[i + 3] = (coverage * 255.) as u8;
        }
    }
    Thumbnail {
        width,
        height,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fonts register only the older `IExtractImage` thumbnailer, which Windows has on every
    /// edition; a type with no thumbnailer has neither (#777).
    #[test]
    fn fonts_have_a_thumbnail_handler_through_extract_image() {
        assert!(has_thumbnail_handler("ttf"));
        assert!(!has_thumbnail_handler("arke-no-such-type-777"));
    }

    /// Batch files take the files dropped on them as arguments on every edition; a text file has
    /// nothing that takes drops, and a zip's handler adds the files to it.
    #[test]
    fn scripts_run_with_the_files_dropped_on_them() {
        assert!(runs_with_dropped_files("bat"));
        assert!(!runs_with_dropped_files("txt"));
        assert!(!runs_with_dropped_files("zip"));
        assert!(!runs_with_dropped_files("arke-no-such-type-1268"));
    }

    /// Windows' made-up "EXT File" name (in its own language) is never asked for an extension
    /// nothing registered.
    #[test]
    fn type_names_come_only_from_registered_extensions() {
        let name = |ext: &str| Some(format!("Windows name of {ext}"));
        let registered = |ext: &str| ext == "dwg";
        assert_eq!(
            type_name_if_registered("dwg", registered, name).as_deref(),
            Some("Windows name of dwg")
        );
        assert_eq!(type_name_if_registered("bak", registered, name), None);
    }

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Thumbnail {
        Thumbnail {
            width,
            height,
            rgba: rgba.repeat((width * height) as usize),
        }
    }

    #[test]
    fn big_images_shrink_and_small_ones_stay() {
        let big = fit(solid(400, 200, [10, 20, 30, 255])).unwrap();
        assert_eq!((big.width, big.height), (96, 48));
        let small = fit(solid(32, 32, [10, 20, 30, 255])).unwrap();
        assert_eq!((small.width, small.height), (32, 32));
    }

    #[test]
    fn output_is_premultiplied_bgra() {
        let image = compose(
            Some(solid(4, 4, [200, 100, 50, 128])),
            Path::new(r"C:\x\a.png"),
            false,
            false,
            1,
            [0, 0, 0],
        )
        .unwrap();
        assert_eq!((image.width, image.height), (4, 4));
        // 200*128/255=100, 100*128/255=50, 50*128/255=25, in B G R A order.
        assert_eq!(image.bgra[..4], [25, 50, 100, 128]);
    }

    #[test]
    fn several_items_get_a_count_badge() {
        let one = compose(
            Some(solid(96, 96, [255, 255, 255, 255])),
            Path::new(r"C:\x\a.png"),
            false,
            false,
            1,
            [200, 60, 30],
        )
        .unwrap();
        assert_eq!((one.width, one.height), (96, 96));
        let many = compose(
            Some(solid(96, 96, [255, 255, 255, 255])),
            Path::new(r"C:\x\a.png"),
            false,
            false,
            12,
            [200, 60, 30],
        )
        .unwrap();
        assert_eq!(
            (many.width, many.height),
            (102, 102),
            "the badge sticks out a little"
        );
        // Next to the text, the badge shows its fill color (BGRA).
        let at = |x: u32, y: u32| {
            let i = ((y * many.width + x) * 4) as usize;
            [
                many.bgra[i],
                many.bgra[i + 1],
                many.bgra[i + 2],
                many.bgra[i + 3],
            ]
        };
        assert_eq!(at(many.width - 4, many.height - 11), [30, 60, 200, 255]);
        // Rounded ends: the bottom-right corner is transparent.
        assert_eq!(at(many.width - 1, many.height - 1)[3], 0);
        // White text inside.
        let badge_left = many.width - 26;
        let white = (badge_left..many.width)
            .flat_map(|x| (many.height - 22..many.height).map(move |y| (x, y)))
            .filter(|&(x, y)| at(x, y) == [255, 255, 255, 255])
            .count();
        assert!(white > 10, "count not drawn ({white} white pixels)");
    }

    #[test]
    fn the_list_nearest_the_drawn_size_is_asked_first() {
        assert_eq!(list_sizes_for(16), [16, 32, 48, 256]);
        assert_eq!(list_sizes_for(20), [32, 48, 256, 16]);
        assert_eq!(list_sizes_for(24), [32, 48, 256, 16]);
        assert_eq!(list_sizes_for(32), [32, 48, 256, 16]);
        assert_eq!(list_sizes_for(48), [48, 256, 32, 16]);
        assert_eq!(list_sizes_for(64), [256, 48, 32, 16]);
        assert_eq!(list_sizes_for(0), [256, 48, 32]);
        for side in LIST_SIDES {
            assert_eq!(list_sizes_for(side)[0], side, "exact fit first");
        }
        assert_eq!(list_of_size(16), SHIL_SMALL);
        assert_eq!(list_of_size(256), SHIL_JUMBO);
    }

    #[test]
    fn type_icons_come_from_the_extension_alone() {
        // Works for files that don't exist; only the extension matters.
        let icon = compose(
            None,
            Path::new(r"Z:\nowhere\x.txt"),
            false,
            false,
            1,
            [0, 0, 0],
        )
        .unwrap();
        assert!(icon.width >= 32 && icon.width <= 96, "{}", icon.width);
        assert!(icon.bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        let folder = compose(
            None,
            Path::new(r"Z:\nowhere\dir"),
            true,
            false,
            1,
            [0, 0, 0],
        )
        .unwrap();
        assert!(folder.bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
    }

    fn square(side: u32, boxed: (u32, u32, u32, u32)) -> Thumbnail {
        let (bx, by, bw, bh) = boxed;
        let mut rgba = vec![0u8; (side * side * 4) as usize];
        for y in by..by + bh {
            for x in bx..bx + bw {
                let i = ((y * side + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[0, 160, 0, 255]);
            }
        }
        Thumbnail {
            width: side,
            height: side,
            rgba,
        }
    }

    #[test]
    fn an_icon_that_fills_the_largest_list_is_used_as_is() {
        let jumbo = square(256, (0, 0, 256, 256));
        let picked = pick_icon([Some(jumbo.clone()), Some(square(48, (0, 0, 48, 48)))]);
        assert_eq!(picked, Some(jumbo));
    }

    #[test]
    fn a_small_icon_in_a_big_bitmap_falls_through_to_a_list_it_fills() {
        // 32 px in a corner of the jumbo bitmap, and centred in it, the way the lists place an
        // icon that has no large size: both draw as a dot at list size.
        let xl = square(48, (2, 2, 44, 44));
        for small in [square(256, (0, 0, 32, 32)), square(256, (112, 112, 32, 32))] {
            assert_eq!(pick_icon([Some(small), Some(xl.clone())]), Some(xl.clone()));
        }
        // A list with nothing for the type is skipped.
        assert_eq!(pick_icon([None, Some(xl.clone())]), Some(xl));
    }

    #[test]
    fn when_no_list_fills_its_bitmap_the_picture_is_cropped_to_fit() {
        let picked = pick_icon([
            Some(square(256, (100, 100, 16, 16))),
            Some(square(48, (10, 12, 20, 24))),
            Some(square(32, (1, 1, 8, 8))),
        ])
        .unwrap();
        assert_eq!((picked.width, picked.height), (20, 24));
        assert!(picked.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        // Nothing visible at all: nothing to show.
        assert_eq!(pick_icon([Some(square(48, (0, 0, 0, 0)))]), None);
    }
}
