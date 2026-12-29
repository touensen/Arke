// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Windows layer: Win32, COM and WinRT behind the neutral types of the crate root. Each
//! module wraps one part of the system (the Recycle Bin, the shell's menus, network shares...);
//! the plain system queries are here.

pub mod app_id;
pub mod assoc;
pub(crate) mod bin_evict;
pub(crate) mod bin_usage;
pub mod bitlocker;
pub mod cloud;
pub mod devnotify;
pub mod diagnostics;
pub mod disk_seeks;
pub mod dll;
pub mod dragimage;
pub mod drive_look;
pub mod e_hook;
pub mod eject;
pub mod elevation;
pub(crate) mod env_sync;
pub mod external_pipe;
pub mod fast_copy;
pub(crate) mod fast_move;
pub mod fast_recycle;
pub mod fileops;
pub mod folder_access;
pub mod folder_visit;
pub mod fonts;
pub mod hotkey;
pub mod http;
pub mod icons;
pub(crate) mod inuse;
pub mod jumplist;
pub mod long_path;
pub mod media_info;
pub(crate) mod memory;
pub mod menu;
pub mod menu_parts;
pub mod net;
pub mod network_share;
pub mod open_together;
pub mod open_with;
pub mod open_with_launcher;
pub mod openinfolder;
pub mod optical;
pub mod overlays;
pub mod own_exe;
pub mod packaged;
pub mod pdf;
pub mod photo_viewer;
pub mod picker;
pub(crate) mod power;
pub mod process;
pub mod program_drop;
pub mod program_version;
pub(crate) mod purge;
pub mod quick_access;
pub mod recycle;
pub mod redirection_guard;
mod reg_watch;
pub mod registry;
pub mod run_command;
pub mod share;
pub mod shell_drop;
pub mod shell_new;
pub mod shell_notify;
pub(crate) mod stuck_io;
pub mod system_icons;
pub mod system_report;
pub mod tag_mark;
pub mod takeover;
pub mod taskbar_progress;
pub mod text;
pub mod to_explorer;
pub mod tray;
pub mod video;
pub mod viewsite;
pub mod virtual_desktop;
pub mod virtual_drop;

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::wide;
use windows::Win32::Globalization::{
    GetUserDefaultLocaleName, GetUserDefaultUILanguage, LCIDToLocaleName,
};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, QueryDosDeviceW};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::core::PCWSTR;

use crate::locale::display_locale_for;
pub use crate::locale::text_locale;
use crate::types::WindowRef;

/// `GetDriveTypeW`: a fixed disk.
const DRIVE_FIXED: u32 = 3;
/// `GetDriveTypeW`: a network drive that is connected.
const DRIVE_REMOTE: u32 = 4;

/// Lowers this thread's I/O, CPU and memory priority so index builds don't compete for the disk.
pub fn lower_io_priority() {
    use windows::Win32::System::Threading::THREAD_PRIORITY_LOWEST;
    // Background mode lowers I/O and memory priority only, so CPU is lowered separately; EcoQoS
    // keeps the thread on efficiency cores. Each is a hint: the index builds either way.
    // SAFETY: GetCurrentThread returns a pseudo handle that needs no closing.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: thread is this thread's pseudo handle; only this thread changes.
    if let Err(err) = unsafe { SetThreadPriority(thread, THREAD_MODE_BACKGROUND_BEGIN) } {
        log::debug!("could not lower I/O priority: {err}");
    }
    // SAFETY: as above.
    if let Err(err) = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_LOWEST) } {
        log::debug!("could not lower CPU priority: {err}");
    }
    if let Err(err) = set_thread_ecoqos(true) {
        log::debug!("could not turn on EcoQoS: {err}");
    }
}

/// Takes this thread out of EcoQoS, which the whole process is in while Arke waits in the
/// background (`process::set_background_priority`): for a thread that other programs wait on, which
/// sleeps until they ask and must answer at once then. A hint; `who` names the thread in the log
/// line when Windows turns it down.
pub(crate) fn opt_out_of_ecoqos(who: &str) {
    if let Err(err) = set_thread_ecoqos(false) {
        log::debug!("{who}: could not opt out of EcoQoS: {err}");
    }
}

