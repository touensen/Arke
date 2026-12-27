use std::sync::OnceLock;

use anyhow::Context;
use gpui_util::ResultExt;
use windows::{
    UI::{
        Color,
        ViewManagement::{UIColorType, UISettings},
    },
    // zed#63821: `RtlGetVersion` tells Windows 10 from Windows 11.
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::*, Graphics::Dwm::*, System::LibraryLoader::LoadLibraryA,
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, PCSTR},
};

use crate::*;
use gpui::*;

// zed#63821: Windows 10 top border (version check and inactive border colour).
/// The first Windows 11 build. Windows 11 reports itself as major version 10,
/// so the build number is the only way to tell the two apart.
const WINDOWS_11_BUILD_NUMBER: u32 = 22000;

/// Whether we are running on Windows 10 rather than Windows 11 or newer.
///
/// The two draw the window border differently, which matters for windows that
/// hide the system title bar: see [`WindowsWindowInner::top_border_height`].
pub(crate) fn is_windows_10() -> bool {
    // Arke: from the build read once for the whole crate; 0 is a build that couldn't be read.
    let build = windows_build_number();
    build != 0 && build < WINDOWS_11_BUILD_NUMBER
}

/// Colour of the border Windows 10 draws around an *inactive* window, in
/// premultiplied RGBA components.
///
/// Only the inactive border has to be reproduced. DWM fills the pixel of frame
/// extended into the client area (see
/// `WindowsWindowInner::update_frame_margins`) while the window is active, so
/// the active border - accent colour included - comes from the system itself.
/// It leaves that pixel alone once the window goes inactive, and this goes
/// there instead.
///
/// Measured off the frame DWM draws for a stock window on Windows 10 build
/// 19045, by sampling the border over five backdrop greys and solving
/// `observed = premultiplied + (1 - alpha) * backdrop`: 43 over black through
/// 170 over white, giving RGB(86, 86, 86) at 50% alpha with residuals under
/// 0.3. It agrees with the value derived independently in the Handmade Network
/// write-up of this same problem.
const INACTIVE_BORDER_PREMULTIPLIED: [u8; 4] = [43, 43, 43, 128];

/// [`INACTIVE_BORDER_PREMULTIPLIED`] in the form the renderer wants.
pub(crate) fn top_border_color() -> [f32; 4] {
    INACTIVE_BORDER_PREMULTIPLIED.map(|component| component as f32 / 255.0)
}

pub(crate) trait HiLoWord {
    fn hiword(&self) -> u16;
    fn loword(&self) -> u16;
    fn signed_hiword(&self) -> i16;
    fn signed_loword(&self) -> i16;
}

