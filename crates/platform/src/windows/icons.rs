//! System icons (for `.exe`, `.lnk`, `.ico` only), icons from icon files and program resources
//! (folders' custom icons, the default apps' icons on Arke's type icons), and local-disk
//! detection.
//!
//! Icons come from `IShellItemImageFactory::GetImage(SIIGBF_ICONONLY)`, which skips
//! thumbnail providers (third-party shell extensions). An STA is initialized on the
//! caller's background thread.

use std::path::{Component, Path, Prefix};

use arke_core::thumbs::{Thumbnail, decode_thumbnail};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetDeviceCaps,
    GetObjectW, HBITMAP, HGDIOBJ, LOGPIXELSX, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SIIGBF,
    SIIGBF_ICONONLY, SIIGBF_INCACHEONLY, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
    WTS_E_EXTRACTIONPENDING,
};
use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, HICON, ICONINFO};
use windows::core::{Owned, PCWSTR};

use crate::types::CloudThumb;
use crate::windows::fileops::Com;
use arke_core::wide;

/// `GetDriveTypeW` results (WinBase.h).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;

/// The one definition of "local" for a `GetDriveTypeW` result: internal disks, USB sticks, SD
/// cards and RAM disks. Network and optical drives are not local (thumbnails, folder sizes and
/// cloud status skip them).
pub(crate) const fn is_local_drive_type(drive_type: u32) -> bool {
    matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK)
}

/// `GetDriveTypeW` of the drive the path is on; `None` for UNC and relative paths.
/// It doesn't hit the network, but call from a background thread anyway.
fn drive_type_of(path: &Path) -> Option<u32> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    let root = wide(std::ffi::OsStr::new(&format!("{}:\\", char::from(letter))));
    // SAFETY: root is a NUL-terminated "X:\" wide string.
    Some(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) })
}

/// Whether the path is on a local disk: internal, USB, SD card or RAM disk (not UNC, network or
/// optical). See [`is_local_drive_type`].
pub fn is_local_disk(path: &Path) -> bool {
    drive_type_of(path).is_some_and(is_local_drive_type)
}

/// Whether the path is on an internal fixed disk (not removable media). For what should not
/// touch a USB stick on its own, such as the global search index.
pub fn is_fixed_disk(path: &Path) -> bool {
    drive_type_of(path) == Some(DRIVE_FIXED)
}

/// System icon for a file as straight-alpha RGBA. `None` means use the theme icon.
pub fn file_icon(path: &Path, size: u32) -> Option<Thumbnail> {
    let _com = Com::init().ok()?;
    let w = wide(path.as_os_str());
    // SAFETY: COM is initialized on this thread; w is NUL-terminated and outlives the call.
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }.ok()?;
    let edge = i32::try_from(size).ok()?;
    // SAFETY: factory is a valid interface; ICONONLY doesn't load thumbnail providers.
    let bitmap = unsafe { factory.GetImage(SIZE { cx: edge, cy: edge }, SIIGBF_ICONONLY) }.ok()?;
    // SAFETY: GetImage hands us ownership of the HBITMAP; deleted on drop, after it is read.
    let bitmap = unsafe { Owned::new(bitmap) };
    let mut icon = bitmap_pixels(*bitmap)?;
    if path.extension().is_some_and(is_link_extension) {
        add_link_arrow(&mut icon, size);
    }
    Some(icon)
}

/// Whether files with this extension are shortcuts (`.lnk`, `.url`), which File Explorer draws
/// with the small arrow in the corner.
pub(crate) fn is_link_extension(ext: &std::ffi::OsStr) -> bool {
    ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("url")
}

/// Draws the shell's shortcut arrow (its own overlay icon, at the size nearest the one drawn) in
/// the icon's bottom-left corner, as big as File Explorer has it on an icon drawn `px` wide (0:
/// as wide as it is). An icon is left as it is when the shell has no such overlay.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a side of at most the icon's"
)]
pub(crate) fn add_link_arrow(icon: &mut Thumbnail, px: u32) {
    let whole = icon.width.max(icon.height);
    let drawn = if px == 0 { whole } else { px } as f32;
    let scale = system_scale();
    let share = arke_core::thumbs::link_overlay_side(drawn / scale) * scale / drawn;
    let side = (whole as f32 * share).round() as u32;
    if let Some(arrow) = crate::windows::dragimage::link_overlay(side) {
        icon.draw_overlay(&arrow, side);
    }
}