/// This thread in EcoQoS (`on`), or explicitly not, whatever the process asks for: the control bit
/// set, with the state bit set or clear.
fn set_thread_ecoqos(on: bool) -> windows::core::Result<()> {
    use windows::Win32::System::Threading::{
        SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
        ThreadPowerThrottling,
    };
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if on {
            THREAD_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    // SAFETY: a pseudo handle for this thread, which needs no closing.
    let me = unsafe { GetCurrentThread() };
    // SAFETY: only this thread changes; state is a valid THREAD_POWER_THROTTLING_STATE of the
    // size passed.
    unsafe {
        SetThreadInformation(
            me,
            ThreadPowerThrottling,
            (&raw const state).cast(),
            u32::try_from(size_of::<THREAD_POWER_THROTTLING_STATE>()).unwrap_or(12),
        )
    }
}

/// Whether heavy background work (rebuilding the search index) is OK now: memory isn't low and
/// Windows isn't saving energy (`windows/power.rs`). Cheap system query; called from a background
/// thread.
pub fn background_work_ok() -> bool {
    use windows::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };
    // Created once and kept; the system picks the threshold.
    static LOW_MEMORY: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();
    let handle = *LOW_MEMORY.get_or_init(|| {
        // SAFETY: creates a system memory notification; the handle lives until the process exits.
        unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) }
            .ok()
            .map(|h| h.0 as isize)
    });
    if let Some(handle) = handle {
        let mut low = windows::core::BOOL::from(false);
        // SAFETY: handle is the notification created above and still open; low is an out param.
        let asked = unsafe {
            QueryMemoryResourceNotification(
                windows::Win32::Foundation::HANDLE(handle as *mut core::ffi::c_void),
                &raw mut low,
            )
        };
        if asked.is_ok() && low.as_bool() {
            return false;
        }
    }
    !crate::windows::power::saving_energy()
}

/// Why [`run_elevated`] did not get an exit code.
#[derive(Debug, thiserror::Error)]
pub enum ElevateError {
    /// The program could not be started, including a declined UAC prompt.
    #[error("{}", .0.message())]
    Launch(#[from] windows::core::Error),
    /// Windows started it but returned no process handle.
    #[error("no process")]
    NoProcess,
    /// It did not exit within two minutes.
    #[error("timed out")]
    TimedOut,
}

impl ElevateError {
    /// Whether the approval prompt was answered with "No" or closed.
    pub fn declined(&self) -> bool {
        use windows::Win32::Foundation::ERROR_CANCELLED;
        matches!(self, Self::Launch(err) if err.code() == ERROR_CANCELLED.to_hresult())
    }
}

/// Runs `exe` elevated (UAC prompt) and waits for it to exit.
/// Returns the exit code; a cancelled prompt is `Err`. Call from a background thread.
pub fn run_elevated(exe: &Path, args: &str) -> Result<u32, ElevateError> {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::SEE_MASK_NOCLOSEPROCESS;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::Owned;
    debug_assert!(!arke_core::fs::is_ui_thread());
    let verb = wide("runas");
    let file = wide(exe.as_os_str());
    let params = wide(args);
    // SAFETY: initializes STA on this background thread; ShellExecuteEx needs COM.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info stay valid for the call.
    let started = unsafe { ShellExecuteExW(&raw mut info) };
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    started?;
    // SAFETY: ShellExecuteExW handed this process handle to us (NOCLOSEPROCESS); Owned closes it
    // once, on every path out of here. An invalid one is not closed.
    let process = unsafe { Owned::new(info.hProcess) };
    if process.is_invalid() {
        return Err(ElevateError::NoProcess);
    }
    // SAFETY: process is a valid process handle, open until it drops.
    let waited = unsafe { WaitForSingleObject(*process, 120_000) };
    let mut code = 1u32;
    // SAFETY: as above; code is a valid out pointer.
    let ok =
        waited == WAIT_OBJECT_0 && unsafe { GetExitCodeProcess(*process, &raw mut code) }.is_ok();
    ok.then_some(code).ok_or(ElevateError::TimedOut)
}

/// Whether Windows animation effects are on (Settings > Accessibility > Visual effects).
/// Assumes on if the query fails. Reads one system parameter, fine on the UI thread.
pub fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows::core::BOOL::from(true);
    // SAFETY: on is a correctly sized out param.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_err() || on.as_bool()
}

/// Whether Windows moves the pointer to a dialog's default button as it opens (Control Panel >
/// Mouse > Pointer Options > "Automatically move pointer to the default button in a dialog box";
/// `SPI_GETSNAPTODEFBUTTON`). Off if the query fails. Reads one system parameter, fine on the UI
/// thread; ask it each time, the user can change it while Arke runs.
pub fn snap_to_default_button() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETSNAPTODEFBUTTON, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows::core::BOOL::from(false);
    // SAFETY: on is a correctly sized out param.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETSNAPTODEFBUTTON,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_ok() && on.as_bool()
}

/// How many `ScrollDelta::Lines` GPUI reports for one wheel notch: Windows' "lines per notch"
/// setting (`SPI_GETWHEELSCROLLLINES`, 3 by default), which GPUI multiplies a wheel delta by, as
/// it is: a page at a time (`u32::MAX`) is that many lines a notch there too, so dividing by the
/// same value gives notches back whatever the setting. None at all (0) makes every wheel event 0
/// lines, which any divisor leaves at 0. A failed query counts as 3, the default. Asked each time:
/// the user can change it while Arke runs. Reads one system parameter, fine on the UI thread.
pub fn wheel_lines_per_notch() -> f32 {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut lines = 0u32;
    // SAFETY: lines is a correctly sized out param.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&raw mut lines).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if asked.is_err() {
        3.
    } else {
        lines.max(1) as f32
    }
}