impl HiLoWord for WPARAM {
    fn hiword(&self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    fn loword(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    fn signed_hiword(&self) -> i16 {
        ((self.0 >> 16) & 0xFFFF) as i16
    }

    fn signed_loword(&self) -> i16 {
        (self.0 & 0xFFFF) as i16
    }
}

impl HiLoWord for LPARAM {
    fn hiword(&self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    fn loword(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    fn signed_hiword(&self) -> i16 {
        ((self.0 >> 16) & 0xFFFF) as i16
    }

    fn signed_loword(&self) -> i16 {
        (self.0 & 0xFFFF) as i16
    }
}

pub(crate) unsafe fn get_window_long(hwnd: HWND, nindex: WINDOW_LONG_PTR_INDEX) -> isize {
    #[cfg(target_pointer_width = "64")]
    unsafe {
        GetWindowLongPtrW(hwnd, nindex)
    }
    #[cfg(target_pointer_width = "32")]
    unsafe {
        GetWindowLongW(hwnd, nindex) as isize
    }
}

pub(crate) unsafe fn set_window_long(
    hwnd: HWND,
    nindex: WINDOW_LONG_PTR_INDEX,
    dwnewlong: isize,
) -> isize {
    #[cfg(target_pointer_width = "64")]
    unsafe {
        SetWindowLongPtrW(hwnd, nindex, dwnewlong)
    }
    #[cfg(target_pointer_width = "32")]
    unsafe {
        SetWindowLongW(hwnd, nindex, dwnewlong as i32) as isize
    }
}

pub(crate) fn windows_credentials_target_name(url: &str) -> String {
    format!("zed:url={}", url)
}

pub(crate) fn load_cursor(style: CursorStyle) -> Option<HCURSOR> {
    static ARROW: OnceLock<SafeCursor> = OnceLock::new();
    static IBEAM: OnceLock<SafeCursor> = OnceLock::new();
    static CROSS: OnceLock<SafeCursor> = OnceLock::new();
    static HAND: OnceLock<SafeCursor> = OnceLock::new();
    static SIZEWE: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENS: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENWSE: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENESW: OnceLock<SafeCursor> = OnceLock::new();
    static NO: OnceLock<SafeCursor> = OnceLock::new();
    let (lock, name) = match style {
        CursorStyle::IBeam | CursorStyle::IBeamCursorForVerticalLayout => (&IBEAM, IDC_IBEAM),
        CursorStyle::Crosshair => (&CROSS, IDC_CROSS),
        CursorStyle::PointingHand | CursorStyle::DragLink => (&HAND, IDC_HAND),
        CursorStyle::ResizeLeft
        | CursorStyle::ResizeRight
        | CursorStyle::ResizeLeftRight
        | CursorStyle::ResizeColumn => (&SIZEWE, IDC_SIZEWE),
        CursorStyle::ResizeUp
        | CursorStyle::ResizeDown
        | CursorStyle::ResizeUpDown
        | CursorStyle::ResizeRow => (&SIZENS, IDC_SIZENS),
        CursorStyle::ResizeUpLeftDownRight => (&SIZENWSE, IDC_SIZENWSE),
        CursorStyle::ResizeUpRightDownLeft => (&SIZENESW, IDC_SIZENESW),
        CursorStyle::OperationNotAllowed => (&NO, IDC_NO),
        _ => (&ARROW, IDC_ARROW),
    };
    Some(
        *(*lock.get_or_init(|| {
            HCURSOR(
                unsafe { LoadImageW(None, name, IMAGE_CURSOR, 0, 0, LR_DEFAULTSIZE | LR_SHARED) }
                    .log_err()
                    .unwrap_or_default()
                    .0,
            )
            .into()
        })),
    )
}

/// This function is used to configure the dark mode for the window built-in title bar.
///
/// zed#63821: `force_dark_frame` overrides `appearance` and is set for windows
/// that hide their title bar on Windows 10: nothing of the frame is visible
/// there except the border, and DWM renders the border of a frame-extended
/// window pure white under the light theme. Asking for a dark frame is what
/// makes that border visible again; see `WindowsWindowInner::update_frame_margins`.
pub(crate) fn configure_dwm_dark_mode(
    hwnd: HWND,
    appearance: WindowAppearance,
    force_dark_frame: bool,
) {
    let dark_mode_enabled: BOOL = if force_dark_frame {
        true.into()
    } else {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => true.into(),
            WindowAppearance::Light | WindowAppearance::VibrantLight => false.into(),
        }
    };
    // Arke: the attribute differs by build, and a build that has none answers with an invalid
    // parameter error, which was logged for every window that opened (#909).
    let Some(attribute) = dark_mode_attribute(windows_build_number()) else {
        return;
    };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attribute,
            &dark_mode_enabled as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        )
        .log_err();
    }
}

/// Arke: the first build whose `DWMWA_USE_IMMERSIVE_DARK_MODE` is attribute 20 (Windows 10 20H1).
const DARK_MODE_ATTRIBUTE_20_BUILD: u32 = 18985;
/// Arke: the first build with a dark frame at all (Windows 10 1809), where it is attribute 19.
const DARK_MODE_ATTRIBUTE_19_BUILD: u32 = 17763;

/// Arke: the attribute that asks DWM for a dark window frame on `build`, or `None` for a build
/// that cannot (Windows 10 before 1809), where asking only fails.
fn dark_mode_attribute(build: u32) -> Option<DWMWINDOWATTRIBUTE> {
    if build >= DARK_MODE_ATTRIBUTE_20_BUILD {
        Some(DWMWA_USE_IMMERSIVE_DARK_MODE)
    } else if build >= DARK_MODE_ATTRIBUTE_19_BUILD {
        // `DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1`, not in the windows crate.
        Some(DWMWINDOWATTRIBUTE(19))
    } else {
        None
    }
}

/// Arke (#1868): whether `build` keeps the mouse from the frame around a window made with
/// `WS_EX_NOREDIRECTIONBITMAP`. On Windows 10 1809 (17763) input there goes to whatever is behind
/// the window, though `WindowFromPoint` and `WM_NCHITTEST` answer for the window: none of the
/// edges outside its client area resized it. Made with a redirection bitmap, under what
/// DirectComposition draws, all of them do. 1903 (18362) is the first build after it.
pub(crate) const fn frame_needs_redirection_bitmap(build: u32) -> bool {
    build != 0 && build < 18362
}

/// Arke: the Windows build number, read once. 0 when it can't be read.
pub(crate) fn windows_build_number() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut version = unsafe { std::mem::zeroed() };
        let status = unsafe { RtlGetVersion(&mut version) };
        if status.is_ok() {
            version.dwBuildNumber
        } else {
            0
        }
    })
}