/// How much Windows scales the main display (1.5 at 150%).
fn system_scale() -> f32 {
    // SAFETY: the screen's device context, released below.
    let dc = unsafe { GetDC(None) };
    // SAFETY: dc is the context above; only a number is read from it.
    let dpi = unsafe { GetDeviceCaps(Some(dc), LOGPIXELSX) };
    // SAFETY: releases the context above, once.
    unsafe { ReleaseDC(None, dc) };
    (dpi as f32 / 96.).max(1.)
}

/// Largest icon frame Windows keeps (the `.ico` format's largest).
const LARGEST_ICON: u32 = 256;

/// The icon at `index` in an icon file or a program's resources (`.ico`, `.icl`, `.dll`, `.exe`;
/// a negative index is a resource id, as `desktop.ini`'s `IconResource` writes it), `px` pixels
/// wide: the frame made for that size where there is one, else the nearest larger one shrunk, so
/// a 256 px `.ico` frame stays sharp at 256. The file is read as data; nothing in it runs. `None`
/// when it has no such icon.
pub fn resource_icon(path: &Path, index: i32, px: u32) -> Option<Thumbnail> {
    let w = wide(path.as_os_str());
    let side = px.clamp(16, LARGEST_ICON);
    let mut large = HICON::default();
    // SAFETY: w is NUL-terminated and outlives the call; `large` is a valid out pointer, and no
    // small icon is asked for.
    unsafe {
        SHDefExtractIconW(
            PCWSTR(w.as_ptr()),
            index,
            0,
            Some(&raw mut large),
            None,
            side,
        )
    }
    .ok()
    .ok()?;
    if large.is_invalid() {
        return None;
    }
    // SAFETY: SHDefExtractIconW made this icon for the caller; destroyed on drop.
    let icon = unsafe { Owned::new(large) };
    let mut parts = ICONINFO::default();
    // SAFETY: icon is a valid icon; parts is a valid out struct.
    unsafe { GetIconInfo(*icon, &raw mut parts) }.ok()?;
    // SAFETY: GetIconInfo made both bitmaps for this caller; deleted on drop, after they are read.
    let color = unsafe { Owned::new(parts.hbmColor) };
    // SAFETY: as above.
    let mask = unsafe { Owned::new(parts.hbmMask) };
    icon_pixels(*color, *mask)
}

/// Largest picture file a packaged app's icon is read from: its logos are a few kilobytes.
const APP_LOGO_MAX: u64 = 1024 * 1024;

/// The icon of the app that opens files of type `ext` (lowercase, no dot) by default, about `px`
/// pixels wide, for the badge on Arke's own type icons (#280). Windows' associations name it
/// (`ASSOCSTR_APPICONREFERENCE`, as Default apps shows the app): a program's icon is read from
/// its file as data, as [`resource_icon`] does, and a packaged app's from the logo its package
/// names (`@{…}`). Nothing of the app runs and no file of the type is read. `None` when no app is
/// associated or its icon can't be read. Background thread.
pub fn default_app_icon(ext: &str, px: u32) -> Option<Thumbnail> {
    use windows::Win32::UI::Shell::ASSOCSTR_APPICONREFERENCE;
    let _com = Com::init().ok()?;
    let reference = association_string(ext, ASSOCSTR_APPICONREFERENCE)?;
    if reference.starts_with('@') {
        let logo = crate::windows::text::resolve_indirect(&reference);
        if logo.is_empty() {
            return None;
        }
        let logo = Path::new(&logo);
        if std::fs::metadata(logo).ok()?.len() > APP_LOGO_MAX {
            return None;
        }
        let bytes = std::fs::read(logo).ok()?;
        return decode_thumbnail(&bytes, px.max(16)).ok();
    }
    let (file, index) = split_icon_reference(&reference);
    let file = crate::windows::shell_new::expand(file);
    if is_file_explorer(Path::new(&file)) {
        return None;
    }
    resource_icon(Path::new(&file), index, px)
}