/// Puts the pointer at (`x`, `y`) on the screen, in physical pixels. A failure (a locked desktop)
/// is ignored: the pointer just stays where it is.
pub fn move_cursor_to(x: i32, y: i32) {
    // SAFETY: no pointers; the call only moves the cursor.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y) };
}

/// Plays Windows' default sound ("Default Beep" in the sound scheme), as lists do for a key that
/// matches nothing. Windows queues it and returns at once, so it is fine on the UI thread; a
/// failure (no sound device) is silence, as everywhere else.
pub fn beep() {
    use windows::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows::Win32::UI::WindowsAndMessaging::MB_OK;
    // SAFETY: no pointers; the call only queues a sound.
    let _ = unsafe { MessageBeep(MB_OK) };
}

/// The system double-click time (Settings > Bluetooth & devices > Mouse); 500 ms by default.
pub fn double_click_time() -> std::time::Duration {
    // SAFETY: no arguments, no side effects.
    let ms = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
    std::time::Duration::from_millis(u64::from(if ms == 0 { 500 } else { ms }))
}

/// How long the pointer must rest on an item to select it in single-click mode (Settings >
/// Mouse; `SPI_GETMOUSEHOVERTIME`, 400 ms by default). Reads one system parameter, fine on the
/// UI thread.
pub fn mouse_hover_time() -> std::time::Duration {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETMOUSEHOVERTIME, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut ms = 0u32;
    // SAFETY: ms is a correctly sized out param.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEHOVERTIME,
            0,
            Some((&raw mut ms).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    std::time::Duration::from_millis(if asked.is_err() || ms == 0 {
        400
    } else {
        u64::from(ms)
    })
}

/// Windows accent color as 0xRRGGBB, as Settings shows it. One registry value, so cheap enough for
/// the UI thread. DWM's own color is only the fallback: it is the accent blended for window
/// frames, far darker with some accents (#958).
pub fn system_accent() -> Option<u32> {
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    const DWM: &str = r"Software\Microsoft\Windows\DWM";
    if let Some(abgr) = read_reg_dword(HKEY_CURRENT_USER, DWM, "AccentColor") {
        return Some(rgb_of_abgr(abgr));
    }
    let mut color = 0u32;
    let mut opaque = windows::core::BOOL::default();
    // SAFETY: both are correctly sized out params.
    unsafe { DwmGetColorizationColor(&raw mut color, &raw mut opaque) }.ok()?;
    Some(color & 0x00ff_ffff)
}

/// "Text size" in Windows' accessibility settings, in percent (100 to 225; 100 until it is moved).
pub fn system_text_size() -> u32 {
    read_reg_dword(
        windows::Win32::System::Registry::HKEY_CURRENT_USER,
        r"Software\Microsoft\Accessibility",
        "TextScaleFactor",
    )
    .unwrap_or(100)
}

/// `0xAABBGGRR`, as Windows stores a color, as 0xRRGGBB.
const fn rgb_of_abgr(abgr: u32) -> u32 {
    let [red, green, blue, _alpha] = abgr.to_le_bytes();
    u32::from_be_bytes([0, red, green, blue])
}

/// Sets a dark or light window frame (title bar, Mica). Needed when the app theme differs from
/// the system's, otherwise Mica keeps the system color and looks washed out. Per window only.
pub fn set_dark_frame(window: WindowRef, dark: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let hwnd = window.raw();
    let value = windows::core::BOOL::from(dark);
    // SAFETY: hwnd is Arke's own live window; value is valid and correctly sized for the call.
    let set = unsafe {
        DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const value).cast(),
            u32::try_from(size_of::<windows::core::BOOL>()).unwrap_or(4),
        )
    };
    // The frame then keeps the system's color; logged, as it explains a washed-out title bar.
    if let Err(err) = set {
        log::debug!("could not set a dark ({dark}) window frame: {err}");
    }
}

/// Windows version (major, minor, build). RtlGetVersion ignores the compatibility manifest.
pub fn windows_version() -> Option<(u32, u32, u32)> {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(size_of::<OSVERSIONINFOW>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: info has its size set and is a valid out pointer.
    let status = unsafe { RtlGetVersion(&raw mut info) };
    status
        .is_ok()
        .then_some((info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber))
}

/// The oldest Windows build Arke is made for: Windows 10 version 1809, which the installer asks
/// for too (`MinVersion` in installer/arke.iss).
const OLDEST_BUILD: u32 = 17763;

/// Whether this Windows is older than Arke is made for and lacks what its windows need, so that
/// opening one would end the program (#2352: Windows Server 2016). The portable exe has no
/// installer in front of it that says so. A build in between that has it is let through.
pub fn too_old_for_windows() -> bool {
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory5,
    };
    if windows_version().is_none_or(|(_, _, build)| build >= OLDEST_BUILD) {
        return false;
    }
    // SAFETY: a plain creation call. The factory is the one the text system asks for as it starts.
    let factory = unsafe { DWriteCreateFactory::<IDWriteFactory5>(DWRITE_FACTORY_TYPE_SHARED) };
    factory.is_err()
}

