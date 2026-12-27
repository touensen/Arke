// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! More of what a problem report says about the PC, read only while the report is prepared (the
//! user asked for it): the Windows version in full, the libraries in Arke's process that Microsoft
//! didn't publish, and how the monitors and Arke's window are scaled (#994: at 200% the window
//! looked like an upscaled low-resolution picture, and nothing in the log said why).
//!
//! - Read only; nothing is written or changed, and nothing is kept.
//! - A library's publisher is the company its version information names. Its signature isn't
//!   checked: that can ask the network about revoked certificates, and a report must not wait on
//!   it.
//! - Only file names leave this module, never folders.

use std::path::Path;

use arke_core::wide;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW,
    HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleFileNameExW};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_PER_MONITOR_AWARE,
    DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE, GetAwarenessFromDpiAwarenessContext,
    GetDpiForMonitor, GetDpiForWindow, GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{BOOL, PCWSTR};

use crate::types::{
    DisplayReport, LoadedModule, MonitorReport, WindowDisplay, WindowRef, WindowsEdition,
};

/// Where Windows keeps its own description of itself.
const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// The Windows version in full: product name, release such as "25H2", build and revision.
pub fn edition() -> Option<WindowsEdition> {
    let (_, _, build) = super::windows_version()?;
    let text = |name: &str| {
        super::read_reg_string(HKEY_LOCAL_MACHINE, CURRENT_VERSION, name)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let mut product = text("ProductName").unwrap_or_else(|| "Windows".to_owned());
    // Windows 11 still says "Windows 10" there.
    if build >= 22_000
        && let Some(rest) = product.strip_prefix("Windows 10")
    {
        product = format!("Windows 11{rest}");
    }
    Some(WindowsEdition {
        product,
        release: text("DisplayVersion").or_else(|| text("ReleaseId")),
        build,
        revision: super::read_reg_dword(HKEY_LOCAL_MACHINE, CURRENT_VERSION, "UBR"),
    })
}

/// The libraries loaded in this process whose publisher isn't Microsoft, by file name, each once
/// (Arke's own program left out). Reads each library's version information.
pub fn foreign_modules() -> Vec<LoadedModule> {
    // SAFETY: a pseudo-handle; nothing to close.
    let process = unsafe { GetCurrentProcess() };
    let mut handles = vec![HMODULE::default(); 2048];
    let mut needed = 0u32;
    // SAFETY: handles has room for the size passed; needed is writable.
    let listed = unsafe {
        K32EnumProcessModules(
            process,
            handles.as_mut_ptr(),
            u32::try_from(handles.len() * size_of::<HMODULE>()).unwrap_or(u32::MAX),
            &raw mut needed,
        )
    };
    if !listed.as_bool() {
        return Vec::new();
    }
    handles.truncate((needed as usize / size_of::<HMODULE>()).min(handles.len()));
    let own = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let mut found: Vec<LoadedModule> = Vec::new();
    for module in handles {
        let mut buffer = [0u16; 1024];
        // SAFETY: buffer is writable and its length is passed.
        let len = unsafe { K32GetModuleFileNameExW(Some(process), Some(module), &mut buffer) };
        let path = String::from_utf16_lossy(&buffer[..(len as usize).min(buffer.len())]);
        let path = Path::new(&path);
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let lower = name.to_lowercase();
        if own.as_deref() == Some(lower.as_str())
            || found.iter().any(|m| m.name.to_lowercase() == lower)
        {
            continue;
        }
        let publisher = company_name(path);
        // Some of Windows' own name no company, only themselves (`Microsoft.Internal.*.dll`).
        if publisher.as_deref().map_or_else(
            || lower.starts_with("microsoft."),
            |company| company.to_lowercase().contains("microsoft"),
        ) {
            continue;
        }
        found.push(LoadedModule { name, publisher });
    }
    found.sort_by_key(|m| m.name.to_lowercase());
    found
}

/// `CompanyName` from a file's version resource, in the first language it declares, else US
/// English; `None` when it has none.
fn company_name(path: &Path) -> Option<String> {
    let name: Vec<u16> = wide(path);
    // SAFETY: name is NUL-terminated and valid for the call.
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(name.as_ptr()), None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: name is NUL-terminated; the buffer is as large as the system asked for.
    unsafe { GetFileVersionInfoW(PCWSTR(name.as_ptr()), None, size, data.as_mut_ptr().cast()) }
        .ok()?;
    // A value as UTF-16 units (copied, the buffer has no alignment guarantee); `len` counts
    // characters for strings and bytes for the translation table, so both read `len` units at
    // most and stop at the buffer's end.
    let query = |key: &str| -> Option<Vec<u16>> {
        let key = wide(key);
        let mut value: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: data holds the version resource read above; key is NUL-terminated; the out
        // pointers are valid for the call.
        let found = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                PCWSTR(key.as_ptr()),
                &raw mut value,
                &raw mut len,
            )
        }
        .as_bool();
        if !found || value.is_null() || len == 0 {
            return None;
        }
        let start = value.cast_const().cast::<u8>();
        let base = data.as_ptr();
        // SAFETY: the value VerQueryValueW points to lives inside `data`, so both pointers are in
        // the same allocation.
        let offset = unsafe { start.offset_from(base) };
        let available = data.len().saturating_sub(offset.max(0).cast_unsigned());
        let units = (len as usize).min(available / 2);
        Some(
            (0..units)
                .map(|i| {
                    // SAFETY: `units` stops at the end of `data`, so both bytes are inside it,
                    // read before it's dropped.
                    unsafe { start.wrapping_add(i * 2).cast::<u16>().read_unaligned() }
                })
                .collect(),
        )
    };
    // Pairs of (language, code page), each a u16.
    let block = query(r"\VarFileInfo\Translation")
        .filter(|pair| pair.len() >= 2)
        .map_or_else(
            || "040904B0".to_owned(),
            |pair| format!("{:04X}{:04X}", pair[0], pair[1]),
        );
    let chars = query(&format!(r"\StringFileInfo\{block}\CompanyName"))?;
    let text = String::from_utf16_lossy(&chars);
    Some(text.trim_end_matches('\0').trim().to_owned()).filter(|t| !t.is_empty())
}