/// The app is File Explorer itself (its compressed folders open .zip, and on recent Windows .7z
/// and .rar too): its folder on an archive's icon says nothing and only crowds it, so such types
/// get no badge.
fn is_file_explorer(app: &Path) -> bool {
    app.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
}

/// `"C:\app\app.exe",-101` as its file (unquoted) and index; a reference without an index is
/// the file's first icon.
fn split_icon_reference(reference: &str) -> (&str, i32) {
    let reference = reference.trim();
    let (file, index) = match reference.rsplit_once(',') {
        Some((file, index)) => match index.trim().parse::<i32>() {
            Ok(index) => (file, index),
            Err(_) => (reference, 0),
        },
        None => (reference, 0),
    };
    (file.trim().trim_matches('"'), index)
}

/// What Windows' association for type `ext` (no dot) says (`what`) about the app that opens it
/// by default; `None` for a type nothing is registered for (Windows would otherwise answer with
/// its "Choose an app" dialog). Reads the registry; nothing is written.
fn association_string(ext: &str, what: windows::Win32::UI::Shell::ASSOCSTR) -> Option<String> {
    use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, AssocQueryStringW};
    use windows::core::PWSTR;
    let assoc = wide(format!(".{ext}"));
    let mut buffer = [0u16; 1024];
    let mut len = 1024u32;
    // SAFETY: `assoc` is NUL-terminated; the buffer holds `len` characters.
    let asked = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_IGNOREUNKNOWN,
            what,
            PCWSTR(assoc.as_ptr()),
            PCWSTR::null(),
            Some(PWSTR(buffer.as_mut_ptr())),
            &raw mut len,
        )
    };
    if asked.is_err() {
        return None;
    }
    // `len` counts the terminating NUL.
    let end = (len as usize).saturating_sub(1).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..end]);
    (!text.trim().is_empty()).then_some(text)
}

/// Windows' thumbnail of a file (for videos: a frame), fitted within `size`. `None` if Windows
/// has none (no thumbnail provider or codec for it). Loads thumbnail providers, which Windows runs
/// in its own surrogate process; Arke calls this only in its thumbnail host (`thumb_host.rs`).
pub fn video_thumbnail(path: &Path, size: u32) -> Option<Thumbnail> {
    video_thumbnail_why(path, size).ok()
}

/// [`video_thumbnail`], with the reason when there is none: the step that failed and the error
/// Windows gave (such as "no handler is registered for the type"), for the log.
pub fn video_thumbnail_why(path: &Path, size: u32) -> Result<Thumbnail, String> {
    let mut error = None;
    thumbnail_of(path, size, false, &mut error)?.ok_or_else(|| {
        error.map_or_else(
            || "the thumbnail's bitmap could not be read".to_owned(),
            |e| no_picture(&e),
        )
    })
}

/// The thumbnail of `path`, an online-only cloud file, fitted within `size`, without downloading it
/// (#1317). With `cached_only` the one Windows' thumbnail cache already holds (File Explorer showed
/// the file before): no thumbnail provider is run, so nothing is read from the file. Otherwise the
/// sync client's provider is asked too, which gets one from its server and says so meanwhile
/// (`WTS_E_EXTRACTIONPENDING`).
pub fn cloud_thumbnail(path: &Path, size: u32, cached_only: bool) -> CloudThumb {
    let mut error = None;
    match thumbnail_of(path, size, cached_only, &mut error) {
        Ok(picture) => CloudThumb {
            pending: error
                .as_ref()
                .is_some_and(|e| e.code() == WTS_E_EXTRACTIONPENDING),
            why: error.map(|e| no_picture(&e)),
            picture,
        },
        Err(why) => CloudThumb {
            why: Some(why),
            ..CloudThumb::default()
        },
    }
}

fn no_picture(error: &windows::core::Error) -> String {
    format!("the thumbnail provider gave no picture: {error}")
}