/// The HTTP transport WebDAV uses: WinHTTP. `None` when it can't be had (logged): without
/// winhttp.dll (a stripped Windows) opening it would be a failed delayed load.
pub fn webdav_transport() -> Option<Arc<dyn arke_remote::dav::Transport>> {
    match dll::system_dll("winhttp.dll").then(arke_remote::http::WinHttp::new) {
        Some(Ok(http)) => Some(Arc::new(http)),
        Some(Err(err)) => {
            log::error!("WinHTTP unavailable, WebDAV disabled: {err}");
            None
        }
        None => None,
    }
}

/// Whether a program has the file open: opening it without sharing then fails.
pub fn file_in_use(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .is_err()
}

/// Sets all of a file's times to `when`, the creation time included (tests).
#[cfg(any(test, feature = "test-support"))]
pub fn set_file_times(path: &Path, when: std::time::SystemTime) -> std::io::Result<()> {
    use std::os::windows::fs::FileTimesExt as _;
    let file = std::fs::File::options().write(true).open(path)?;
    let times = std::fs::FileTimes::new()
        .set_accessed(when)
        .set_modified(when)
        .set_created(when);
    file.set_times(times)
}

/// Whether Windows is shutting down or restarting.
pub fn shutting_down() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
    // SAFETY: no arguments to get wrong; it only reads a system flag.
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

/// Whether Windows says the connection costs by the byte, roams or is over its limit (Settings >
/// Network > "Metered connection").
pub fn connection_metered() -> bool {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};
    let Ok(cost) = NetworkInformation::GetInternetConnectionProfile()
        .and_then(|profile| profile.GetConnectionCost())
    else {
        return false;
    };
    matches!(
        cost.NetworkCostType(),
        Ok(NetworkCostType::Fixed | NetworkCostType::Variable)
    ) || cost.Roaming().unwrap_or(false)
        || cost.OverDataLimit().unwrap_or(false)
}

/// This process's command line as the system passed it, before it was split into arguments.
pub fn raw_command_line() -> String {
    // SAFETY: GetCommandLineW returns this process's command line, valid for its life.
    let line = unsafe { windows::Win32::System::Environment::GetCommandLineW() };
    // SAFETY: as above, a NUL-terminated string that stays valid.
    unsafe { line.to_string() }.unwrap_or_default()
}

/// The class of Arke's normal windows (`third_party/gpui-pre-windows`).
const WINDOW_CLASS: &str = "ArkeWindow";

/// This process's `ArkeWindow`s (their HWNDs), front to back.
pub fn windows_front_to_back() -> Vec<isize> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY: hwnd comes from EnumWindows; pid is a valid out pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        if pid != std::process::id() {
            return BOOL(1);
        }
        let mut class = [0u16; 64];
        // SAFETY: hwnd comes from EnumWindows; class is writable for its length.
        let len = unsafe { GetClassNameW(hwnd, &mut class) };
        let ours = usize::try_from(len)
            .ok()
            .and_then(|len| class.get(..len))
            .is_some_and(|name| String::from_utf16_lossy(name) == WINDOW_CLASS);
        if ours {
            // SAFETY: lparam is the &mut Vec passed below, valid until EnumWindows returns.
            let found = unsafe { &mut *(lparam.0 as *mut Vec<isize>) };
            found.push(hwnd.0 as isize);
        }
        BOOL(1)
    }

    let mut found: Vec<isize> = Vec::new();
    // Ignored: `each` never stops the enumeration, so a failure is the system's, and the windows
    // found until then are still the best answer.
    // SAFETY: the callback only uses the address of `found` while EnumWindows runs.
    let _ = unsafe { EnumWindows(Some(each), LPARAM((&raw mut found) as isize)) };
    found
}

/// `s` as UTF-16 units, exactly (an unpaired surrogate stays as it is).
pub fn os_str_to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().collect()
}

/// The OS string `units` ([`os_str_to_wide`]) stand for.
pub fn os_string_from_wide(units: &[u16]) -> std::ffi::OsString {
    use std::os::windows::ffi::OsStringExt as _;
    std::ffi::OsString::from_wide(units)
}