#[cfg(test)]
mod dark_mode_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn dark_mode_attribute_follows_the_build() {
        assert_eq!(dark_mode_attribute(0), None);
        assert_eq!(dark_mode_attribute(17134), None);
        assert_eq!(dark_mode_attribute(17763), Some(DWMWINDOWATTRIBUTE(19)));
        assert_eq!(dark_mode_attribute(18362), Some(DWMWINDOWATTRIBUTE(19)));
        assert_eq!(dark_mode_attribute(18985), Some(DWMWA_USE_IMMERSIVE_DARK_MODE));
        assert_eq!(dark_mode_attribute(26100), Some(DWMWA_USE_IMMERSIVE_DARK_MODE));
    }

    #[test]
    fn only_1809_needs_a_redirection_bitmap_for_its_frame() {
        assert!(frame_needs_redirection_bitmap(17763));
        for build in [0, 18362, 19045, 22631, 26100] {
            assert!(!frame_needs_redirection_bitmap(build), "{build}");
        }
    }
}

#[inline]
pub(crate) fn logical_point(x: f32, y: f32, scale_factor: f32) -> Point<Pixels> {
    Point {
        x: px(x / scale_factor),
        y: px(y / scale_factor),
    }
}

// https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/apply-windows-themes
#[inline]
pub(crate) fn system_appearance() -> Result<WindowAppearance> {
    let ui_settings = UISettings::new()?;
    let foreground_color = ui_settings.GetColorValue(UIColorType::Foreground)?;
    // If the foreground is light, then is_color_light will evaluate to true,
    // meaning Dark mode is enabled.
    if is_color_light(&foreground_color) {
        Ok(WindowAppearance::Dark)
    } else {
        Ok(WindowAppearance::Light)
    }
}

#[inline(always)]
fn is_color_light(color: &Color) -> bool {
    ((5 * color.G as u32) + (2 * color.R as u32) + color.B as u32) > (8 * 128)
}

pub(crate) fn with_dll_library<R, F>(dll_name: PCSTR, f: F) -> Result<R>
where
    F: FnOnce(HMODULE) -> Result<R>,
{
    let library = unsafe {
        LoadLibraryA(dll_name).with_context(|| format!("Loading dll: {}", dll_name.display()))?
    };
    let result = f(library);
    unsafe {
        FreeLibrary(library)
            .with_context(|| format!("Freeing dll: {}", dll_name.display()))
            .log_err();
    }
    result
}