/// The thumbnail of `path`, or with `cached_only` only what the thumbnail cache holds, with the error of the last attempt in `last_error`: also beside a
/// picture, when that is a cached one smaller than asked for and no larger one could be had. `Err`:
/// Windows couldn't be asked.
fn thumbnail_of(
    path: &Path,
    size: u32,
    cached_only: bool,
    last_error: &mut Option<windows::core::Error>,
) -> Result<Option<Thumbnail>, String> {
    let _com = Com::init().map_err(|e| format!("COM could not start: {e}"))?;
    let w = wide(path.as_os_str());
    // SAFETY: COM is initialized on this thread; w is NUL-terminated and outlives the call.
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }
            .map_err(|e| format!("Windows could not open the file as a shell item: {e}"))?;
    let edge = i32::try_from(size).map_err(|e| format!("size {size} is out of range: {e}"))?;
    // The cache-only attempt failing first is expected.
    let mut request = |flags: SIIGBF| {
        // SAFETY: factory is a valid interface; THUMBNAILONLY returns no icon in place of a
        // picture, and INCACHEONLY never runs a thumbnail provider.
        let bitmap = match unsafe { factory.GetImage(SIZE { cx: edge, cy: edge }, flags) } {
            Ok(bitmap) => bitmap,
            Err(e) => {
                *last_error = Some(e);
                return None;
            }
        };
        *last_error = None;
        // SAFETY: GetImage hands us ownership of the HBITMAP; deleted on drop, after it is read.
        let bitmap = unsafe { Owned::new(bitmap) };
        bitmap_pixels(*bitmap)
    };
    Ok(if cached_only {
        request(SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT | SIIGBF_INCACHEONLY)
    } else {
        cache_first(cached_side_wanted(path, size), request)
    })
}

/// Asks `request` for a thumbnail already in Windows' thumbnail cache first (instant), and only
/// on a miss for one Windows has to generate (seconds for a cold 8K video). The cached picture
/// may be another size than the one asked for; callers fit it.
///
/// With a cached picture whose long side is under `min_side`, Windows is asked to make a larger one
/// (see [`cached_side_wanted`]); the cached one is taken if it can't. 0 takes whatever is cached.
fn cache_first(
    min_side: u32,
    mut request: impl FnMut(SIIGBF) -> Option<Thumbnail>,
) -> Option<Thumbnail> {
    let generate = SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT;
    let cached = request(generate | SIIGBF_INCACHEONLY);
    if let Some(cached) = &cached
        && cached.width.max(cached.height) >= min_side
    {
        return Some(cached.clone());
    }
    request(generate).or(cached)
}

/// The smallest cached picture taken for `path` asked at `size`: three quarters of it. Windows gives
/// the one it has at any size asked for, so a file first seen at small icons stayed at 96 px, drawn
/// blurry at large ones (#1377) and small in a preview (#1392). Any for a video, whose frame can
/// take seconds to make.
fn cached_side_wanted(path: &Path, size: u32) -> u32 {
    let video = path.extension().is_some_and(|ext| {
        let ext = ext.to_string_lossy().to_lowercase();
        arke_core::filetype::kind_for_extension(&ext) == arke_core::filetype::FileKind::Video
    });
    if video { 0 } else { size / 4 * 3 }
}

/// Reads an HBITMAP as straight-alpha RGBA.
pub(crate) fn bitmap_pixels(bitmap: HBITMAP) -> Option<Thumbnail> {
    let (width, height, bgra) = bitmap_bgra(bitmap)?;
    Some(Thumbnail {
        width,
        height,
        rgba: bgra_premultiplied_to_rgba(bgra),
    })
}

/// Reads an icon's colour bitmap with its AND mask (`ICONINFO::hbmMask`, set bits are
/// transparent) as straight-alpha RGBA. Icons without an alpha channel (older ones, or a 32-bit
/// bitmap whose alpha was never filled in) are cut out by the mask instead of coming out blank.
pub(crate) fn icon_pixels(color: HBITMAP, mask: HBITMAP) -> Option<Thumbnail> {
    let (width, height, bgra) = bitmap_bgra(color)?;
    let mask = bitmap_bgra(mask).filter(|(w, h, _)| (*w, *h) == (width, height));
    Some(Thumbnail {
        width,
        height,
        rgba: icon_bgra_to_rgba(bgra, mask.as_ref().map(|(_, _, m)| m.as_slice())),
    })
}