/// Windows 11 (build 22000+), which Mica needs. RtlGetVersion ignores the compatibility manifest.
pub fn supports_mica() -> bool {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(size_of::<OSVERSIONINFOW>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: info has its size set and is a valid out pointer.
    let status = unsafe { RtlGetVersion(&raw mut info) };
    status.is_ok() && info.dwMajorVersion >= 10 && info.dwBuildNumber >= 22000
}

/// UI language: `ARKE_LANG` wins, otherwise Windows' display language, as one of the languages of
/// `arke_lang` (`locale::display_locale_for`), English for any other.
pub fn ui_locale() -> String {
    if let Ok(lang) = std::env::var("ARKE_LANG") {
        return lang;
    }
    system_locale().to_owned()
}

/// The language Windows itself is shown in, or English when Arke has no translation for it,
/// ignoring `ARKE_LANG` and the Language setting. Not the regional format: an English Windows with
/// German dates is English (#1076).
pub(crate) fn system_locale() -> &'static str {
    system_display_locale().unwrap_or("en")
}

/// The user's locale name as Windows reports it (`zh-HK`, `en-US`), empty if it can't be read.
pub fn user_locale_name() -> String {
    let mut buf = [0u16; 85];
    // SAFETY: buf is a valid out buffer (LOCALE_NAME_MAX_LENGTH = 85).
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    usize::try_from(len)
        .ok()
        .filter(|&n| n > 0)
        .map_or_default(|n| String::from_utf16_lossy(&buf[..n - 1]))
}

/// The language Windows shows its own texts in (File Explorer's type names), as one of Arke's
/// locales; `None` when Arke has no translation for it. Not the regional format
/// ([`user_locale_name`]).
pub fn system_display_locale() -> Option<&'static str> {
    let mut buf = [0u16; 85];
    // SAFETY: no arguments.
    let lcid = u32::from(unsafe { GetUserDefaultUILanguage() });
    // SAFETY: buf is a valid out buffer (LOCALE_NAME_MAX_LENGTH = 85).
    let len = unsafe { LCIDToLocaleName(lcid, Some(&mut buf), 0) };
    let len = usize::try_from(len).ok().filter(|&n| n > 0)?;
    display_locale_for(&String::from_utf16_lossy(&buf[..len - 1]))
}

/// The temp folder under its long name. Some machines (CI runners) report it as 8.3 short names
/// (`C:\Users\RUNNER~1\...`) while the shell hands back long paths, so tests that compare paths
/// returned by the shell must start from this.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn long_temp_dir() -> PathBuf {
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    let short = std::env::temp_dir();
    let wide = windows::core::HSTRING::from(short.as_os_str());
    let mut buf = vec![0u16; 32_768];
    // SAFETY: `wide` is a NUL-terminated path and `buf` is a writable buffer of its full length.
    let len = unsafe { GetLongPathNameW(&wide, Some(&mut buf)) } as usize;
    if len == 0 || len > buf.len() {
        return short;
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..len]))
}

/// A new folder under [`long_temp_dir`], named from `prefix`, deleted when dropped (also when a
/// test panics).
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::unwrap_used,
    reason = "tests only: a temp folder that can't be made stops the test"
)]
pub fn long_tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(long_temp_dir())
        .unwrap()
}

/// The device behind a drive letter (`\Device\Floppy0`, `\Device\HarddiskVolume3`...), from the
/// DOS device table only: no drive is touched. A `subst` drive maps to `\??\` plus its folder.
pub fn dos_device(letter: char) -> Option<String> {
    let name = wide(format!("{letter}:"));
    let mut buf = [0u16; 512];
    // SAFETY: name is NUL-terminated; buf outlives the call and its length is passed.
    let len = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut buf)) } as usize;
    // The result is a list of NUL-terminated strings; the first is the current mapping.
    let first = buf.get(..len)?.split(|&c| c == 0).next()?;
    (!first.is_empty()).then(|| String::from_utf16_lossy(first))
}

/// The drives to list, a bit per letter (A: first): every drive but those the policy "Hide these
/// specified drives in My Computer" (`NoDrives`) hides, as in File Explorer (#1088). Their folders
/// still open when asked for. A mapped drive Windows remembers but hasn't connected is listed too
/// (#1972). Only what Windows has on record is read, no drive and no server.
pub fn listed_drives() -> u32 {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    // An unconnected drive has no letter among the logical drives: only this account's own record
    // of it says that it is there.
    let remembered = letter_mask(&reg_subkeys(HKEY_CURRENT_USER, net::REMEMBERED_DRIVES));
    with_a_root(
        shown_letters(remembered),
        recorded_drive_type,
        net::remembered_unconnected,
    )
}

/// The letters in use and those of `more`, a bit per letter, without the ones the policy
/// `NoDrives` hides.
fn shown_letters(more: u32) -> u32 {
    use windows::Win32::UI::Shell::{REST_NODRIVES, SHRestricted};
    // SAFETY: no arguments; reads the current drive letter bitmask.
    let drives = unsafe { GetLogicalDrives() };
    // SAFETY: plain query; the shell reads the policy, the machine's before the user's.
    (drives | more) & !unsafe { SHRestricted(REST_NODRIVES) }
}