/// The monitors with their resolution and scale, how this process and `window` handle scaling,
/// and the size of `window`'s drawing area.
pub fn display(window: Option<WindowRef>) -> DisplayReport {
    let hwnd = window.map(|w| HWND(w.raw() as _));
    // SAFETY: plain call; the context is the calling thread's.
    let process = awareness_name(unsafe { GetThreadDpiAwarenessContext() });
    DisplayReport {
        monitors: monitors(),
        awareness: Some(process),
        window: hwnd.and_then(window_display),
    }
}

/// How a scaling context is called.
fn awareness_name(context: DPI_AWARENESS_CONTEXT) -> &'static str {
    // SAFETY: plain calls on a context the system gave.
    if unsafe { AreDpiAwarenessContextsEqual(context, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .as_bool()
    {
        return "per-monitor v2";
    }
    // SAFETY: as above.
    match unsafe { GetAwarenessFromDpiAwarenessContext(context) } {
        DPI_AWARENESS_PER_MONITOR_AWARE => "per-monitor",
        DPI_AWARENESS_SYSTEM_AWARE => "system",
        DPI_AWARENESS_UNAWARE => "unaware",
        _ => "unknown",
    }
}

/// How `hwnd` is scaled and how large its drawing area is, as Windows has it.
fn window_display(hwnd: HWND) -> Option<WindowDisplay> {
    let mut rect = RECT::default();
    // SAFETY: a stale handle only makes the call fail; rect is writable.
    unsafe { GetClientRect(hwnd, &raw mut rect) }.ok()?;
    // SAFETY: plain call; a stale handle gives 0.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    // SAFETY: plain call; a stale handle gives an invalid context.
    let context = unsafe { GetWindowDpiAwarenessContext(hwnd) };
    Some(WindowDisplay {
        size: (
            u32::try_from(rect.right - rect.left).unwrap_or(0),
            u32::try_from(rect.bottom - rect.top).unwrap_or(0),
        ),
        scale: dpi * 100 / 96,
        awareness: awareness_name(context),
    })
}

/// Every monitor: the resolution it is set to, its scale, and whether it is the main one.
fn monitors() -> Vec<MonitorReport> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `Vec` passed to `EnumDisplayMonitors` below, alive for the call.
        let list = unsafe { &mut *(data.0 as *mut Vec<MonitorReport>) };
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFOEXW>()).unwrap_or(0),
                ..Default::default()
            },
            szDevice: [0; 32],
        };
        // SAFETY: MONITORINFOEXW starts with the MONITORINFO whose size says it is the longer
        // one; `monitor` comes from the enumeration.
        if !unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
            return BOOL(1);
        }
        let (mut dpi, mut dpi_y) = (96, 96);
        // Ignored: when the scale can't be read the monitor counts as unscaled (96).
        // SAFETY: plain out parameters.
        let _ =
            unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut dpi_y) };
        // The resolution the display is set to: the monitor's rectangle is in the units a
        // program that doesn't know about scaling is given, so it isn't used.
        let mut mode = DEVMODEW {
            dmSize: u16::try_from(size_of::<DEVMODEW>()).unwrap_or(0),
            ..Default::default()
        };
        // SAFETY: szDevice is NUL-terminated by the system; mode has its size set.
        let read = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(info.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &raw mut mode,
            )
        }
        .as_bool();
        let rect = info.monitorInfo.rcMonitor;
        let size = if read {
            (mode.dmPelsWidth, mode.dmPelsHeight)
        } else {
            (
                u32::try_from(rect.right - rect.left).unwrap_or(0),
                u32::try_from(rect.bottom - rect.top).unwrap_or(0),
            )
        };
        list.push(MonitorReport {
            size,
            scale: dpi * 100 / 96,
            primary: info.monitorInfo.dwFlags & 1 != 0,
        });
        BOOL(1)
    }
    let mut list: Vec<MonitorReport> = Vec::new();
    // Ignored: `list` holds every monitor the enumeration got to, which is all there is to use.
    // SAFETY: the callback only runs during the call and only touches `list`.
    let _ =
        unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM((&raw mut list) as isize)) };
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This PC's version is told in full, and Arke's process has libraries (the test program's own
    /// is left out); only reads.
    #[test]
    fn the_system_describes_itself() {
        let edition = edition().expect("a Windows version");
        assert!(edition.product.starts_with("Windows"), "{edition:?}");
        assert!(edition.build >= 10_000, "{edition:?}");
        // Whatever is loaded, none of it is Microsoft's by its own account.
        assert!(foreign_modules().iter().all(|m| {
            m.publisher
                .as_deref()
                .is_none_or(|p| !p.to_lowercase().contains("microsoft"))
        }));
        let display = display(None);
        assert!(display.awareness.is_some());
        assert!(display.window.is_none());
    }
}