/// A bitmap's size and its 32-bit BGRA pixels, top-down.
fn bitmap_bgra(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = BITMAP::default();
    // SAFETY: bm is a correctly sized output buffer.
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            i32::try_from(size_of::<BITMAP>()).unwrap_or_default(),
            Some((&raw mut bm).cast()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        return None;
    }
    let width = bm.bmWidth;
    let height = bm.bmHeight.abs();
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative: top-down row order.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (width * height * 4) as usize];
    // SAFETY: the screen's device context, released below. Not an `Owned`: a DC from GetDC is
    // released with ReleaseDC, not deleted.
    let hdc = unsafe { GetDC(None) };
    // SAFETY: buf holds exactly width*height 32-bit pixels, the format described by info.
    let lines = unsafe {
        GetDIBits(
            hdc,
            bitmap,
            0,
            height as u32,
            Some(buf.as_mut_ptr().cast()),
            &raw mut info,
            DIB_RGB_COLORS,
        )
    };
    // Ignored: nothing to do if releasing fails.
    // SAFETY: hdc came from GetDC above and is released once.
    unsafe { ReleaseDC(None, hdc) };
    (lines != 0).then_some((width as u32, height as u32, buf))
}

/// The shell's pictures (`IShellItemImageFactory`, menu bitmaps) are premultiplied BGRA. One
/// whose alpha channel is missing is opaque.
fn bgra_premultiplied_to_rgba(buf: Vec<u8>) -> Vec<u8> {
    let mut rgba = icon_bgra_to_rgba(buf, None);
    for p in rgba.as_chunks_mut::<4>().0 {
        if p[3] != 0 && p[3] != 255 {
            let a = u16::from(p[3]);
            for c in &mut p[..3] {
                *c = (u16::from(*c) * 255 / a).min(255) as u8;
            }
        }
    }
    rgba
}