/// The `GetDriveTypeW` number of drive `letter`: what Windows recorded, no disk access.
fn recorded_drive_type(letter: char) -> u32 {
    let root = wide(format!("{letter}:\\"));
    // SAFETY: root is a NUL-terminated "X:\" wide string; reads the recorded drive type only.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }
}

/// The drive letters among `names` (either case), a bit per letter; any other name is skipped.
fn letter_mask(names: &[String]) -> u32 {
    names
        .iter()
        .filter_map(|name| match name.as_bytes() {
            [letter] if letter.is_ascii_alphabetic() => Some(letter.to_ascii_uppercase() - b'A'),
            _ => None,
        })
        .fold(0u32, |mask, bit| mask | (1 << bit))
}

/// The letters in use whose recorded drive type is `kind`, as roots (`C:\`). Such a drive has a
/// root, so nothing else needs to be asked about it.
fn roots_of_type(kind: u32) -> Vec<PathBuf> {
    devnotify::letters(shown_letters(0))
        .filter(|&letter| recorded_drive_type(letter) == kind)
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .collect()
}

/// `GetDriveTypeW`: the type can't be determined.
const DRIVE_UNKNOWN: u32 = 0;
/// `GetDriveTypeW`: the letter has no root directory (a leftover of a drive that is gone).
const DRIVE_NO_ROOT_DIR: u32 = 1;

/// `mask` (a bit per letter) without the letters whose drive type says there is nothing behind
/// them: a program that provides drives can leave a letter assigned when its drive goes, which
/// File Explorer doesn't list and which can't be opened. `drive_type` gives a letter's
/// `GetDriveTypeW` number. A mapped drive Windows remembers but hasn't connected (`remembered`,
/// whatever its network provider) has no root either, and stays: File Explorer lists it with a red
/// cross, and opening it reconnects it.
fn with_a_root(
    mask: u32,
    drive_type: impl Fn(char) -> u32,
    remembered: impl Fn(char) -> bool,
) -> u32 {
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter(|i| {
            let letter = char::from(b'A' + i);
            !matches!(drive_type(letter), DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR) || remembered(letter)
        })
        .fold(0u32, |kept, i| kept | (1u32 << i))
}

/// The drives to list ([`listed_drives`]), each root (`C:\`) with its `GetDriveTypeW` number: what
/// Windows records about them, no disk access. A mapped drive that isn't connected has the number
/// of a letter with no root (0 or 1). `None` when Windows lists none (it can't say).
pub fn drives_now() -> Option<Vec<(PathBuf, u32)>> {
    let drives: Vec<(PathBuf, u32)> = devnotify::letters(listed_drives())
        .map(|letter| {
            (
                PathBuf::from(format!("{letter}:\\")),
                recorded_drive_type(letter),
            )
        })
        .collect();
    (!drives.is_empty()).then_some(drives)
}

/// The folder Windows keeps the user's network locations in, each a folder shortcut in it: known
/// for as long as Arke runs. A shell call the first time; background thread.
pub fn network_locations_folder() -> Option<&'static Path> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_NetHood, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath};
    static FOLDER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| {
            // SAFETY: a plain call with a constant id; the string it returns is freed below.
            let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_NetHood, KF_FLAG_DONT_VERIFY, None) }
                .ok()?;
            // SAFETY: a NUL-terminated string the shell just returned, not yet freed.
            let path = unsafe { raw.to_string() }.ok().map(PathBuf::from);
            // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
            unsafe { CoTaskMemFree(Some(raw.0 as *const _)) };
            path
        })
        .as_deref()
}

/// Fixed drive roots (`C:\`). Only asks for the drive type, no disk access; fine on the UI thread.
pub fn fixed_drive_roots() -> Vec<PathBuf> {
    roots_of_type(DRIVE_FIXED)
}

/// Roots of the network drives that are connected (`X:\`). Only asks for the drive type, no
/// network; fine on the UI thread.
pub fn network_drive_roots() -> Vec<PathBuf> {
    roots_of_type(DRIVE_REMOTE)
}

/// Whether a path is on the network (`\\server\share\…` or a mapped drive). Uses the path and the
/// drive type Windows records, no network access.
pub fn is_network_path(path: &Path) -> bool {
    arke_core::path::is_network_with(path, |letter| recorded_drive_type(letter) == DRIVE_REMOTE)
}