/// An icon's colour bitmap (`ICONINFO::hbmColor`) is straight BGRA: its colours are taken as they
/// are (#1093). Without an alpha channel it is opaque, or, with the icon's `mask` (BGRA of its AND
/// mask: white is transparent), opaque where the mask says so.
///
/// The alpha channel counts as missing when it is empty, and also when only a few pixels have
/// any while many more have colour at alpha 0: a type's icon built from an old-style resource
/// can come back with a stray pixel or two of alpha, and trusting that drew the whole icon
/// transparent except for a dot.
fn icon_bgra_to_rgba(mut buf: Vec<u8>, mask: Option<&[u8]>) -> Vec<u8> {
    let (mut with_alpha, mut hidden) = (0usize, 0usize);
    for p in buf.as_chunks::<4>().0 {
        if p[3] != 0 {
            with_alpha += 1;
        } else if p[..3].iter().any(|&c| c != 0) {
            hidden += 1;
        }
    }
    let has_alpha = with_alpha > hidden;
    let mask = mask.filter(|m| m.len() == buf.len());
    for (i, p) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        p.swap(0, 2);
        if has_alpha {
            continue;
        }
        if mask.is_some_and(|m| m[i * 4] != 0) {
            // The mask marks it transparent.
            *p = [0; 4];
        } else {
            p[3] = 255;
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_type_classification() {
        assert!(is_local_drive_type(DRIVE_FIXED));
        assert!(is_local_drive_type(DRIVE_REMOVABLE));
        assert!(is_local_drive_type(DRIVE_RAMDISK));
        // DRIVE_UNKNOWN, DRIVE_NO_ROOT_DIR, DRIVE_REMOTE, DRIVE_CDROM
        for other in [0, 1, 4, 5] {
            assert!(!is_local_drive_type(other), "{other}");
        }
    }

    #[test]
    fn local_disk_detection() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(is_local_disk(Path::new(&format!(r"{system}\Windows"))));
        assert!(!is_local_disk(Path::new(r"\\server\share\a.png")));
        assert!(!is_local_disk(Path::new(r"relative\a.png")));
        assert!(is_fixed_disk(Path::new(&format!(r"{system}\Windows"))));
        assert!(!is_fixed_disk(Path::new(r"\\server\share\a.png")));
    }

    /// An icon from a system library at a list size and at the largest, by index and by resource
    /// id; one that isn't there is `None`.
    #[test]
    fn icons_come_from_a_library_at_the_size_asked() {
        let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
        let shell32 = Path::new(&windir).join(r"System32\shell32.dll");
        let small = resource_icon(&shell32, 3, 20).expect("a folder icon");
        assert_eq!((small.width, small.height), (20, 20));
        let large = resource_icon(&shell32, 3, 256).expect("its largest frame");
        assert_eq!((large.width, large.height), (256, 256));
        assert!(large.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        let imageres = Path::new(&windir).join(r"System32\imageres.dll");
        assert!(resource_icon(&imageres, -3, 48).is_some(), "by resource id");
        assert!(resource_icon(&shell32, 100_000, 48).is_none());
        assert!(resource_icon(Path::new(r"C:\no\such\file.ico"), 0, 48).is_none());
    }

    #[test]
    fn system_icon_for_an_exe() {
        // Reads only the built-in notepad.exe icon.
        let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
        let icon =
            file_icon(&Path::new(&windir).join(r"System32\notepad.exe"), 32).expect("notepad icon");
        assert_eq!((icon.width, icon.height), (32, 32));
        assert_eq!(icon.rgba.len(), 32 * 32 * 4);
        assert!(
            icon.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0),
            "icon is not fully transparent"
        );
    }

    /// The shell's shortcut overlay is the arrow in the bottom-left corner, and drawing it over
    /// an icon changes the corner and nothing in the opposite one.
    #[test]
    fn the_shortcut_arrow_sits_in_the_bottom_left_corner() {
        let arrow = crate::windows::dragimage::link_overlay(64).expect("the shell's link overlay");
        let (w, h) = (arrow.width as usize, arrow.height as usize);
        let alpha = |x: usize, y: usize| arrow.rgba[(y * w + x) * 4 + 3];
        assert!((0..h / 2).all(|y| (w / 2..w).all(|x| alpha(x, y) == 0)));
        assert!((h / 2..h).any(|y| (0..w / 2).any(|x| alpha(x, y) > 0)));

        let mut icon = Thumbnail {
            width: 64,
            height: 64,
            rgba: [200, 30, 30, 255].repeat(64 * 64),
        };
        let before = icon.clone();
        add_link_arrow(&mut icon, 0);
        assert_ne!(icon, before, "the arrow is drawn");
        let corner = |t: &Thumbnail| t.rgba[(5 * 64 + 60) * 4..(5 * 64 + 60) * 4 + 4].to_vec();
        assert_eq!(corner(&icon), corner(&before), "the top right is untouched");
    }

    #[test]
    fn only_links_are_told_to_have_an_arrow() {
        for ext in ["lnk", "LNK", "url", "Url"] {
            assert!(is_link_extension(std::ffi::OsStr::new(ext)), "{ext}");
        }
        for ext in ["exe", "ico", "txt", "lnkx", ""] {
            assert!(!is_link_extension(std::ffi::OsStr::new(ext)), "{ext}");
        }
    }

    fn picture() -> Thumbnail {
        Thumbnail {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 255],
        }
    }

    /// An `.ico` with one `side` px frame, every pixel `rgba`, as a bitmap or a PNG.
    fn ico(side: u8, rgba: [u8; 4], png: bool) -> Vec<u8> {
        let count = usize::from(side) * usize::from(side);
        let frame = if png {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(side.into(), side.into(), image::Rgba(rgba))
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        } else {
            let mut out = Vec::new();
            // BITMAPINFOHEADER; the height counts the AND mask too.
            for v in [40, u32::from(side), u32::from(side) * 2] {
                out.extend(v.to_le_bytes());
            }
            out.extend([1, 0, 32, 0]);
            out.extend([0; 24]);
            let [r, g, b, a] = rgba;
            out.extend([b, g, r, a].repeat(count));
            let mask_row = usize::from(side).div_ceil(32) * 4;
            out.extend(vec![0; mask_row * usize::from(side)]);
            out
        };
        let mut file = vec![0, 0, 1, 0, 1, 0, side, side, 0, 0, 1, 0, 32, 0];
        file.extend(u32::try_from(frame.len()).unwrap().to_le_bytes());
        file.extend(22u32.to_le_bytes());
        file.extend(frame);
        file
    }

    /// #1093: a half-transparent pixel keeps its colour. It came out brighter, which drew a white
    /// edge around icons.
    #[test]
    fn half_transparent_icon_pixels_keep_their_colour() {
        let dir = std::env::temp_dir();
        // As made for the size, and scaled down and up by Windows.
        for (png, px) in [(false, 48), (true, 48), (false, 32), (true, 96)] {
            let name = format!("arke-test-icon-{}-{png}-{px}.ico", std::process::id());
            let path = dir.join(name);
            std::fs::write(&path, ico(48, [100, 60, 20, 128], png)).unwrap();
            let icon = resource_icon(&path, 0, px);
            std::fs::remove_file(&path).unwrap();
            let icon = icon.expect("the icon");
            let middle = icon.rgba.as_chunks::<4>().0[icon.rgba.len() / 8];
            for (got, want) in middle.into_iter().zip([100u8, 60, 20, 128]) {
                assert!(got.abs_diff(want) <= 2, "png {png}, {px} px: {middle:?}");
            }
        }
    }

    #[test]
    fn a_cached_thumbnail_is_used_without_generating() {
        let mut asked = Vec::new();
        let got = cache_first(0, |flags| {
            asked.push(flags);
            Some(picture())
        });
        assert!(got.is_some());
        assert_eq!(asked.len(), 1, "one call, from the cache only");
        assert_eq!(asked[0] & SIIGBF_INCACHEONLY, SIIGBF_INCACHEONLY);
    }

    /// A preview asking for a large picture isn't given the small one a list cached (#1392),
    /// while a list's own size takes what is cached.
    #[test]
    fn a_cached_picture_too_small_for_a_preview_is_made_again() {
        let sized = |side: u32| Thumbnail {
            width: side,
            height: side * 3 / 4,
            rgba: Vec::new(),
        };
        let cached = |flags: SIIGBF| flags.0 & SIIGBF_INCACHEONLY.0 != 0;
        let photo = Path::new(r"C:\a\IMG_1.HEIC");
        let wanted = cached_side_wanted(photo, 1600);
        let mut asked = 0;
        let got = cache_first(wanted, |flags| {
            asked += 1;
            Some(sized(if cached(flags) { 256 } else { 1600 }))
        });
        assert_eq!(got.map(|t| t.width), Some(1600));
        assert_eq!(asked, 2, "the cache, then the provider");
        let big = cache_first(wanted, |_| Some(sized(1280)));
        assert_eq!(big.map(|t| t.width), Some(1280), "a large cached one stays");
        let only = cache_first(wanted, |flags| cached(flags).then(|| sized(256)));
        assert_eq!(only.map(|t| t.width), Some(256), "better than none");

        // A list's, enlarged after small icons had Windows cache a small one (#1377).
        let drawing = Path::new(r"C:\a\logo.eps");
        let wanted = cached_side_wanted(drawing, 512);
        let larger = cache_first(wanted, |flags| {
            Some(sized(if cached(flags) { 96 } else { 512 }))
        });
        assert_eq!(larger.map(|t| t.width), Some(512));
        assert_eq!(
            cache_first(cached_side_wanted(drawing, 96), |flags| {
                assert!(cached(flags), "what is cached is large enough");
                Some(sized(96))
            })
            .map(|t| t.width),
            Some(96)
        );
        assert_eq!(
            cached_side_wanted(Path::new(r"C:\a\clip.mp4"), 1600),
            0,
            "a video's frame is slow to make"
        );
    }

    #[test]
    fn a_cache_miss_falls_back_to_generating() {
        let mut asked = Vec::new();
        let got = cache_first(0, |flags| {
            asked.push(flags);
            (flags.0 & SIIGBF_INCACHEONLY.0 == 0).then(picture)
        });
        assert!(got.is_some());
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0] & SIIGBF_INCACHEONLY, SIIGBF_INCACHEONLY);
        // The second request is today's, unchanged.
        assert_eq!(asked[1], SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT);
    }

    #[test]
    fn no_thumbnail_anywhere_gives_none() {
        let mut calls = 0;
        assert!(
            cache_first(0, |_| {
                calls += 1;
                None
            })
            .is_none()
        );
        assert_eq!(calls, 2);
    }

    #[test]
    fn unpremultiplies_and_swaps_channels() {
        // Premultiplied BGRA (b=50, g=0, r=100, a=128) -> RGBA about (199, 0, 99, 128).
        let out = bgra_premultiplied_to_rgba(vec![50, 0, 100, 128, 0, 0, 0, 0]);
        assert_eq!(&out[..4], &[199, 0, 99, 128]);
        // A bitmap with no alpha at all is opaque.
        let opaque = bgra_premultiplied_to_rgba(vec![1, 2, 3, 0]);
        assert_eq!(opaque, [3, 2, 1, 255]);
    }

    /// An old-style icon: colour at alpha 0 everywhere, cut out by its AND mask.
    #[test]
    fn an_icon_without_alpha_is_cut_out_by_its_mask() {
        // Four pixels of green; the mask (white = transparent) hides the last one.
        let green = [0, 200, 0, 0];
        let color = green.repeat(4);
        let mask = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 0];
        let out = icon_bgra_to_rgba(color, Some(&mask));
        assert_eq!(&out[..4], &[0, 200, 0, 255]);
        assert_eq!(&out[8..12], &[0, 200, 0, 255]);
        assert_eq!(&out[12..], &[0, 0, 0, 0]);
    }

    /// One stray pixel of alpha in an icon whose colour sits at alpha 0 used to hide the rest:
    /// the icon came out as a dot.
    #[test]
    fn a_stray_alpha_pixel_does_not_hide_the_icon() {
        let mut color = [10, 120, 10, 0].repeat(64);
        color[3] = 255;
        let out = icon_bgra_to_rgba(color, None);
        let visible = out
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] == 255)
            .count();
        assert_eq!(visible, 64, "every pixel is drawn");
        // A real alpha channel is still honoured: mostly transparent with a solid shape.
        let mut sparse = [0, 0, 0, 0].repeat(64);
        for p in sparse.as_chunks_mut::<4>().0.iter_mut().take(20) {
            *p = [10, 120, 10, 255];
        }
        let out = icon_bgra_to_rgba(sparse, None);
        let visible = out
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] == 255)
            .count();
        assert_eq!(visible, 20);
    }

    /// An app's icon reference is a file, quoted or not, and an index that may be a resource id;
    /// a comma in a folder's name isn't taken for one (#280).
    #[test]
    fn icon_references_are_split_into_file_and_index() {
        use super::split_icon_reference;
        assert_eq!(
            split_icon_reference(r#""C:\Program Files\App\app.exe",-101"#),
            (r"C:\Program Files\App\app.exe", -101)
        );
        assert_eq!(
            split_icon_reference(r"%SystemRoot%\system32\notepad.exe,0"),
            (r"%SystemRoot%\system32\notepad.exe", 0)
        );
        assert_eq!(
            split_icon_reference(r"C:\Tools\app.exe"),
            (r"C:\Tools\app.exe", 0)
        );
        assert_eq!(
            split_icon_reference(r"C:\a,b\app.exe"),
            (r"C:\a,b\app.exe", 0)
        );
    }

    /// Archives File Explorer opens as compressed folders get no badge: its folder on them says
    /// nothing. Other apps keep theirs.
    #[test]
    fn file_explorer_as_the_app_gives_no_badge() {
        use super::is_file_explorer;
        use std::path::Path;
        assert!(is_file_explorer(Path::new(r"C:\Windows\explorer.exe")));
        assert!(is_file_explorer(Path::new(r"C:\WINDOWS\Explorer.EXE")));
        assert!(!is_file_explorer(Path::new(
            r"C:\Program Files\7-Zip\7zFM.exe"
        )));
        assert!(!is_file_explorer(Path::new(r"C:\Tools\explorer.exe.bak")));
    }

    /// A type nothing is registered for has no badge: not the icon of Windows' "Choose an app"
    /// dialog.
    #[test]
    fn an_unregistered_type_has_no_badge() {
        assert!(super::default_app_icon("arke-test-no-such-type", 16).is_none());
    }

    /// On this machine, whatever opens .zip: when it is File Explorer (Windows' own), no badge.
    #[test]
    fn a_zip_opened_by_file_explorer_has_no_badge() {
        let opener =
            super::association_string("zip", windows::Win32::UI::Shell::ASSOCSTR_APPICONREFERENCE);
        let explorer = opener.as_deref().is_some_and(|r| {
            let (file, _) = super::split_icon_reference(r);
            super::is_file_explorer(std::path::Path::new(&crate::windows::shell_new::expand(
                file,
            )))
        });
        if explorer {
            assert!(super::default_app_icon("zip", 16).is_none());
        }
    }
}