/// Names of a registry key's subkeys (empty if it can't be opened). Read only.
pub fn reg_subkeys(root: windows::Win32::System::Registry::HKEY, key: &str) -> Vec<String> {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegEnumKeyExW, RegOpenKeyExW};
    use windows::core::Owned;
    let name = wide(key);
    let mut handle = HKEY::default();
    // SAFETY: name is NUL-terminated; the handle is closed by the Owned below.
    let opened =
        unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, KEY_READ, &raw mut handle) };
    if opened.is_err() {
        return Vec::new();
    }
    // SAFETY: RegOpenKeyExW just opened this key for us; Owned closes it once, when it drops.
    let handle = unsafe { Owned::new(handle) };
    let mut out = Vec::new();
    let mut buf = [0u16; 256];
    for index in 0.. {
        let mut len = buf.len() as u32;
        // SAFETY: buf holds len UTF-16 units; the other out params are optional.
        let result = unsafe {
            RegEnumKeyExW(
                *handle,
                index,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &raw mut len,
                None,
                None,
                None,
                None,
            )
        };
        if result.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

/// Whether a registry key is known to be missing, or there with no subkeys. False when it can't
/// be opened for any other reason (access denied, the registry busy): that says nothing about
/// what is in it, unlike an empty [`reg_subkeys`]. Read only.
pub fn reg_known_empty(root: windows::Win32::System::Registry::HKEY, key: &str) -> bool {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegOpenKeyExW};
    use windows::core::Owned;
    let name = wide(key);
    let mut handle = HKEY::default();
    // SAFETY: name is NUL-terminated; the handle is closed by the Owned below.
    let opened =
        unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, KEY_READ, &raw mut handle) };
    if opened.is_err() {
        return opened == ERROR_FILE_NOT_FOUND || opened == ERROR_PATH_NOT_FOUND;
    }
    // SAFETY: RegOpenKeyExW just opened this key for us; Owned closes it once, when it drops.
    let _handle = unsafe { Owned::new(handle) };
    reg_subkeys(root, key).is_empty()
}

/// A `REG_DWORD` value, or `None`.
pub fn read_reg_dword(
    root: windows::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<u32> {
    use windows::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};
    let (key, value) = (wide(key), wide(value));
    let mut data = 0u32;
    let mut bytes = 4u32;
    // SAFETY: names are NUL-terminated; data is the 4-byte buffer RRF_RT_REG_DWORD needs.
    unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast()),
            Some(&raw mut bytes),
        )
    }
    .is_ok()
    .then_some(data)
}

/// A `REG_BINARY` value, or `None`.
fn read_reg_binary(
    root: windows::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<Vec<u8>> {
    use windows::Win32::System::Registry::{RRF_RT_REG_BINARY, RegGetValueW};
    let (key, value) = (wide(key), wide(value));
    let mut bytes = 0u32;
    // SAFETY: both names are NUL-terminated; this call only reads the size.
    let sized = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&raw mut bytes),
        )
    };
    if sized.is_err() || bytes == 0 {
        return None;
    }
    let mut data = vec![0u8; bytes as usize];
    // SAFETY: `data` holds `bytes` bytes; the names are NUL-terminated.
    let read = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&raw mut bytes),
        )
    };
    read.is_ok().then_some(data)
}

/// What File Explorer's settings say about naming new shortcuts (#2736): its `link` value, and the
/// `ShortcutNameTemplate` of its naming templates. Read only.
pub fn shortcut_naming() -> (Option<Vec<u8>>, Option<String>) {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer";
    let templates = format!(r"{EXPLORER}\NamingTemplates");
    (
        read_reg_binary(HKEY_CURRENT_USER, EXPLORER, "link"),
        read_reg_string(HKEY_CURRENT_USER, &templates, "ShortcutNameTemplate"),
    )
}

/// A string value from the registry (`REG_SZ` or `REG_EXPAND_SZ`, unexpanded), or `None`.
pub fn read_reg_string(
    root: windows::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<String> {
    use windows::Win32::System::Registry::{
        RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let (key, value) = (wide(key), wide(value));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut bytes = 0u32;
    // SAFETY: both names are NUL-terminated; this call only reads the size.
    let sized = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            None,
            None,
            Some(&raw mut bytes),
        )
    };
    if sized.is_err() || bytes == 0 {
        return None;
    }
    let mut buf = vec![0u16; bytes as usize / 2 + 1];
    // SAFETY: `buf` holds at least `bytes` bytes; the names are NUL-terminated.
    let read = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&raw mut bytes),
        )
    };
    if read.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|s| !s.is_empty())
}

/// A value of any type as stored (strings unexpanded), with its type (`REG_SZ` is 1); `None`
/// when it isn't there. Unlike [`read_reg_string`], an empty string is `Some`. Read only.
pub fn read_reg_raw(
    root: windows::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<(u32, Vec<u8>)> {
    use windows::Win32::System::Registry::{
        REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_ANY, RegGetValueW,
    };
    let (key, value) = (wide(key), wide(value));
    let flags = RRF_RT_ANY | RRF_NOEXPAND;
    let mut kind = REG_VALUE_TYPE(0);
    let mut bytes = 0u32;
    // SAFETY: both names are NUL-terminated; this call only reads the type and size.
    let sized = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            Some(&raw mut kind),
            None,
            Some(&raw mut bytes),
        )
    };
    if sized.is_err() {
        return None;
    }
    if bytes == 0 {
        return Some((kind.0, Vec::new()));
    }
    let mut data = vec![0u8; bytes as usize];
    // SAFETY: `data` holds `bytes` writable bytes; the names are NUL-terminated.
    let read = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            Some(&raw mut kind),
            Some(data.as_mut_ptr().cast()),
            Some(&raw mut bytes),
        )
    };
    if read.is_err() {
        return None;
    }
    data.truncate(bytes as usize);
    Some((kind.0, data))
}

/// Names of a registry key's values (empty if it can't be opened). Read only.
pub fn reg_value_names(root: windows::Win32::System::Registry::HKEY, key: &str) -> Vec<String> {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegEnumValueW, RegOpenKeyExW};
    use windows::core::Owned;
    let name = wide(key);
    let mut handle = HKEY::default();
    // SAFETY: name is NUL-terminated; the handle is closed by the Owned below.
    let opened =
        unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, KEY_READ, &raw mut handle) };
    if opened.is_err() {
        return Vec::new();
    }
    // SAFETY: RegOpenKeyExW just opened this key for us; Owned closes it once, when it drops.
    let handle = unsafe { Owned::new(handle) };
    let mut out = Vec::new();
    // Value names are at most 16383 characters.
    let mut buf = vec![0u16; 16_384];
    for index in 0.. {
        let mut len = buf.len() as u32;
        // SAFETY: buf holds len UTF-16 units; the type and data are not asked for.
        let result = unsafe {
            RegEnumValueW(
                *handle,
                index,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &raw mut len,
                None,
                None,
                None,
                None,
            )
        };
        if result.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

#[cfg(test)]
mod drive_letter_tests {
    use super::*;

    #[test]
    fn a_letter_with_nothing_behind_it_is_not_listed() {
        let kinds = |letter: char| match letter {
            'C' | 'D' => DRIVE_FIXED,
            'E' => 5,
            'G' => DRIVE_NO_ROOT_DIR,
            _ => DRIVE_UNKNOWN,
        };
        let mask = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6) | (1 << 7);
        let none_remembered = |_: char| false;
        assert_eq!(
            with_a_root(mask, kinds, none_remembered),
            (1 << 2) | (1 << 3) | (1 << 4)
        );
        assert_eq!(with_a_root(0, kinds, none_remembered), 0);
    }

    #[test]
    fn a_remembered_unconnected_mapped_drive_is_listed_whatever_its_provider() {
        let kinds = |letter: char| match letter {
            'C' => DRIVE_FIXED,
            'G' => DRIVE_NO_ROOT_DIR,
            _ => DRIVE_UNKNOWN,
        };
        // G: and H: are remembered mappings (one SMB, one from another provider); I: is a letter
        // left behind with no mapping.
        let remembered = |letter: char| matches!(letter, 'G' | 'H');
        let mask = (1 << 2) | (1 << 6) | (1 << 7) | (1 << 8);
        assert_eq!(
            with_a_root(mask, kinds, remembered),
            (1 << 2) | (1 << 6) | (1 << 7)
        );
    }

    #[test]
    fn remembered_letters_are_read_from_their_keys() {
        let names = |list: &[&str]| list.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
        assert_eq!(letter_mask(&names(&["Z"])), 1 << 25);
        // The same letter twice is one drive, and what isn't a letter is none.
        assert_eq!(
            letter_mask(&names(&["g", "G", "", "GG", "1", "\u{e9}", "a"])),
            1 | (1 << 6)
        );
        assert_eq!(letter_mask(&[]), 0);
    }

    /// #1972: a remembered drive that isn't connected has no letter in use, so its letter comes
    /// from Windows' record of it. One that another drive uses meanwhile, or whose record says
    /// nothing is waiting there, is what it is now.
    #[test]
    fn a_remembered_drive_is_listed_without_a_letter_in_use() {
        let in_use = (1 << 2) | (1 << 6);
        let recorded = (1 << 6) | (1 << 7) | (1 << 25);
        let kinds = |letter: char| match letter {
            'C' => DRIVE_FIXED,
            // A stick took the letter of a remembered drive.
            'G' => 2,
            _ => DRIVE_NO_ROOT_DIR,
        };
        // Z: isn't connected; H: is a record left behind that Windows doesn't offer.
        let remembered = |letter: char| letter == 'Z';
        assert_eq!(
            with_a_root(in_use | recorded, kinds, remembered),
            (1 << 2) | (1 << 6) | (1 << 25)
        );
    }
}
