// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows glue: the `Shell` impl (known folders, drive letters, ShellExecuteExW, time formatting)
//! and the Windows code that needs the app. The rest of the Windows code is arke-platform's
//! `windows` module, re-exported here so the app names it as before.

pub(crate) mod exe_follow;
pub(crate) mod folder_com;
pub(crate) mod folder_continue;
pub(crate) mod folder_handler;
pub(crate) mod late_drop;
pub(crate) mod machine_class;
pub(crate) mod overlay_host;
pub(crate) mod pipe;
pub(crate) mod placeholders;
mod remote_clip;
mod remote_drop;

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use arke_core::wide;
use windows::Win32::Foundation::{FILETIME, HINSTANCE, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_NetHood,
    FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Programs, FOLDERID_Videos, KF_FLAG_DONT_VERIFY,
    SEE_MASK_FLAG_HINST_IS_SITE, SEE_MASK_FLAG_LOG_USAGE, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC,
    SHARD_PATHW, SHARD_PIDL, SHAddToRecentDocs, SHELLEXECUTEINFOW, SHGetKnownFolderPath,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, Interface, PCWSTR};

// The Windows code that needs nothing of the app lives in the arke-platform crate; the rest of
// the app reaches it through here.
pub(crate) use arke_platform::windows::{
    animations_enabled, background_work_ok, connection_metered, dos_device, double_click_time,
    file_in_use, fixed_drive_roots, is_network_path, listed_drives, lower_io_priority,
    mouse_hover_time, move_cursor_to, network_drive_roots, os_str_to_wide, os_string_from_wide,
    raw_command_line, read_reg_dword, read_reg_string, reg_subkeys, run_elevated, set_dark_frame,
    shortcut_naming, shutting_down, snap_to_default_button, supports_mica, system_accent,
    system_display_locale, system_text_size, text_locale, too_old_for_windows, ui_locale,
    user_locale_name, webdav_transport, wheel_lines_per_notch, windows_front_to_back,
    windows_version,
};
/// Whether [`run_elevated`] failed because the approval prompt was answered with "No" or closed.
pub(crate) fn elevation_declined(err: &arke_platform::windows::ElevateError) -> bool {
    err.declined()
}
pub(crate) use arke_platform::windows::{
    app_id, bitlocker, cloud, devnotify, disk_seeks, dragimage, drive_look, e_hook, eject,
    elevation, external_pipe, fast_copy, fast_recycle, fileops, folder_visit, fonts, hotkey, http,
    icons, jumplist, long_path, menu, menu_parts, net, open_together, open_with, openinfolder,
    optical, packaged, pdf, photo_viewer, picker, process, program_drop, quick_access, recycle,
    redirection_guard, registry, run_command, shell_drop, shell_new, shell_notify, takeover,
    taskbar_progress, text, to_explorer, tray, viewsite, virtual_desktop, virtual_drop,
};
#[cfg(test)]
pub(crate) use arke_platform::windows::{long_tempdir, set_file_times};

/// Whether watching a whole drive for changes costs nothing until something changes: here it is
/// one recursive change notification on the drive's root folder, which reads nothing.
pub(crate) const fn tree_watch_is_free() -> bool {
    true
}

use crate::shell::WindowRef;
use crate::shell::{
    ClipboardFiles, CloudPin, CloudThumb, FileOp, KnownFolder, OpOutcome, Place, PlaceKind,
    RegionalPart, Shell, ShellError,
};

const DRIVE_UNKNOWN: u32 = 0;
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;

#[derive(Default)]
pub(crate) struct WinShell;

/// The attribute bits SetFileAttributes accepts; the rest (folder, reparse point, ...) are not
/// ours to set.
const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
/// `FILE_ATTRIBUTE_NORMAL`: what a file with no attribute set is given.
const NORMAL: u32 = 0x80;

/// The alternate data stream Windows puts on files from the internet.
fn zone_stream(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(":Zone.Identifier");
    PathBuf::from(name)
}

/// Bytes a file takes on disk (`GetCompressedFileSizeW`: asks the file system, opens no data).
fn compressed_size(path: &Path) -> Option<u64> {
    use windows::Win32::Foundation::{GetLastError, NO_ERROR};
    use windows::Win32::Storage::FileSystem::GetCompressedFileSizeW;
    let name = wide(path.as_os_str());
    let mut high = 0u32;
    // SAFETY: `name` is NUL-terminated; `high` is valid for the call.
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(name.as_ptr()), Some(&raw mut high)) };
    // SAFETY: reads this thread's last error right after the call above.
    if low == u32::MAX && unsafe { GetLastError() } != NO_ERROR {
        return None;
    }
    Some((u64::from(high) << 32) | u64::from(low))
}

/// Windows' id for `folder`.
const fn known_folder_id(folder: KnownFolder) -> &'static GUID {
    match folder {
        KnownFolder::Profile => &FOLDERID_Profile,
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::Downloads => &FOLDERID_Downloads,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::Pictures => &FOLDERID_Pictures,
        KnownFolder::Music => &FOLDERID_Music,
        KnownFolder::Videos => &FOLDERID_Videos,
    }
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: id points to a valid GUID constant. KF_FLAG_DONT_VERIFY skips the existence check,
    // so a folder redirected to a network share doesn't hit the network. Freed below.
    let pwstr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }.ok()?;
    // SAFETY: pwstr is the NUL-terminated string the shell just returned, not yet freed.
    let path = unsafe { pwstr.to_string() }.ok().map(PathBuf::from);
    // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const _)) };
    path
}

fn volume_label(root: &[u16]) -> Option<String> {
    let mut name = [0u16; 261];
    // SAFETY: root is a NUL-terminated "X:\" wide string; name is sized correctly.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            Some(&mut name),
            None,
            None,
            None,
            None,
        )
        .ok()?;
    }
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    let label = String::from_utf16_lossy(&name[..len]);
    (!label.is_empty()).then_some(label)
}

/// The user's Start menu programs folder (`%APPDATA%\Microsoft\Windows\Start Menu\Programs`).
/// Follows `%APPDATA%`, so tests with a temp profile stay in temp.
fn start_menu_programs(appdata: &std::path::Path) -> PathBuf {
    appdata
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
}

/// Path of Arke's shortcut in the Startup folder ("Start when I sign in to Windows").
pub(crate) fn autostart_shortcut(appdata: &std::path::Path) -> PathBuf {
    start_menu_programs(appdata)
        .join("Startup")
        .join("Arke.lnk")
}

/// Path of Arke's Start menu shortcut.
pub(crate) fn start_menu_shortcut(appdata: &std::path::Path) -> PathBuf {
    start_menu_programs(appdata).join("Arke.lnk")
}

fn appdata() -> Result<PathBuf, ShellError> {
    crate::paths::roaming_root().ok_or(ShellError::MissingEnv("APPDATA"))
}

/// Creates or removes the Startup folder shortcut. It points at this exe with `--background`
/// (stay resident without a window). Just a file in the profile, no registry. Background thread.
fn set_autostart(on: bool) -> Result<(), ShellError> {
    set_shortcut(&autostart_shortcut(&appdata()?), on, "--background")
}

/// Creates or removes the Start menu shortcut to this exe. Rewritten on every start while on, so
/// it follows a moved exe. Just a file in the profile, no registry. Background thread.
fn set_start_menu(on: bool) -> Result<(), ShellError> {
    set_shortcut(&start_menu_shortcut(&appdata()?), on, "")
}

/// Removes a shortcut file; one that isn't there is fine.
pub(crate) fn remove_shortcut(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Writes (on) or deletes (off) a shortcut at `path` to this exe with `args`.
fn set_shortcut(path: &std::path::Path, on: bool, args: &str) -> Result<(), ShellError> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface;
    if !on {
        return Ok(remove_shortcut(path)?);
    }
    let exe = crate::paths::own_exe()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _com = crate::platform::windows::fileops::Com::init()?;
    let exe_w = wide(exe.as_os_str());
    let dir_w = exe.parent().map(|d| wide(d.as_os_str()));
    let path_w = wide(path.as_os_str());
    let args_w = wide(args);
    // SAFETY: COM is initialized on this thread. ShellLink is a built-in Windows component, not a
    // third-party extension.
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: a plain call on a valid link; exe_w is NUL-terminated and outlives the call.
    unsafe { link.SetPath(PCWSTR(exe_w.as_ptr())) }?;
    // SAFETY: as above, with args_w.
    unsafe { link.SetArguments(PCWSTR(args_w.as_ptr())) }?;
    if let Some(dir) = &dir_w {
        // Ignored: a shortcut without a working directory still starts Arke, which doesn't
        // depend on it.
        // SAFETY: as above, with dir.
        let _ = unsafe { link.SetWorkingDirectory(PCWSTR(dir.as_ptr())) };
    }
    // Pinned from the Start menu, it shares the taskbar button of Arke's windows (#589). Logged:
    // without it, the shortcut still starts Arke.
    if let Err(err) = app_id::set_for_link(&link, taskbar_identity().0) {
        log::info!("{} has no AppUserModelID: {err}", path.display());
    }
    let file: IPersistFile = link.cast()?;
    // SAFETY: a plain call on a valid object; path_w is NUL-terminated and outlives the call.
    Ok(unsafe { file.Save(PCWSTR(path_w.as_ptr()), true) }?)
}

/// Arke's AppUserModelID (`platform/src/windows/app_id.rs`: the installer's for the copy it put
/// here, else one from where the exe is) and the exe. Read once.
fn taskbar_identity() -> (&'static str, &'static Path) {
    static IDENTITY: std::sync::OnceLock<(String, PathBuf)> = std::sync::OnceLock::new();
    let (id, exe) = IDENTITY.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        (
            app_id::for_exe(&exe, crate::update::installed_by_setup()),
            exe,
        )
    });
    (id.as_str(), exe.as_path())
}

/// Gives the user's pinned shortcuts to this exe Arke's AppUserModelID (#589,
/// `platform/src/windows/app_id.rs`): the taskbar's pins, the shortcuts Windows made for pins, and
/// Arke's Start menu shortcut. Follows `%APPDATA%`, so a test profile stays in its temp folder.
/// Background thread.
fn update_pinned_shortcuts() -> Result<usize, ShellError> {
    let appdata = appdata()?;
    let [taskbar, implicit] = app_id::pin_folders(&appdata);
    let mut shortcuts = app_id::shortcuts_in(&taskbar, false);
    shortcuts.extend(app_id::shortcuts_in(&implicit, true));
    let start_menu = start_menu_shortcut(&appdata);
    if start_menu.is_file() {
        shortcuts.push(start_menu);
    }
    let (id, exe) = taskbar_identity();
    let done = app_id::update_shortcuts(&shortcuts, exe, id, &only_process_flags)?;
    app_id::announce(&done.updated);
    log::info!(
        "taskbar pins: {} of {} shortcuts given {id}, {} could not be",
        done.updated.len(),
        shortcuts.len(),
        done.failed
    );
    Ok(done.updated.len())
}

/// Whether a pinned shortcut's arguments `args` are only flags of one of Arke's own processes,
/// which a pin of a window took along before #589: `--background` (it started Arke with no
/// window), the flags of a copy started again or after an update, COM's start. Never a folder.
fn only_process_flags(args: &str) -> bool {
    let mut words = args
        .split_whitespace()
        .map(|w| w.trim_matches('"'))
        .peekable();
    let mut any = false;
    while let Some(word) = words.next() {
        if word == crate::update::AFTER_UPDATE_ARG {
            // The old process's pid.
            words.next_if(|pid| pid.parse::<u32>().is_ok());
        } else if word != "--background"
            && word != crate::platform::sys::RELAUNCHED_ARG
            && word != crate::platform::sys::FROM_SETUP_ARG
            && !crate::platform::takeover::is_server_start_arg(word)
        {
            return false;
        }
        any = true;
    }
    any
}

/// Arke's AppUserModelID ([`taskbar_identity`]), for the uninstaller's jump list step.
pub(crate) fn taskbar_app_id() -> &'static str {
    taskbar_identity().0
}

/// Arke's identity on the taskbar for this process (#589): its windows and jump list go by Arke's
/// AppUserModelID, and each window takes its taskbar properties off as it is destroyed. Before the
/// first window and the jump list.
pub(crate) fn take_taskbar_identity() {
    app_id::set_for_process(taskbar_identity().0);
    gpui_windows::set_destroy_handler(app_id::forget_window);
}

/// What the UI thread is busy with, as GPUI's message loop marks it
/// (`third_party/gpui-pre-windows/src/ui_activity.rs`); `None` while the mark is being changed.
/// Any thread.
pub(crate) fn ui_activity() -> Option<crate::ui_stall::UiSample> {
    use crate::ui_stall::UiWork;
    let read = gpui_windows::ui_activity()?;
    Some(crate::ui_stall::UiSample {
        now_ms: read.now_ms,
        since_ms: read.since_ms,
        cpu_ms: ui_thread_cpu_ms(),
        busy: read.work.map(|work| match work {
            gpui_windows::UiWork::Message(message) => gpui_windows::message_name(message)
                .map_or(UiWork::EventNumber(message), UiWork::Event),
            gpui_windows::UiWork::Task(at) => UiWork::Task(at),
            gpui_windows::UiWork::Event(name) => UiWork::Event(name),
        }),
    })
}

/// The UI thread's handle, opened with query access by [`note_ui_thread`] (the raw value: a
/// `HANDLE` isn't `Sync`). Kept open for the whole run, since the stall log reads it from then on.
static UI_THREAD: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Remembers the calling thread as the UI thread, for [`ui_thread_cpu_ms`]. Call on the UI thread
/// before the stall log's thread starts.
pub(crate) fn note_ui_thread() {
    use std::sync::atomic::Ordering;
    use windows::Win32::System::Threading::{
        GetCurrentThreadId, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: a plain call, no pointers.
    let me = unsafe { GetCurrentThreadId() };
    // SAFETY: a plain call taking this thread's id; the handle is only stored.
    if let Ok(handle) = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, me) } {
        UI_THREAD.store(handle.0 as isize, Ordering::Release);
    }
}

/// The CPU time the UI thread has used so far (kernel plus user, ms), from any thread; `None`
/// before [`note_ui_thread`] or when the system doesn't say. One system call.
fn ui_thread_cpu_ms() -> Option<u64> {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::GetThreadTimes;
    let raw = UI_THREAD.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the handle was opened with query access and is never closed; the four FILETIMEs are
    // valid for the call.
    unsafe {
        GetThreadTimes(
            HANDLE(raw as *mut std::ffi::c_void),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    }
    .ok()?;
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    // FILETIME ticks are 100 ns.
    Some((ticks(kernel) + ticks(user)) / 10_000)
}

/// Runs `f` once the DirectX devices the platform makes ahead exist, or at once when none are
/// being made (see `third_party/gpui-pre-windows/src/directx_devices.rs`). Returns whether `f` is
/// still to run. `f` runs on the thread making the devices: keep it short.
pub(crate) fn when_devices_ready(f: impl FnOnce() + Send + 'static) -> bool {
    gpui_windows::when_devices_ready(f)
}

/// Blocks until the UI thread is busy or `timeout` has passed (see
/// `third_party/gpui-pre-windows/src/ui_activity.rs`); the stall log's thread waits here while
/// the UI thread idles.
pub(crate) fn wait_ui_busy(timeout: Option<std::time::Duration>) {
    gpui_windows::wait_for_busy(timeout);
}

/// Marks `window` as Arke's on the taskbar, so that pinned it starts a plain `arke.exe` (#589),
/// whatever the process that opened it was started with (`--background`). UI thread, as the window
/// opens. Not in tests, whose windows aren't the system's.
pub(crate) fn label_app_window(window: WindowRef) {
    if cfg!(test) {
        return;
    }
    let (id, exe) = taskbar_identity();
    app_id::label_window(window, id, exe);
}

/// Whether the mouse message being handled was made by Windows from a finger or a pen (it marks
/// those with a signature in the message's extra info), not by a mouse or touchpad. Single-click
/// mode selects what the pointer rests on; a finger or a pen hovering over the screen isn't
/// pointing at anything, so it doesn't (#46). Only meaningful while a mouse event is handled.
pub(crate) fn pointer_is_touch_or_pen() -> bool {
    const SIGNATURE_MASK: isize = 0xFFFF_FF00;
    const MI_WP_SIGNATURE: isize = 0xFF51_5700;
    if cfg!(test) {
        return false;
    }
    // SAFETY: no arguments; reads the current thread's last message's extra info.
    let extra = unsafe { windows::Win32::UI::WindowsAndMessaging::GetMessageExtraInfo() }.0;
    extra & SIGNATURE_MASK == MI_WP_SIGNATURE
}

/// Whether dropped paths stand for virtual files (`virtual_drop.rs`): GPUI hands such a drop
/// over as a marker path.
pub(crate) fn is_virtual_drop(paths: &[PathBuf]) -> bool {
    gpui_windows::is_virtual_drop(paths)
}

/// Whether dropped paths stand for a drop for the shell (`shell_drop.rs`): a source that lists
/// files but names none (#553). GPUI hands such a drop over as a marker path.
pub(crate) fn is_shell_drop(paths: &[PathBuf]) -> bool {
    gpui_windows::is_shell_drop(paths)
}

/// Hands the drop being handled to `dest`'s drop target in the shell, in the menu host, with the
/// keys held as it was dropped; returns once that drop target has taken it or turned it down.
/// `None` when the drop carries no data object (nothing to do). UI thread, while the drop is
/// handled: the source waits for the drop to return before it looks at the outcome.
pub(crate) fn drop_for_shell(
    dest: &Path,
    modifiers: gpui::Modifiers,
) -> Option<Result<(), ShellError>> {
    use crate::platform::DropEffect;
    use arke_platform::windows::shell_drop;
    let data = gpui_windows::take_dropped_data_object()?;
    let marshaled = match shell_drop::marshal(&data) {
        Ok(marshaled) => marshaled,
        Err(error) => return Some(Err(error.into())),
    };
    let keys = shell_drop::held_keys(modifiers.control, modifiers.shift, modifiers.alt);
    let allowed = shell_drop::allowed_effects(
        drop_allows(DropEffect::Copy),
        drop_allows(DropEffect::Move),
        drop_allows(DropEffect::Link),
    );
    Some(crate::shell_host::drop_on_folder(
        dest, marshaled, keys, allowed,
    ))
}

/// The virtual files of the drop being handled, read from its source now; `None` when the drop
/// carries no data to read (nothing to do). UI thread, while the drop is handled.
pub(crate) fn take_virtual_drop() -> Option<Result<virtual_drop::VirtualDrop, ShellError>> {
    take_dropped_data().map(|data| virtual_drop::VirtualDrop::take(&data).map_err(ShellError::from))
}

/// The data object of the drop being handled, once, when the drop has one to read.
fn take_dropped_data() -> Option<windows::Win32::System::Com::IDataObject> {
    #[cfg(test)]
    if let Some(data) = INJECTED_DROP.with(|d| d.borrow_mut().take()) {
        return Some(data);
    }
    gpui_windows::take_dropped_data_object()
}

#[cfg(test)]
thread_local! {
    /// A data object to hand to the next drop instead of the platform's.
    static INJECTED_DROP: std::cell::RefCell<Option<windows::Win32::System::Com::IDataObject>> =
        const { std::cell::RefCell::new(None) };
}

/// The next virtual drop on this thread reads `data` (tests).
#[cfg(test)]
pub(crate) fn inject_drop(data: windows::Win32::System::Com::IDataObject) {
    INJECTED_DROP.with(|d| *d.borrow_mut() = Some(data));
}

#[cfg(test)]
thread_local! {
    /// What [`show_drop_effect`] was last told on this thread: `None` before any call.
    #[expect(clippy::option_option, reason = "not told yet, or told that a drop does nothing")]
    static SHOWN_DROP_EFFECT: std::cell::Cell<Option<Option<crate::platform::DropEffect>>> =
        const { std::cell::Cell::new(None) };
}

/// What tests' drags last showed on the cursor (`Some(None)`: that a drop does nothing), and
/// forgets it.
#[cfg(test)]
#[expect(
    clippy::option_option,
    reason = "not told yet, or told that a drop does nothing"
)]
pub(crate) fn take_shown_drop_effect() -> Option<Option<crate::platform::DropEffect>> {
    SHOWN_DROP_EFFECT.with(std::cell::Cell::take)
}

fn gpui_drop_effect(effect: crate::platform::DropEffect) -> gpui_windows::DropEffect {
    match effect {
        crate::platform::DropEffect::Copy => gpui_windows::DropEffect::Copy,
        crate::platform::DropEffect::Move => gpui_windows::DropEffect::Move,
        crate::platform::DropEffect::Link => gpui_windows::DropEffect::Link,
    }
}

/// Shows what dropping the files dragged in from another program where the cursor is would do
/// (`None`: nothing), while the drag move is handled (#609).
pub(crate) fn show_drop_effect(effect: Option<crate::platform::DropEffect>) {
    #[cfg(test)]
    SHOWN_DROP_EFFECT.with(|shown| shown.set(Some(effect)));
    gpui_windows::set_drop_effect(effect.map(gpui_drop_effect));
}

#[cfg(test)]
thread_local! {
    /// Tests: what the drags from other programs on this thread allow (copy, move, link), when set.
    static DROP_ALLOWED: std::cell::Cell<Option<[bool; 3]>> = const { std::cell::Cell::new(None) };
}

/// Tests: the drags from other programs on this thread allow copy, move and link as `allowed`
/// says, until told otherwise (`None`: as the drag under way says, everything without one).
#[cfg(test)]
pub(crate) fn set_drop_allowed(allowed: Option<[bool; 3]>) {
    DROP_ALLOWED.with(|cell| cell.set(allowed));
}

/// Whether the source of the drag from another program under way allows `effect`; true when no
/// such drag is under way.
pub(crate) fn drop_allows(effect: crate::platform::DropEffect) -> bool {
    #[cfg(test)]
    if let Some([copy, moves, link]) = DROP_ALLOWED.with(std::cell::Cell::get) {
        return match effect {
            crate::platform::DropEffect::Copy => copy,
            crate::platform::DropEffect::Move => moves,
            crate::platform::DropEffect::Link => link,
        };
    }
    gpui_windows::drop_allows(gpui_drop_effect(effect))
}

#[cfg(test)]
thread_local! {
    /// Tests: the drag from another program is made with the right button.
    static RIGHT_BUTTON_DROP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests: the drags from other programs on this thread are made with the right button (`true`)
/// or the left, until told otherwise.
#[cfg(test)]
pub(crate) fn set_right_button_drop(right: bool) {
    RIGHT_BUTTON_DROP.with(|r| r.set(right));
}

/// Whether the drag from another program under way is made with the right button (#667): its
/// drop asks what to do. False when no such drag is under way.
pub(crate) fn dropped_with_right_button() -> bool {
    #[cfg(test)]
    if RIGHT_BUTTON_DROP.with(std::cell::Cell::get) {
        return true;
    }
    gpui_windows::dragged_with_right_button()
}

/// Sets this thread up to read another program's dropped data and write out its files
/// (multithreaded COM), until the guard drops.
pub(crate) fn drop_thread() -> virtual_drop::ComThread {
    virtual_drop::ComThread::init()
}

/// Sets this thread up for the clipboard's data, which may be a proxy to the program that copied
/// it (OLE), until the guard drops.
pub(crate) fn clipboard_thread() -> virtual_drop::ComThread {
    virtual_drop::ComThread::ole()
}

/// While the guard lives, Cancel of `progress` interrupts the call this thread makes into the
/// program that copied the clipboard's files, and the log says when it keeps the paste waiting
/// ([`virtual_drop::CancelsCalls`], #1705). On a [`clipboard_thread`]; dropped there.
pub(crate) fn cancel_source_calls(
    progress: &std::sync::Arc<crate::shell::OpProgress>,
) -> virtual_drop::CancelsCalls {
    virtual_drop::CancelsCalls::on(progress)
}

/// Marks the start of Windows' drag loop for a drag out, which every drag out goes through. A
/// finger holds the drag as the mouse button does: the window system says where it is
/// (`gpui_windows::touch_contact`), and the drag loop asks that too (#1621).
pub(crate) fn modal_drag() -> gpui_windows::ModalDragGuard {
    fileops::follow_finger_with(gpui_windows::touch_contact);
    gpui_windows::begin_modal_drag()
}

/// Asks the program that put files on the clipboard for them, until the result drops
/// ([`virtual_drop::ask_for_files`]). On a [`clipboard_thread`].
pub(crate) fn ask_for_clipboard_files() -> Option<virtual_drop::AskedFiles> {
    virtual_drop::ask_for_files()
}

/// Pastes the clipboard's data object itself into `dest` through the copy engine (#678, see
/// [`fileops::perform_clipboard_paste`]). On a [`clipboard_thread`].
pub(crate) fn paste_clipboard_object(
    dest: &std::path::Path,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::shell::OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
    let (result, undo) = fileops::perform_clipboard_paste(dest, owner, progress);
    (result.map_err(ShellError::from), undo)
}

/// Has a virtual machine's tools bring over the files the clipboard lists (`listed`, not there
/// yet) for a paste into `dest` (#678): only the shell's own copy makes VMware's do it, so the
/// clipboard goes to `dest`'s drop target in the menu host
/// ([`crate::shell_host::bring_over_clipboard`]), which gives that copy up once they are there.
/// Meanwhile what has come so far is shown as bytes (no total is known before), and a cancel
/// stops waiting at once: the tools finish in their own folder, and nothing reaches `dest`.
/// Background thread.
pub(crate) fn bring_over_files(
    listed: &[PathBuf],
    dest: &Path,
    progress: &Arc<crate::shell::OpProgress>,
) -> Result<crate::shell::BroughtOver, ShellError> {
    use crate::shell::BroughtOver;
    use std::sync::atomic::Ordering;
    let staging = vmware_staging(
        listed,
        &std::env::temp_dir(),
        &std::env::var("USERNAME").unwrap_or_default(),
    );
    let before = staging.as_deref().map_or(0, bytes_under);
    let (tx, rx) = flume::bounded(1);
    let folder = dest.to_path_buf();
    std::thread::Builder::new()
        .name("bring-over".into())
        .spawn(move || {
            let _ = tx.send(crate::shell_host::bring_over_clipboard(&folder));
        })?;
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(brought) => {
                return brought.map(|paths| paths.map_or(BroughtOver::Copied, BroughtOver::Here));
            }
            Err(flume::RecvTimeoutError::Disconnected) => return Err(ShellError::HostGone),
            Err(flume::RecvTimeoutError::Timeout) => {}
        }
        if progress.cancel.load(Ordering::Relaxed) {
            log::info!("paste: cancelled while a virtual machine's tools bring the files over");
            return Ok(BroughtOver::Cancelled);
        }
        if let Some(dir) = &staging {
            let so_far = bytes_under(dir).saturating_sub(before);
            progress.bytes.store(so_far, Ordering::Relaxed);
        }
    }
}

/// The folder VMware's tools bring files over into, to count what has come (#678). They list
/// `<that folder>\<a batch of their own>\<name>` inside a virtual machine; on the host they list
/// only the names, and the folder is `%TEMP%\vmware-<user>\VMwareDnD` (`temp`, `user`), as inside.
/// What comes goes into a new batch either way. `None` when there is nothing to go by.
fn vmware_staging(listed: &[PathBuf], temp: &Path, user: &str) -> Option<PathBuf> {
    let first = listed.first()?;
    if first.is_absolute() {
        return first.parent()?.parent().map(Path::to_path_buf);
    }
    (!user.is_empty()).then(|| temp.join(format!("vmware-{user}")).join("VMwareDnD"))
}

/// The size of all files in `dir` and its subfolders; what can't be read counts as nothing. Asked
/// of each file itself: the size its folder lists for it stays put while it is being written
/// (until it is closed), which is all the while a virtual machine's tools bring it over.
fn bytes_under(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .map(|entry| match entry.file_type() {
                Ok(kind) if kind.is_dir() => bytes_under(&entry.path()),
                Ok(_) => std::fs::metadata(entry.path()).map_or(0, |m| m.len()),
                Err(_) => 0,
            })
            .sum()
    })
}

/// The one-shot helper commands of arke.exe that only Windows has, run before anything else:
/// `--pick-file`, a Browse button's file dialog in its own process (`picker.rs`), and
/// `--com-check`, whether the shell reaches Arke's folder-open COM class (`folder_com.rs`), and
/// `--register-elevated` / `--unregister-elevated`, the short elevated run that registers that
/// class for programs running as administrator (`machine_class.rs`). `None` for any other command
/// line.
pub(crate) fn run_helper(args: &[String]) -> Option<std::process::ExitCode> {
    if let Some(code) = machine_class::run_cli(args) {
        return Some(code);
    }
    if let Some(code) = folder_continue::run_cli(args) {
        return Some(code);
    }
    match args.get(1).map(String::as_str) {
        Some(picker::PICK_ARG) => {
            picker::run();
            Some(std::process::ExitCode::SUCCESS)
        }
        Some(folder_com::CHECK_ARG) => Some(folder_com::check_cli()),
        _ => None,
    }
}

/// What Windows needs before Arke's process ends: Arke's windows leave the shell's window
/// list (#319), and clipboard formats nobody asked for yet are made now, or they die with
/// Arke.
pub(crate) fn before_quit() {
    folder_visit::end_all();
    fileops::render_clipboard_on_quit();
    // Remote items (virtual files) can't be read without Arke, so they are taken off instead.
    remote_clip::clear_on_quit();
}

/// What Windows needs once Arke's last window closes and it waits in the background: clipboard
/// formats Arke promised and nobody asked for yet are made and put there now, so programs reading
/// the clipboard meanwhile don't wait for a process in the background (#1888). Doesn't wait;
/// nothing to do if Arke put no files on the clipboard.
pub(crate) fn before_background() {
    fileops::render_clipboard_in_background();
}

/// No window is open and the background work that could need one is done: the renderer lets go
/// of the GPU devices once the last window is torn down and while the user is away (the session
/// locked, the display off, the computer asleep), and with them the graphics driver's threads and
/// memory (#966). They are made again as the user comes back, or for the next window.
pub(crate) fn release_gpu() {
    gpui_windows::release_gpu_when_idle();
}

/// What else Arke keeps for a user who is there follows the same detector as the GPU: `callback`
/// runs as the user goes away (`Some`, why: the session locked, the display off, the computer going
/// to sleep) and as they come back (`None`), on the platform's thread, so it must only hand work
/// to a thread of its own. Told once the GPU release has been asked for (`release_gpu`).
pub(crate) fn on_user_presence(callback: impl Fn(Option<&'static str>) + Send + Sync + 'static) {
    gpui_windows::on_user_presence(callback);
}

/// A window is asked for: the GPU devices start being made again at once, on another thread, if
/// they were let go. Any thread.
pub(crate) fn prepare_gpu() {
    gpui_windows::prepare_gpu();
}

/// Whether `window` is minimized: nothing of it is on screen.
pub(crate) fn is_minimized(window: WindowRef) -> bool {
    // SAFETY: a plain query of a window handle; a handle that no longer exists answers false.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::IsIconic(windows::Win32::Foundation::HWND(
            window.raw() as *mut _,
        ))
    }
    .as_bool()
}

/// Memory is short: `window`, if minimized, gives back what its swap chain holds, and makes it
/// again when restored. Whether it gave it back now. UI thread.
pub(crate) fn release_minimized_surface(window: WindowRef) -> bool {
    gpui_windows::release_minimized_surface(window.raw())
}

/// Re-reads the Windows settings the widgets follow: "Animation effects", "Always show
/// scrollbars" and the text size. Tests keep the defaults of the last two (dynamic, 100%), and
/// Windows 11's font.
pub(crate) fn refresh_ui_settings() {
    crate::motion::set_system_setting(animations_enabled());
    if !cfg!(test) {
        crate::scrollbar::set_system_setting(always_show_scrollbars());
        crate::theme::set_system_text_size(system_text_size());
        crate::theme::set_system_fonts(windows10_ui_font(), None);
    }
}

/// The UI font on Windows 10, which has no Segoe UI Variable (Windows 11 brought it): Segoe UI,
/// which text fell back to anyway, but named, so the weight chosen in Settings is drawn and the
/// weights offered are its own. A fallback font is drawn at its regular weight (#1408).
fn windows10_ui_font() -> Option<&'static str> {
    (!supports_mica()).then_some("Segoe UI")
}

/// [`refresh_ui_settings`], and the animation setting applied to GPUI, so every `with_animation`
/// (including ones that don't check `motion::enabled`) skips to its end state when animations are
/// off. Called at startup and whenever a window is activated.
pub(crate) fn sync_ui_settings(cx: &mut gpui::App) {
    refresh_ui_settings();
    cx.set_reduce_motion(!crate::motion::enabled());
}

/// Whether scrollbars stay fully drawn: Windows 10, or "Always show scrollbars" on Windows 11
/// (`DynamicScrollbars` = 0). Reads one registry value; fine on the UI thread.
pub(crate) fn always_show_scrollbars() -> bool {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    crate::scrollbar::always_shown(
        windows_version().map(|(_, _, build)| build),
        read_reg_dword(
            HKEY_CURRENT_USER,
            r"Control Panel\Accessibility",
            "DynamicScrollbars",
        ),
    )
}

/// A removable drive is a floppy drive when its device is one (`\Device\Floppy0`, also USB
/// floppy drives), or, when that can't be told, when it has A: or B:, which Windows keeps for them.
fn looks_like_floppy(letter: char, device: Option<&str>) -> bool {
    device.map_or(matches!(letter, 'A' | 'B'), |device| {
        device.to_ascii_lowercase().starts_with(r"\device\floppy")
    })
}

/// Logs the removable drives left out for having no disk, once per change (the list reloads
/// often), so a missing drive in a report can be explained (#125).
fn log_hidden_drives(mask: u32) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static LAST: AtomicU32 = AtomicU32::new(0);
    if LAST.swap(mask, Ordering::Relaxed) == mask || mask == 0 {
        return;
    }
    let letters: Vec<String> = (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:", char::from(b'A' + i)))
        .collect();
    log::info!(
        "removable drives without a disk, not listed: {}",
        letters.join(" ")
    );
}

/// Whether the drive `letter` is a removable one that is not a floppy drive: one that may hold a
/// disk, and is asked what it holds ([`Media`]).
fn removable_disk(letter: char) -> bool {
    let root_w = wide(format!("{letter}:\\"));
    // SAFETY: root_w is NUL-terminated. GetDriveTypeW reads local mount info only.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
    drive_type == DRIVE_REMOVABLE && !looks_like_floppy(letter, dos_device(letter).as_deref())
}

/// Logs the removable drives listed though they can't be read, once per change (the list reloads
/// often), so a drive in a report can be explained (#1516).
fn log_unreadable_drives(mask: u32) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static LAST: AtomicU32 = AtomicU32::new(0);
    if LAST.swap(mask, Ordering::Relaxed) == mask || mask == 0 {
        return;
    }
    let letters: Vec<String> = (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:", char::from(b'A' + i)))
        .collect();
    log::info!(
        "removable drives that can't be read, listed: {}",
        letters.join(" ")
    );
}

/// A drive that takes longer than this to give the drive list its label and free space is logged.
const SLOW_DRIVE: std::time::Duration = std::time::Duration::from_millis(500);

/// Logs the drives that were slow to answer the drive list (`slow`, by letter, their bits in
/// `mask`), once per change of which ones (the list reloads often). A drive that shows as a local
/// disk but answers like a network one (a cloud drive mounted as a disk) is asked directly, with
/// no time limit, so a report can tell such drives from the rest (#1409).
fn log_slow_drives(mask: u32, slow: &[(char, std::time::Duration)]) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static LAST: AtomicU32 = AtomicU32::new(0);
    if LAST.swap(mask, Ordering::Relaxed) == mask || mask == 0 {
        return;
    }
    log::info!(
        "drives slow to answer the drive list: {}",
        slow_drives(slow)
    );
}

/// `P: 5400 ms, W: 2100 ms`.
fn slow_drives(slow: &[(char, std::time::Duration)]) -> String {
    slow.iter()
        .map(|(letter, took)| format!("{letter}: {} ms", took.as_millis()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a removable drive says when asked for its free space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Media {
    /// Free and total bytes.
    Space(u64, u64),
    /// A BitLocker drive that is locked: there is a disk, which gives nothing until unlocked.
    Locked,
    /// An empty slot, or a disk with nothing to read.
    None,
    /// A disk that is there and can't be read (not formatted, damaged), or that didn't answer in
    /// time: File Explorer lists it, and says why on opening it (#1516).
    Unreadable,
}

/// What a failed space query says about the drive.
fn media_of(space: windows::core::Result<Option<(u64, u64)>>) -> Media {
    match space {
        Ok(Some((free, total))) => Media::Space(free, total),
        Err(e) if e.code() == windows::Win32::Foundation::FVE_E_LOCKED_VOLUME => Media::Locked,
        Ok(None) => Media::None,
        Err(e) if no_disk(e.code()) => Media::None,
        Err(_) => Media::Unreadable,
    }
}

/// Whether `code`, the answer of a space query, is what a drive without a disk says. Anything
/// else is a disk that is there and fails. File Explorer's "Hide empty drives" (on unless the user
/// turns it off) hides the first kind only.
fn no_disk(code: windows::core::HRESULT) -> bool {
    use windows::Win32::Foundation::{
        ERROR_DEVICE_NOT_CONNECTED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE,
        ERROR_NO_MEDIA_IN_DRIVE, ERROR_NOT_READY, ERROR_PATH_NOT_FOUND,
    };
    [
        ERROR_NOT_READY,
        ERROR_NO_MEDIA_IN_DRIVE,
        ERROR_DEVICE_NOT_CONNECTED,
        ERROR_FILE_NOT_FOUND,
        ERROR_PATH_NOT_FOUND,
        ERROR_INVALID_DRIVE,
    ]
    .iter()
    .any(|error| error.to_hresult() == code)
}

/// Free and total bytes on removable media, if any is inserted, without the "insert a disk" prompt.
fn media_space(root: &[u16]) -> Option<(u64, u64)> {
    match media(root) {
        Media::Space(free, total) => Some((free, total)),
        Media::Locked | Media::None | Media::Unreadable => None,
    }
}

/// What the drive at `root` holds, without the "insert a disk" prompt.
fn media(root: &[u16]) -> Media {
    media_of(query_space_quiet(root))
}

/// [`query_space`] without the "insert a disk" prompt.
fn query_space_quiet(root: &[u16]) -> windows::core::Result<Option<(u64, u64)>> {
    use windows::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SetThreadErrorMode, THREAD_ERROR_MODE,
    };
    let mut previous = THREAD_ERROR_MODE(0);
    // SAFETY: changes only this thread's error mode and restores it; previous is an out param.
    let changed =
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&raw mut previous)) }.is_ok();
    let space = query_space(root);
    if changed {
        // Ignored: putting back the mode just read can't reasonably fail, and there is nothing
        // else to restore if it did.
        // SAFETY: restores the previous mode.
        let _ = unsafe { SetThreadErrorMode(previous, None) };
    }
    space
}

/// Why the drive at `root`, which couldn't be listed, can't be read, from what a space query
/// answers; `None` when it answers (the failure was something else) or says nothing useful.
fn fault_of(space: windows::core::Result<Option<(u64, u64)>>) -> Option<crate::shell::DriveFault> {
    use crate::shell::DriveFault;
    use windows::Win32::Foundation::{ERROR_UNRECOGNIZED_MEDIA, ERROR_UNRECOGNIZED_VOLUME};
    let e = space.err()?;
    if e.code() == windows::Win32::Foundation::FVE_E_LOCKED_VOLUME {
        return None;
    }
    if [ERROR_UNRECOGNIZED_VOLUME, ERROR_UNRECOGNIZED_MEDIA]
        .iter()
        .any(|error| error.to_hresult() == e.code())
    {
        return Some(DriveFault::Unformatted);
    }
    Some(DriveFault::Unreadable(e.message()))
}

/// How long the drive list waits for an optical drive to say whether it holds a disc. A drive
/// that spins up slowly just shows no free space instead of holding up the list (#647).
const OPTICAL_SPACE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// Free and total bytes of the disc in an optical drive, and its name (#2317); `None` for an empty
/// drive, a disc that answers nothing, or a drive that takes longer than [`OPTICAL_SPACE_WAIT`]
/// (the query then finishes by itself on its thread). Never shows the "insert a disk" prompt.
fn optical_disc(root: &[u16]) -> Option<((u64, u64), Option<String>)> {
    let root = root.to_vec();
    let (tx, rx) = std::sync::mpsc::channel();
    crate::platform::spawn_thread("optical-space", move || {
        // Named only once it answered, so an empty drive is asked for nothing more.
        let disc = media_space(&root).map(|space| (space, volume_label(&root)));
        let _ = tx.send(disc);
    });
    rx.recv_timeout(OPTICAL_SPACE_WAIT).ok().flatten()
}

/// Asks every job at once, each on a thread of its own, and gives the answers in the order of the
/// jobs: `None` for one that didn't answer within `wait` of the start (its thread finishes by
/// itself). A failing drive can take many seconds to answer; it must hold up neither the others nor
/// the list for longer than that (#1516).
fn probe_within<K, T>(
    jobs: Vec<K>,
    wait: std::time::Duration,
    probe: impl Fn(K) -> T + Send + Sync + 'static,
) -> Vec<Option<T>>
where
    K: Send + 'static,
    T: Send + 'static,
{
    let count = jobs.len();
    let probe = std::sync::Arc::new(probe);
    let (tx, rx) = std::sync::mpsc::channel();
    for (ix, job) in jobs.into_iter().enumerate() {
        let (tx, probe) = (tx.clone(), std::sync::Arc::clone(&probe));
        crate::platform::spawn_thread("drive-probe", move || {
            let _ = tx.send((ix, probe(job)));
        });
    }
    drop(tx);
    let deadline = std::time::Instant::now() + wait;
    let mut answers: Vec<Option<T>> = (0..count).map(|_| None).collect();
    for _ in 0..count {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok((ix, answer)) => answers[ix] = Some(answer),
            Err(_) => break,
        }
    }
    answers
}

/// How long the drive list waits for the removable drives to say what they hold. One that takes
/// longer is listed as one that can't be read, and the list goes on without it (#1516).
const MEDIA_WAIT: std::time::Duration = std::time::Duration::from_millis(2000);

/// How a drive's free space is read for its card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpaceRead {
    /// Plain query: a fixed disk answers at once.
    Direct,
    /// Guarded query with a time limit: an optical drive may be empty or slow.
    Optical,
    /// Not asked here (network, floppy, other), or already read as removable media.
    Skip,
}

/// Which way a drive of `drive_type` has its space read.
const fn space_read(drive_type: u32) -> SpaceRead {
    match drive_type {
        DRIVE_FIXED => SpaceRead::Direct,
        DRIVE_CDROM => SpaceRead::Optical,
        _ => SpaceRead::Skip,
    }
}

/// The user profile folder is labelled with its own name (the account name, as in Explorer's
/// navigation pane), so it isn't confused with the Home page. Falls back to "User folder".
pub(crate) fn profile_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| t!("place.profile").into_owned())
}

/// (free, total) bytes for a drive root. Meant for fixed drives; network and removable drives
/// can block.
fn disk_space(root: &[u16]) -> Option<(u64, u64)> {
    query_space(root).ok().flatten()
}

/// As [`disk_space`], with the reason a drive gave nothing.
fn query_space(root: &[u16]) -> windows::core::Result<Option<(u64, u64)>> {
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: root is a NUL-terminated "X:\" wide string; both out pointers are valid.
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(root.as_ptr()),
            Some(&raw mut free),
            Some(&raw mut total),
            None,
        )
    }?;
    Ok((total > 0).then_some((free, total)))
}

/// Bytes this user may still write on the drive holding the existing folder `dir` (quotas
/// included). Can block on a network drive: not for the UI thread.
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    let dir = arke_core::wide(dir.as_os_str());
    let mut free = 0u64;
    // SAFETY: dir is NUL-terminated; the out pointer is valid.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(dir.as_ptr()), Some(&raw mut free), None, None) }.ok()?;
    Some(free)
}

/// The ProgID of the program `path` opens with by default, for its extension and the user's
/// choice. `None` without an extension or an association. Reads the registry; not for the UI
/// thread.
fn handler_progid(path: &Path) -> Option<String> {
    use windows::Win32::UI::Shell::ASSOCSTR_PROGID;
    handler_string(path, ASSOCSTR_PROGID)
}

/// The program file `path` opens with by default, for its extension and the user's choice.
/// `None` as for [`handler_progid`], and for a handler that is no program file (a packaged app, a
/// COM handler). Reads the registry; not for the UI thread.
fn handler_exe(path: &Path) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::ASSOCSTR_EXECUTABLE;
    handler_string(path, ASSOCSTR_EXECUTABLE).map(PathBuf::from)
}

/// Before `path` goes to a program the user picked: for an archive that may be File Explorer, whose
/// window "Open folders in Arke" must leave alone.
fn note_archive_opened(path: &Path) {
    let name = path.file_name().map(|name| name.to_string_lossy());
    if name.is_some_and(|name| arke_core::archive::archive_kind(&name).is_some()) {
        takeover::note_archive_opened(path);
    }
}

/// What Windows' association for `path`'s extension says about its default program (`what`).
fn handler_string(path: &Path, what: windows::Win32::UI::Shell::ASSOCSTR) -> Option<String> {
    use windows::Win32::UI::Shell::{ASSOCF_NONE, AssocQueryStringW};
    use windows::core::PWSTR;
    debug_assert!(!arke_core::fs::is_ui_thread());
    let ext = path.extension()?;
    let assoc = wide(std::ffi::OsString::from(format!(
        ".{}",
        ext.to_string_lossy()
    )));
    // A program's full path may be long.
    let mut buffer = [0u16; 1024];
    let mut len = 1024u32;
    // SAFETY: `assoc` is NUL-terminated; the buffer holds `len` characters.
    let asked = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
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
    let end = (len as usize).saturating_sub(1).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..end]);
    (!text.is_empty()).then_some(text)
}

impl Shell for WinShell {
    fn quick_access_pinned(&self) -> Option<Vec<PathBuf>> {
        quick_access::read_pins()
    }

    fn drives_now(&self) -> Option<Vec<(PathBuf, u32)>> {
        arke_platform::windows::drives_now()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the sidebar's places listed top to bottom"
    )]
    fn load_places(&self) -> Vec<Place> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "load_places must not run on the UI thread"
        );
        let mut places = Vec::new();
        let folders: [(&str, KnownFolder); 7] = [
            ("place.profile", KnownFolder::Profile),
            ("place.desktop", KnownFolder::Desktop),
            ("place.downloads", KnownFolder::Downloads),
            ("place.documents", KnownFolder::Documents),
            ("place.pictures", KnownFolder::Pictures),
            ("place.music", KnownFolder::Music),
            ("place.videos", KnownFolder::Videos),
        ];
        for (label, known) in folders {
            if let Some(path) = known_folder(known_folder_id(known)) {
                let label = if known == KnownFolder::Profile {
                    profile_label(&path)
                } else {
                    t!(label).into_owned()
                };
                places.push(Place {
                    label,
                    path,
                    kind: PlaceKind::Folder(known),
                });
            }
        }
        // Cloud folders such as OneDrive go before drives, as in Windows Explorer.
        let (roots, pinned) = (cloud_roots(), pinned_cloud_folders());
        let cloud = crate::cloud_places::pick(&roots, &pinned);
        log_cloud_folders(&roots, &pinned, &cloud);
        places.extend(cloud.into_iter().map(|(label, path)| Place {
            label,
            path,
            kind: PlaceKind::Cloud,
        }));

        let mask = listed_drives();
        // The removable drives are asked what they hold all at once, with a limit: a failing one
        // can take many seconds, and must not hold up the others (#1516).
        let removable: Vec<u8> = (0..26u8)
            .filter(|&i| mask & (1 << i) != 0 && removable_disk(char::from(b'A' + i)))
            .collect();
        let answers = probe_within(removable.clone(), MEDIA_WAIT, |i| {
            media(&wide(format!("{}:\\", char::from(b'A' + i))))
        });
        let mut asked = [None; 26];
        for (i, answer) in removable.into_iter().zip(answers) {
            asked[usize::from(i)] = Some(answer.unwrap_or(Media::Unreadable));
        }
        // Removable drives left out for having no disk, logged when that set changes.
        let mut hidden = 0u32;
        // Removable drives listed though they can't be read, logged likewise.
        let mut unreadable_mask = 0u32;
        // Drives slow to give their label and space, logged when that set changes (#1409).
        let (mut slow, mut slow_mask) = (Vec::new(), 0u32);
        let mut discs = Vec::new();
        for i in 0..26u8 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let started = std::time::Instant::now();
            let letter = char::from(b'A' + i);
            let root = format!("{letter}:\\");
            let root_w = wide(&root);
            // SAFETY: root_w is NUL-terminated. GetDriveTypeW reads local mount info only.
            let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
            // Floppy drives are listed like Explorer does, disk or not, and never read: asking a
            // floppy for its free space spins the drive (#125).
            let floppy = drive_type == DRIVE_REMOVABLE
                && looks_like_floppy(letter, dos_device(letter).as_deref());
            // Skip empty removable slots (card readers, USB): opening them only gives "device not
            // ready", and Explorer hides them too. Empty slots answer without a disk prompt.
            // A locked BitLocker stick is no empty slot: Explorer lists it, to unlock it (#1450).
            // One that is there and can't be read is listed too, as Explorer lists it, and opening
            // it says why (#1516).
            let mut unreadable = false;
            let removable_space = if let Some(answer) = asked[usize::from(i)] {
                match answer {
                    Media::Space(free, total) => Some((free, total)),
                    Media::Locked => None,
                    Media::Unreadable => {
                        unreadable = true;
                        unreadable_mask |= 1 << i;
                        None
                    }
                    Media::None => {
                        hidden |= 1 << i;
                        continue;
                    }
                }
            } else {
                None
            };
            let (disc_space, disc_label) = match space_read(drive_type) {
                SpaceRead::Optical => optical_disc(&root_w),
                SpaceRead::Direct | SpaceRead::Skip => None,
            }
            .map_or((None, None), |(space, label)| (Some(space), label));
            // Labels for fixed drives, and for removable ones that just answered with their media
            // (an empty slot was left out above, so reading it asks for nothing, #315); a disc's
            // came with its space. Network drives can block.
            let (label, remote) = match drive_type {
                DRIVE_REMOVABLE if floppy => (t!("drive.floppy").into_owned(), false),
                DRIVE_FIXED => (
                    volume_label(&root_w).unwrap_or_else(|| t!("drive.local").into_owned()),
                    false,
                ),
                // A remembered mapped drive that isn't connected has no root (listed by
                // `listed_drives`, any provider); named from the stored mapping, like a connected one.
                DRIVE_REMOTE | DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR => (
                    // Like File Explorer: custom label or "share (\\server)"; no network access
                    crate::platform::windows::net::mapped_drive_label(letter)
                        .unwrap_or_else(|| t!("drive.network").into_owned()),
                    true,
                ),
                // Not asked for its label when it can't be read: that could take as long again.
                DRIVE_REMOVABLE if unreadable => (t!("drive.removable").into_owned(), false),
                DRIVE_REMOVABLE => (
                    volume_label(&root_w).unwrap_or_else(|| t!("drive.removable").into_owned()),
                    false,
                ),
                DRIVE_CDROM => (
                    disc_label.unwrap_or_else(|| t!("drive.cdrom").into_owned()),
                    false,
                ),
                _ => (t!("drive.other").into_owned(), false),
            };
            let space = match space_read(drive_type) {
                SpaceRead::Direct => disk_space(&root_w),
                SpaceRead::Optical => disc_space,
                SpaceRead::Skip => None,
            }
            .or(removable_space);
            let took = started.elapsed();
            if took >= SLOW_DRIVE {
                slow.push((letter, took));
                slow_mask |= 1 << i;
            }
            let place = Place {
                label: format!("{label} ({letter}:)"),
                path: PathBuf::from(root),
                kind: PlaceKind::Drive { remote, space },
            };
            // Optical drives after the others, whatever their letters (#1100).
            if drive_type == DRIVE_CDROM {
                discs.push(place);
            } else {
                places.push(place);
            }
        }
        places.extend(discs);
        log_hidden_drives(hidden);
        log_unreadable_drives(unreadable_mask);
        log_slow_drives(slow_mask, &slow);
        places.extend(network_shortcuts());
        places.extend(wsl_distros().into_iter().map(wsl_place));
        places
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one ShellExecuteEx call and what it is handed, step by step, timed"
    )]
    fn open(&self, path: &Path, sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open must not run on the UI thread"
        );
        // Past `MAX_PATH` ShellExecuteEx cuts the path, and `…\abcdefg.zip` was opened as `…\ab`
        // (#645): it gets a form short enough that keeps the file's own name.
        let shown = long_path::shell_form(path);
        let file = wide(shown.as_os_str());
        // SAFETY: initializes STA on this dedicated background thread; ShellExecuteEx needs COM.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // With no form short enough (no 8.3 names, as on many shares), by its item instead (#712).
        let item = arke_core::path::over_max_path(&shown)
            .then(|| long_path::shell_item(path))
            .flatten();
        let dir = shown
            .parent()
            .filter(|_| item.is_none())
            .map(|p| wide(p.as_os_str()));
        // The folder view it is opened from, so Photos and the like can step through the folder
        // in this order (`platform/src/windows/viewsite.rs`). Packaged apps only: handed a folder
        // view, Windows Photo Viewer stays on "Loading..." (#412); it gets the folder's pictures
        // instead (`photo_viewer.rs`).
        // How long each step took, for the log line below: an open slow in one folder only
        // (#1059) shows which step it waited in.
        let started = std::time::Instant::now();
        let mut handler = None;
        let site = sort
            .filter(|_| {
                let progid = handler_progid(path);
                let wanted =
                    crate::platform::windows::viewsite::handler_wants_site(progid.as_deref());
                handler = Some((progid, wanted));
                wanted
            })
            .and_then(|sort| crate::platform::windows::viewsite::site(path, sort.keys()));
        let prepared = started.elapsed();
        let class = item
            .is_none()
            .then(|| previous_version_class(path))
            .flatten();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // NOASYNC: return only when done, since this thread exits right after.
            // LOG_USAGE: this open is the user's own, so the Shell may count it as usage.
            fMask: SEE_MASK_NOASYNC
                | SEE_MASK_FLAG_LOG_USAGE
                | if site.is_some() {
                    SEE_MASK_FLAG_HINST_IS_SITE
                } else {
                    0
                }
                | if item.is_some() {
                    SEE_MASK_INVOKEIDLIST
                } else {
                    0
                }
                | if class.is_some() {
                    windows::Win32::UI::Shell::SEE_MASK_CLASSNAME
                } else {
                    0
                },
            lpClass: class
                .as_ref()
                .map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
            lpFile: if item.is_some() {
                PCWSTR::null()
            } else {
                PCWSTR(file.as_ptr())
            },
            lpIDList: item
                .as_ref()
                .map_or(std::ptr::null_mut(), |i| i.as_ptr().cast_mut().cast()),
            lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            hInstApp: site
                .as_ref()
                .map_or_else(HINSTANCE::default, |s| HINSTANCE(s.as_raw())),
            ..Default::default()
        };
        let in_order = sort
            .zip(handler.as_ref().and_then(|(progid, _)| progid.as_deref()))
            .filter(|_| item.is_none() && class.is_none())
            .is_some_and(|(sort, progid)| {
                photo_viewer::open_in_order(path, progid, sort.keys()).unwrap_or_else(|e| {
                    log::info!("{} opens without its folder: {e}", path.display());
                    false
                })
            });
        let result = if in_order {
            Ok(())
        } else {
            // SAFETY: the string pointers in info live until the end of the function, and so does
            // the site, which the shell only borrows for the call.
            unsafe { ShellExecuteExW(&raw mut info) }
        };
        let executed = started.elapsed();
        drop(site);
        if result.is_ok() && records_as_recent(path) {
            // File Explorer does this for the files it opens; the Shell then lists the file in the
            // Recent items and in the opening app's taskbar jump list (#532). It honors the
            // "Show recently opened items" setting and the NoRecentDocsHistory policy itself.
            let (kind, what) = match &item {
                Some(item) => (SHARD_PIDL.0, item.as_ptr().cast()),
                None => (SHARD_PATHW.0, file.as_ptr().cast()),
            };
            // SAFETY: file is a NUL-terminated wide path, and the item an ID list, that live past
            // the call.
            unsafe { SHAddToRecentDocs(kind as u32, Some(what)) };
        }
        let done = started.elapsed();
        let (progid, wanted) = handler.unwrap_or((None, false));
        log::info!(
            "opened {}: handler {progid:?}, view site {wanted}, by type {}; handler and site {} \
             ms, ShellExecute {} ms, recent items {} ms",
            path.display(),
            class.is_some(),
            prepared.as_millis(),
            executed.saturating_sub(prepared).as_millis(),
            done.saturating_sub(executed).as_millis(),
        );
        // Freed before COM goes.
        drop(item);
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        result.map_err(|e| {
            log::warn!("could not open {}: {e:?}", path.display());
            // Access denied usually means antivirus or policy blocks launching other programs.
            if e.code() == windows::Win32::Foundation::E_ACCESSDENIED {
                ShellError::OpenBlocked(e.into())
            } else {
                ShellError::Os(e.into())
            }
        })
    }

    fn opens_with_arke(&self, path: &Path) -> bool {
        // "Open with › Arke" (or "Always") makes the type's program `Applications\arke.exe`'s
        // command; a type Windows opens with anything else names another program, or none. By
        // name: another copy of Arke (an older install, a portable one) hands the file to this
        // one all the same.
        let Some(program) = handler_exe(path) else {
            return false;
        };
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
        let ours = std::env::current_exe().ok();
        name(&program).is_some_and(|program| ours.as_deref().and_then(name) == Some(program))
    }

    fn opens_as_folder(&self, path: &Path) -> bool {
        arke_core::takeover::archive_opens_as_folder(
            handler_progid(path).as_deref(),
            handler_exe(path).as_deref(),
        )
    }

    fn open_many(
        &self,
        paths: &[PathBuf],
        sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open_many must not run on the UI thread"
        );
        // Files that open with the same program go to it in one call (#747), from whichever
        // folders they are in (search results, #1979). What starts by itself (programs, scripts,
        // shortcuts), and paths past `MAX_PATH` (which `open` shortens), open one by one as
        // before.
        let groups = crate::shell::open_groups(paths, |path| {
            if crate::shell::runs_itself(path) || path.as_os_str().len() >= 240 {
                return None;
            }
            handler_progid(path).map(|progid| progid.to_lowercase())
        });
        let mut failed = Vec::new();
        for group in groups {
            if let [single] = group.as_slice() {
                if let Err(error) = self.open(single, sort) {
                    failed.push((single.clone(), error));
                }
                continue;
            }
            if open_group(&group) {
                continue;
            }
            // Files from several folders that couldn't go together: each folder's files in one
            // call, as before #1979, so they never fare worse than they did.
            let folders = crate::shell::open_groups(&group, |p| p.parent().map(Path::to_path_buf));
            // One folder: that is what was just tried.
            let several = folders.len() > 1;
            for part in folders {
                if several && part.len() > 1 && open_group(&part) {
                    continue;
                }
                // No default verb for all of them (or the Shell refused): one by one, as
                // before, so each gets its own error or "Open with" prompt.
                for path in &part {
                    if let Err(error) = self.open(path, sort) {
                        failed.push((path.clone(), error));
                    }
                }
            }
        }
        failed
    }

    fn expand_env(&self, input: &str) -> String {
        let trimmed = input.trim();
        let input = if let Some(rest) = trimmed.strip_prefix('~') {
            format!("%USERPROFILE%{rest}")
        } else {
            trimmed.to_owned()
        };
        if !input.contains('%') {
            return input;
        }
        let src = wide(&input);
        let mut buf = vec![0u16; 1024];
        // SAFETY: src is NUL-terminated and buf is writable. Reads this process's environment only.
        let n = unsafe { ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
        if n == 0 || n > buf.len() {
            return input;
        }
        String::from_utf16_lossy(&buf[..n.saturating_sub(1)])
    }

    fn format_time(&self, time: SystemTime) -> String {
        format_local_time(time, false).unwrap_or_default()
    }

    fn format_time_long(&self, time: SystemTime) -> String {
        format_local_time(time, true).unwrap_or_default()
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        let (Some(then), Some(now)) = (local_time(time), local_time(SystemTime::now())) else {
            return String::new();
        };
        let wall = |t: &SYSTEMTIME| crate::shell::WallClock {
            year: i64::from(t.wYear),
            month: u32::from(t.wMonth),
            day: u32::from(t.wDay),
            hour: u32::from(t.wHour),
            minute: u32::from(t.wMinute),
        };
        // In the user's regional format (#467).
        crate::shell::short_time_text(wall(&then), wall(&now), |part| match part {
            RegionalPart::Time => regional_time(&then),
            RegionalPart::Date => regional_date(&then, false),
            RegionalPart::MonthDay => regional_month_day(&then),
        })
    }

    fn file_op(&self, op: &FileOp, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op must not run on the UI thread"
        );
        fileops::perform(op, owner, false).map_err(ShellError::from)
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op must not run on the UI thread"
        );
        let (result, undo) = fileops::perform_undoable(op, owner, false);
        (result.map_err(ShellError::from), undo)
    }

    fn drive_key(&self, path: &Path) -> String {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "drive_key must not run on the UI thread"
        );
        let volume = arke_core::watches::volume_key(path).unwrap_or_default();
        match volume.strip_suffix(':').and_then(|l| l.chars().next()) {
            // Two partitions of one disk are one drive.
            Some(letter) if volume.len() == 2 => {
                crate::platform::windows::eject::physical_device(letter).unwrap_or(volume)
            }
            // Shares on one server share its disks.
            _ => volume
                .strip_prefix(r"\\")
                .and_then(|rest| rest.split('\\').next())
                .map_or_else(|| volume.clone(), |server| format!(r"\\{server}")),
        }
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<crate::shell::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op must not run on the UI thread"
        );
        count_size(op, progress);
        let (result, undo) = fileops::perform_tracked(op, owner, progress);
        (result.map_err(ShellError::from), undo)
    }

    fn file_op_settled(
        &self,
        op: &crate::shell::SettledOp,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<crate::shell::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op must not run on the UI thread"
        );
        count_size(&op.op, progress);
        let (result, undo) = fileops::perform_settled(op, owner, progress);
        (result.map_err(ShellError::from), undo)
    }

    fn can_elevate(&self, paths: &[PathBuf]) -> bool {
        // An Arke already running as administrator (UAC off, the built-in Administrator) has
        // nothing more to ask for.
        static UNELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *UNELEVATED.get_or_init(|| !elevation::is_elevated())
            && !paths
                .iter()
                .any(|p| arke_core::site::off_disk(p) || is_network_path(p))
    }

    fn refuses_new(&self, folder: &Path, files: bool, folders: bool) -> Option<std::io::Error> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "refuses_new must not run on the UI thread"
        );
        arke_platform::windows::folder_access::refuses_new(folder, files, folders)
    }

    fn file_op_elevated(
        &self,
        op: &crate::shell::SettledOp,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<crate::shell::OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op_elevated must not run on the UI thread"
        );
        fileops::perform_elevated(op, owner, progress).map_err(ShellError::from)
    }

    fn folder_access(&self, path: &Path) -> crate::shell::FolderAccess {
        use crate::shell::FolderAccess;
        use arke_platform::windows::folder_access::{Access, check};
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "folder_access must not run on the UI thread"
        );
        // Not on a network share (its server's permissions), nor when Arke already runs as
        // administrator (there is nothing more to ask for); not a drive's root either.
        if !self.can_elevate(&[path.to_path_buf()]) || arke_core::path::parent(path).is_none() {
            return FolderAccess::NotDenied;
        }
        match check(path) {
            Access::NotDenied => FolderAccess::NotDenied,
            Access::Grantable => FolderAccess::Grantable,
            Access::Protected(why) => {
                log::info!(
                    "{} is Windows' own ({why:?}): no access offered",
                    path.display()
                );
                FolderAccess::Protected
            }
        }
    }

    fn grant_folder_access(&self, path: &Path) -> Result<crate::shell::AccessGrant, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "grant_folder_access must not run on the UI thread"
        );
        folder_continue::grant(path)
    }

    fn drag_out(
        &self,
        paths: &[PathBuf],
        offers: crate::shell::DragOffers,
        image: Option<&crate::shell::DragImage>,
        after_lost_press: bool,
    ) -> Result<crate::shell::DragOutEnd, ShellError> {
        let _modal = modal_drag();
        fileops::drag_out(paths, offers, image, after_lost_press)
            .map(|outcome| match outcome {
                Some(fileops::DragOutcome::Returned) => crate::shell::DragOutEnd::Returned,
                _ => crate::shell::DragOutEnd::Finished,
            })
            .map_err(ShellError::from)
    }

    fn recycle_drag_ids(
        &self,
        items: &[crate::shell::RecycledItem],
    ) -> Result<crate::shell::RecycleIds, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fileops::recycle_ids(items).map_err(ShellError::from)
    }

    fn drag_out_recycled(
        &self,
        ids: &crate::shell::RecycleIds,
        image: Option<&crate::shell::DragImage>,
        after_lost_press: bool,
    ) -> Result<crate::shell::DragOutEnd, ShellError> {
        let _modal = modal_drag();
        fileops::drag_out_recycled(ids, image, after_lost_press)
            .map(|outcome| match outcome {
                Some(fileops::DragOutcome::Returned) => crate::shell::DragOutEnd::Returned,
                _ => crate::shell::DragOutEnd::Finished,
            })
            .map_err(ShellError::from)
    }

    fn escape_pressed(&self) -> bool {
        fileops::escape_pressed()
    }

    fn covered_at_cursor(&self, owner: Option<WindowRef>) -> bool {
        owner.is_some_and(|h| {
            fileops::other_window_at_cursor(windows::Win32::Foundation::HWND(h.raw() as *mut _))
        })
    }

    fn window_at_cursor(&self) -> Option<(WindowRef, (i32, i32))> {
        fileops::window_at_cursor().map(|(hwnd, at)| (WindowRef::from_raw(hwnd), at))
    }
    fn drag_image(
        &self,
        base: Option<arke_core::thumbs::Thumbnail>,
        request: &crate::shell::DragImageRequest,
    ) -> Option<crate::shell::DragImage> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::dragimage::compose(
            base,
            &request.path,
            request.is_dir,
            request.own_icon,
            request.count,
            request.badge,
        )
    }

    fn undo(
        &self,
        undo: &crate::shell::Undo,
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "undo must not run on the UI thread"
        );
        fileops::undo(undo, owner, false).map_err(ShellError::from)
    }

    fn undo_tracked(
        &self,
        undo: &crate::shell::Undo,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<crate::shell::OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "undo must not run on the UI thread"
        );
        fileops::undo_tracked(undo, owner, progress).map_err(ShellError::from)
    }

    fn recycle_bin_watch_dirs(&self) -> Vec<PathBuf> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::recycle::watch_dirs()
    }

    fn recycle_bin_holds_any(&self) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::recycle::holds_any()
    }

    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<crate::shell::RecycledItem>) -> bool,
    ) -> Result<usize, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::recycle::list_each(found).map_err(ShellError::from)
    }

    fn recycle_restore(
        &self,
        items: &[crate::shell::RecycledItem],
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let back = items
            .iter()
            .map(|item| {
                // The original folder may be gone; recreate it, as Explorer's restore does, and
                // tell Explorer windows about it.
                if let Err(error) = shell_notify::make_folders(&item.from) {
                    log::debug!("restore: {} can't be made: {error}", item.from.display());
                }
                crate::shell::PutBack {
                    now: item.now.clone(),
                    parent: item.from.clone(),
                    name: item.name.clone(),
                }
            })
            .collect();
        fileops::undo(&crate::shell::Undo::PutBack(back), owner, false).map_err(ShellError::from)
    }

    fn recycle_purge(
        &self,
        items: &[crate::shell::RecycledItem],
        progress: &crate::shell::OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fileops::purge_recycled(items, progress).map_err(ShellError::from)
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fileops::set_clipboard_files(files).map_err(ShellError::from)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fileops::clipboard_files().map_err(ShellError::from)
    }

    fn clipboard_virtual_files(
        &self,
    ) -> Result<Option<crate::platform::windows::virtual_drop::VirtualDrop>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::virtual_drop::clipboard_virtual_files().map_err(ShellError::from)
    }

    fn set_clipboard_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
    ) -> Result<u32, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        remote_clip::set_clipboard(items)
    }

    fn clipboard_is_remote(&self, seq: u32) -> bool {
        remote_clip::clipboard_is(seq)
    }

    fn drag_out_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
        image: Option<&crate::shell::DragImage>,
        after_lost_press: bool,
        copies: &flume::Sender<crate::remote_shell::DropCopy>,
    ) -> Result<crate::shell::DragOutEnd, ShellError> {
        let outcome = remote_clip::drag_out(items, image, after_lost_press, copies)?;
        Ok(match outcome {
            Some(fileops::DragOutcome::Returned) => crate::shell::DragOutEnd::Returned,
            _ => crate::shell::DragOutEnd::Finished,
        })
    }

    fn clear_clipboard_if(&self, seq: u32) {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fileops::clear_clipboard_if(seq);
    }

    fn clipboard_seq(&self) -> u32 {
        fileops::clipboard_seq()
    }

    fn clipboard_has_files(&self) -> bool {
        fileops::clipboard_has_files()
    }

    fn clipboard_has_paths(&self) -> bool {
        fileops::clipboard_has_paths()
    }

    fn clipboard_has_data(&self) -> bool {
        fileops::clipboard_has_data()
    }

    fn clipboard_data(&self) -> Result<Option<crate::shell::ClipboardData>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fileops::clipboard_data().map_err(ShellError::from)
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::icons::is_local_disk(path)
    }

    fn is_fixed_disk(&self, path: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::icons::is_fixed_disk(path)
    }

    fn has_recycle_bin(&self, path: &Path) -> bool {
        crate::platform::windows::recycle::has_recycle_bin(path)
    }

    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::icons::file_icon(path, size)
    }

    fn file_icon_again(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::icons::file_icon_again(path, size)
    }

    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::dragimage::registered_type_icon(ext, px)
    }

    fn system_icon(
        &self,
        of: &crate::shell::SystemIcon,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        use arke_platform::windows::system_icons as icons;

        use crate::shell::SystemIcon;
        debug_assert!(!arke_core::fs::is_ui_thread());
        match of {
            SystemIcon::Folder => icons::folder(px),
            SystemIcon::Known(folder) => icons::known_folder(known_folder_id(*folder), px),
            SystemIcon::Type(ext) => icons::of_type(ext, px),
            // Asked about a drive that isn't connected, the shell may look for its server; Arke's
            // own icon has the cross for it (#1972).
            SystemIcon::Drive(root) if net::is_unconnected(root) => None,
            SystemIcon::Drive(root) => icons::drive(root, px),
        }
    }

    fn app_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::icons::default_app_icon(ext, px)
    }

    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::thumb_host::video_thumbnail(path, max_side)
            .map_err(|e| ShellError::Host(e.to_string()))
    }

    fn cloud_thumbnail(&self, path: &Path, max_side: u32) -> Result<CloudThumb, ShellError> {
        static LOGGED: arke_core::once::Seen = arke_core::once::Seen::new();
        debug_assert!(!arke_core::fs::is_ui_thread());
        // OneDrive makes an online-only file's thumbnail from its server, as File Explorer shows
        // it (asked 2026-12: about a second for a file not seen before, which stays online-only);
        // other sync clients may download the whole file to make one, so for theirs only what
        // the thumbnail cache already holds.
        let onedrive = in_onedrive(path);
        if LOGGED.first(if onedrive { "asked" } else { "cached" }) {
            let from = if onedrive {
                "OneDrive"
            } else {
                "Windows' thumbnail cache alone (not in a OneDrive folder)"
            };
            log::info!(
                "cloud thumbnail: {} and its like from {from}",
                path.display()
            );
        }
        crate::thumb_host::cloud_thumbnail(path, max_side, !onedrive)
            .map_err(|e| ShellError::Host(e.to_string()))
    }

    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::thumb_host::media_details(path).map_err(|e| ShellError::Host(e.to_string()))
    }

    fn open_video(&self, path: &Path, max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        // An unknown adapter (no window has rendered yet) makes the host report an error, and
        // Quick Look shows the poster frame.
        let adapter = gpui_windows::adapter_luid().unwrap_or(0);
        Some(crate::video_host::open(path, adapter, max))
    }

    fn icon_resource(
        &self,
        path: &Path,
        index: i32,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::icons::resource_icon(path, index, px)
    }

    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
    ) -> Result<crate::shell::ShellMenu, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::shell_host::query(paths, background, extended)
    }

    fn shell_menu_prefetch(&self) -> bool {
        crate::shell_host::isolated()
    }

    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        client_point: (i32, i32),
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::shell_host::invoke(session, id, client_point, owner)
    }

    fn share(
        &self,
        files: Vec<PathBuf>,
        title: &str,
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        let owner = owner.ok_or(ShellError::Unsupported)?;
        arke_platform::windows::share::share(files, title, owner).map_err(ShellError::from)
    }

    fn release_shell_menu(&self, session: u64) {
        crate::shell_host::release(session);
    }

    fn network_shared(&self, folder: &Path) -> Option<bool> {
        use arke_platform::windows::network_share;
        let here = !arke_core::fs::is_network_path(folder) && network_share::can_share();
        here.then(|| network_share::is_shared(folder))
    }

    fn share_on_network(&self, folder: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        arke_platform::windows::network_share::share_folder(folder, owner).map_err(ShellError::from)
    }

    fn fill_shell_submenu(
        &self,
        session: u64,
        index: u32,
    ) -> Result<Vec<crate::shell::ShellMenuEntry>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::shell_host::fill_submenu(session, index)
    }

    fn shell_menu_kind(&self, paths: &[PathBuf], background: bool) -> Option<String> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::menu_parts::item_kind(paths, background)
    }

    fn packaged_item_types(&self, clsid: &str) -> Vec<String> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::packaged::item_types(clsid)
    }

    fn com_class_registered(&self, clsid: &str) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::packaged::class_registered(clsid)
    }

    fn packaged_commands(&self, kind: &str) -> Vec<String> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::packaged::commands_kept()
            .iter()
            .filter(|(_, types)| crate::shell::kind_matches(types, kind))
            .map(|(clsid, _)| clsid.clone())
            .collect()
    }

    fn packaged_commands_of_type(&self, kind: &str) -> Vec<String> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::packaged::commands_kept()
            .iter()
            .filter(|(_, types)| types.iter().any(|t| t.eq_ignore_ascii_case(kind)))
            .map(|(clsid, _)| clsid.clone())
            .collect()
    }

    fn blocked_shell_extensions(&self) -> Arc<[String]> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::menu_parts::blocked_extensions()
    }

    fn new_file_types(&self) -> crate::shell::NewTypes {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::shell_new::types()
    }

    fn fill_new_file(&self, path: &Path, fill: &crate::shell::NewFill) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::shell_new::fill(path, fill).map_err(ShellError::Io)
    }

    fn shell_menu_handlers(
        &self,
        paths: &[PathBuf],
        background: bool,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::shell_host::menu_handlers(paths, background)
    }

    fn shell_menu_handler(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
        handler: &crate::shell::MenuHandler,
        group: u64,
    ) -> Result<(crate::shell::ShellMenu, std::time::Duration), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::shell_host::query_handler(paths, background, extended, handler, group)
    }

    fn shell_drop_handlers(
        &self,
        folder: &Path,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::shell_host::drop_menu_handlers(folder)
    }

    fn shell_drop_handler(
        &self,
        paths: &[PathBuf],
        folder: &Path,
        handler: &crate::shell::MenuHandler,
        group: u64,
    ) -> Result<(crate::shell::ShellMenu, std::time::Duration), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::shell_host::query_drop_handler(paths, folder, handler, group)
    }

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fileops::set_clipboard_text(text).map_err(ShellError::from)
    }

    fn solid_state(&self, path: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::fast_copy::solid_state_at(path)
    }

    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        let t = local_time(time)?;
        Some([t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond])
    }

    fn recent_files_enabled(&self) -> bool {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer";
        const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recent_files_enabled must not run on the UI thread"
        );
        // File Explorer's own switch (Folder Options > Privacy), absent means on.
        if read_reg_dword(HKEY_CURRENT_USER, EXPLORER, "ShowRecent") == Some(0) {
            return false;
        }
        // The group policy "Do not keep history of recently opened documents".
        ![HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .any(|hive| {
                read_reg_dword(hive, POLICIES, "NoRecentDocsHistory").is_some_and(|v| v != 0)
            })
    }

    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        use windows::Win32::UI::Shell::FOLDERID_Recent;
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recent_files must not run on the UI thread"
        );
        let Some(dir) = known_folder(&FOLDERID_Recent) else {
            return Vec::new();
        };
        let Ok(read) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        // Each Recent entry is a shortcut; its mtime is when the file was last used.
        let mut links: Vec<(PathBuf, std::time::SystemTime)> = read
            .filter_map(Result::ok)
            .filter(|e| {
                e.path()
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
            })
            .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
            .collect();
        links.sort_by_key(|l| std::cmp::Reverse(l.1));
        let mut out: Vec<crate::home::RecentFile> = Vec::new();
        for (link, used) in links {
            if out.len() >= limit {
                break;
            }
            let Some((target, is_dir)) = self.shortcut_target(&link) else {
                continue;
            };
            // A file opened by its long-path form is recorded that way: show its usual form.
            let target = arke_core::path::unverbatim(&target);
            if is_dir || out.iter().any(|r| r.path == target) {
                continue;
            }
            out.push(crate::home::RecentFile { path: target, used });
        }
        out
    }

    fn recent_items_paths(&self) -> Option<(PathBuf, PathBuf)> {
        use windows::Win32::UI::Shell::FOLDERID_Recent;
        /// File Explorer's own jump list, which holds Quick Access's pinned and frequent folders
        /// (its AppID's hash names the file).
        const QUICK_ACCESS: &str =
            r"AutomaticDestinations\f01b4d95cf55d32a.automaticDestinations-ms";
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recent_items_paths must not run on the UI thread"
        );
        let dir = known_folder(&FOLDERID_Recent)?;
        let pins = dir.join(QUICK_ACCESS);
        Some((dir, pins))
    }

    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        use windows::Win32::UI::Shell::FOLDERID_Recent;
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "remove_recent_file must not run on the UI thread"
        );
        let Some(dir) = known_folder(&FOLDERID_Recent) else {
            return Ok(());
        };
        let same = |a: &Path, b: &Path| {
            a.to_string_lossy()
                .eq_ignore_ascii_case(&b.to_string_lossy())
        };
        // Every shortcut to the file goes (it can have more than one), and nothing else.
        for entry in std::fs::read_dir(&dir)?.filter_map(Result::ok) {
            let link = entry.path();
            if !link
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
            {
                continue;
            }
            let Some((target, _)) = self.shortcut_target(&link) else {
                continue;
            };
            if same(&arke_core::path::unverbatim(&target), path) {
                std::fs::remove_file(&link)?;
            }
        }
        Ok(())
    }

    fn is_ejectable(&self, root: &Path) -> bool {
        crate::platform::windows::eject::is_ejectable(root)
    }

    fn is_optical(&self, root: &Path) -> bool {
        let root_w = wide(root);
        // SAFETY: root_w is NUL-terminated. GetDriveTypeW reads local mount info only.
        unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) == DRIVE_CDROM }
    }

    fn disc_media(&self, root: &Path) -> crate::shell::DiscMedia {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::platform::windows::optical::media(root)
    }

    fn format_drive(&self, root: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        use windows::Win32::UI::Shell::{SHFMT_ID_DEFAULT, SHFMT_OPT_NONE, SHFormatDrive};
        debug_assert!(!arke_core::fs::is_ui_thread());
        // The drive number: 0 for A:, 2 for C:.
        let letter = root
            .to_string_lossy()
            .chars()
            .next()
            .filter(char::is_ascii_alphabetic)
            .ok_or(ShellError::Unsupported)?;
        let drive = u32::from(letter.to_ascii_uppercase()) - u32::from('A');
        let owner = windows::Win32::Foundation::HWND(owner.map_or(0, WindowRef::raw) as *mut _);
        // SAFETY: shows Windows' modal Format dialog for the drive; owner is Arke's window or null.
        let code = unsafe { SHFormatDrive(owner, drive, SHFMT_ID_DEFAULT, SHFMT_OPT_NONE) };
        format_drive_result(code)
    }

    fn disk_cleanup(&self, root: &Path) -> Result<(), ShellError> {
        let letter = root
            .to_string_lossy()
            .chars()
            .next()
            .filter(char::is_ascii_alphabetic)
            .ok_or(ShellError::Unsupported)?;
        std::process::Command::new("cleanmgr.exe")
            .arg(format!("/d{letter}"))
            .spawn()
            .map(drop)
            .map_err(|e| ShellError::Host(e.to_string()))
    }

    fn drive_look(&self, root: &Path) -> crate::drive_looks::DriveLook {
        debug_assert!(!arke_core::fs::is_ui_thread());
        drive_look::look(root)
    }

    fn drive_icon(&self, root: &Path, read_drive: bool) -> Option<(PathBuf, i32)> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        drive_look::own_icon(root, read_drive)
    }

    fn font_weights(&self, family: &str, locale: &str) -> Vec<(u16, String)> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        fonts::weights(family, locale)
    }

    fn is_drive_locked(&self, root: &Path) -> bool {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "is_drive_locked must not run on the UI thread"
        );
        bitlocker::is_locked(root)
    }

    fn is_drive_unconnected(&self, root: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        net::is_unconnected(root)
    }

    fn drive_fault(&self, root: &Path) -> Option<crate::shell::DriveFault> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "drive_fault must not run on the UI thread"
        );
        fault_of(query_space_quiet(&wide(root)))
    }

    fn run_path_verb(&self, path: &Path, verb: &str) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_path_verb must not run on the UI thread"
        );
        // Run in the menu host, which the item's own shell code is kept in.
        match crate::shell_host::run_drive_verb(path, verb) {
            None => Err(ShellError::HostGone),
            Some(Err(reason)) => Err(ShellError::Host(reason)),
            Some(Ok(())) => Ok(()),
        }
    }

    fn run_disc_default(&self, root: &Path) -> Result<bool, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_disc_default must not run on the UI thread"
        );
        // Only a disc that names a program has a default other than opening it; any other is
        // opened without reading its menu.
        if !root.join("autorun.inf").is_file() {
            return Ok(false);
        }
        // Read in the menu host, which the drive's menu code is kept in.
        match crate::shell_host::run_drive_default(root) {
            None => Err(ShellError::HostGone),
            Some(Err(reason)) => Err(ShellError::Host(reason)),
            Some(Ok(ran)) => Ok(ran),
        }
    }

    fn unlock_drive(&self, root: &Path) -> Result<bool, ShellError> {
        use std::time::{Duration, Instant};
        /// How long Arke waits for the unlock dialog's work to show, and how often it looks.
        const WAIT: Duration = Duration::from_secs(180);
        const EVERY: Duration = Duration::from_millis(1500);
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "unlock_drive must not run on the UI thread"
        );
        // The verb is run in the menu host, which the drive's own menu code is kept in.
        match crate::shell_host::run_drive_verb(root, bitlocker::UNLOCK_VERB) {
            None => return Err(ShellError::HostGone),
            Some(Err(reason)) => return Err(ShellError::Host(reason)),
            Some(Ok(())) => {}
        }
        // The dialog is Windows' own and stays open after the verb is started: the drive is
        // looked at until it lists, as it does once unlocked.
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            std::thread::sleep(EVERY);
            if std::fs::read_dir(root).is_ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "eject_drive must not run on the UI thread"
        );
        Ok(crate::platform::windows::eject::eject_drive(
            root,
            &crate::shell_host::eject_with_verb,
        )?)
    }

    fn eject_with_windows(&self, root: &Path) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "eject_with_windows must not run on the UI thread"
        );
        // In the menu host: the drive's verb loads third-party extensions.
        match crate::shell_host::eject_with_verb(root) {
            Some(Ok(())) => Ok(()),
            Some(Err(reason)) => Err(crate::shell::EjectError::Shell(reason).into()),
            None => Err(ShellError::Unsupported),
        }
    }

    fn choose_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "choose_app must not run on the UI thread"
        );
        note_archive_opened(path);
        let owner = owner.map(|h| windows::Win32::Foundation::HWND(h.raw() as *mut _));
        // SAFETY: initializes STA on this dedicated background thread; ShellExecuteEx needs COM.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // Windows 10 treated the Unknown class's openas as a file nobody can open and showed its
        // old "No program is associated" dialog instead (#239): it asks OpenWith.exe itself.
        // With no form short enough, both would get the path cut at `MAX_PATH`: the item's own
        // "openas", as File Explorer's "Choose another app" (#712).
        let item = arke_core::path::over_max_path(&long_path::shell_form(path))
            .then(|| long_path::shell_item(path))
            .flatten();
        let result = if let Some(item) = item {
            open_item_as(&item, owner)
        } else if supports_mica() {
            open_as(path, owner).or_else(|e| {
                log::warn!(
                    "openas failed for {}, falling back to SHOpenWithDialog: {e:?}",
                    path.display()
                );
                open_with_dialog(path, owner)
            })
        } else {
            use arke_platform::windows::open_with_launcher::Ask;
            ask_launcher(path, owner, Ask::Open).unwrap_or_else(|| open_with_dialog(path, owner))
        };
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        Ok(result?)
    }

    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<crate::shell::TypeApp> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "type_apps must not run on the UI thread"
        );
        // Read in the menu host (Arke creates none of the shell's handler objects); a host that
        // fails or doesn't answer leaves the submenu with "Choose another app".
        let apps = crate::shell_host::open_with_apps(path).unwrap_or_else(|e| {
            log::warn!("can't read the apps for {}: {e}", path.display());
            Vec::new()
        });
        // Their icons are read here as data from the files the host named: the icons' own
        // resources, nothing in the files runs (`icons::resource_icon`).
        apps.into_iter()
            .map(|app| crate::shell::TypeApp {
                icon: app.icon.and_then(|(file, index)| {
                    icons::resource_icon(Path::new(&file), index, icon_px)
                }),
                id: app.id,
                name: app.name,
            })
            .collect()
    }

    fn open_with_type_app(
        &self,
        path: &Path,
        id: &str,
        sort: Option<arke_core::SortSpec>,
    ) -> Result<bool, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open_with_type_app must not run on the UI thread"
        );
        note_archive_opened(path);
        crate::shell_host::open_with_invoke(path, id, sort)
    }

    fn set_default_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "set_default_app must not run on the UI thread"
        );
        let owner = owner.map(|h| windows::Win32::Foundation::HWND(h.raw() as *mut _));
        // SAFETY: initializes STA on this dedicated background thread, as `choose_app` does.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // On Windows 10 (#1019), and on Windows 11 by now (#1865), the documented dialog only says to
        // go to Settings.
        let result = ask_launcher(
            path,
            owner,
            arke_platform::windows::open_with_launcher::Ask::Default,
        )
        .unwrap_or_else(|| set_default_app_dialog(path, owner));
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        Ok(result?)
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        use std::os::windows::process::CommandExt;
        // Console programs get their own window (debug builds of Arke have a console).
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open_terminal must not run on the UI thread"
        );
        let Err(err) = start_terminal(&terminal_folder(dir), None) else {
            return Ok(());
        };
        let console = |program: &str| {
            std::process::Command::new(program)
                .arg("-NoExit")
                .current_dir(dir)
                .creation_flags(CREATE_NEW_CONSOLE)
                .spawn()
        };
        log::info!("no Windows Terminal ({err}): opening PowerShell");
        console("pwsh.exe").or_else(|_| console("powershell.exe"))?;
        Ok(())
    }

    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_in must not run on the UI thread"
        );
        let (program, args) = split_command(command_line);
        // Start PowerShell and cmd through Windows Terminal: launched by a signed host, they avoid
        // antivirus rules that block unknown programs from starting a shell. Else run directly.
        if let Some(wt_args) = through_terminal(program, args, dir)
            && start_terminal(&wt_args, Some(dir)).is_ok()
        {
            return Ok(());
        }
        // Windows Terminal ignores the launch directory; pass it with -d.
        let terminal = program.eq_ignore_ascii_case("wt") || program.eq_ignore_ascii_case("wt.exe");
        let args = if terminal && args.is_empty() {
            terminal_folder(dir)
        } else {
            args.to_string()
        };
        if terminal && start_terminal(&args, Some(dir)).is_ok() {
            return Ok(());
        }
        shell_execute(program, &args, dir)
    }

    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        use std::os::windows::process::CommandExt as _;
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_program must not run on the UI thread"
        );
        // Raw: the arguments are already quoted (`external.rs`), and a template may need text
        // such as `*"list"` exactly as written, which normal argument quoting would rewrite.
        std::process::Command::new(program).raw_arg(args).spawn()?;
        Ok(())
    }

    fn run_command(
        &self,
        program: &Path,
        args: &std::ffi::OsStr,
        dir: &Path,
    ) -> Result<(), ShellError> {
        run_command::run(program, args, dir).map_err(ShellError::from)
    }

    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_with_files must not run on the UI thread"
        );
        program_drop::run_with_files(program, files).map_err(ShellError::from)
    }

    fn write_pipe(&self, pipe: &str, line: &str) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "write_pipe must not run on the UI thread"
        );
        external_pipe::send_line(pipe, line, external_pipe::BUSY_WAIT)?;
        Ok(())
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        roots
            .iter()
            // Removed media doesn't raise the "insert a disk" prompt.
            .filter_map(|root| media_space(&wide(root.as_os_str())).map(|s| (root.clone(), s)))
            .collect()
    }

    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        read_shortcut(path)
    }

    fn shortcut_record(&self, path: &Path) -> Option<(PathBuf, Option<bool>)> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        read_shortcut_record(path)
    }

    fn program_version(&self, path: &Path) -> Option<crate::shell::ProgramVersion> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::windows::program_version::read(path)
    }

    fn kept_tags(&self, path: &Path) -> Vec<crate::shell::Mark> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::windows::tag_mark::read(path)
    }

    fn keep_tags(&self, path: &Path, now: &[crate::shell::Mark], ours: &dyn Fn(&str) -> bool) {
        debug_assert!(!arke_core::fs::is_ui_thread());
        if let Err(err) = arke_platform::windows::tag_mark::write(path, now, ours) {
            log::debug!("tags aren't kept with the item itself: {err}");
        }
    }

    fn file_id(&self, path: &Path) -> Option<crate::shell::FileId> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::windows::tag_mark::file_id(path)
    }

    fn locate(&self, id: crate::shell::FileId, last: &Path) -> crate::shell::Whereabouts {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::windows::tag_mark::locate(id, last)
    }

    fn mark_sources(&self) -> Vec<crate::shell::MarkSource> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        overlay_host::sources()
    }

    fn marks_from(
        &self,
        source: usize,
        dir: &Path,
        items: &[(std::sync::Arc<str>, u32)],
        px: u32,
    ) -> crate::shell::MarksAnswer {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let items: Vec<(PathBuf, u32)> = items
            .iter()
            .map(|(name, attributes)| (dir.join(&**name), *attributes))
            .collect();
        overlay_host::marks(source, &items, px)
    }

    fn follow_marks(&self, dir: &Path, heard: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let following = arke_platform::windows::overlays::follow(dir, heard)?;
        Some(Box::new(following))
    }

    fn file_details(&self, path: &Path) -> crate::shell::FileDetails {
        use std::os::windows::fs::MetadataExt;
        debug_assert!(!arke_core::fs::is_ui_thread());
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return crate::shell::FileDetails::default();
        };
        let size_on_disk = if meta.is_dir() {
            None
        } else if arke_core::entry::is_online_only(meta.file_attributes()) {
            Some(0)
        } else {
            compressed_size(path)
        };
        crate::shell::FileDetails {
            accessed: meta.accessed().ok(),
            size_on_disk,
        }
    }

    fn set_attributes(&self, paths: &[PathBuf], set: u32, clear: u32) -> Result<(), ShellError> {
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
            SetFileAttributesW,
        };
        debug_assert!(!arke_core::fs::is_ui_thread());
        // The bits SetFileAttributes accepts; the rest (folder, reparse point, ...) are not ours.
        for path in paths {
            let name = wide(path.as_os_str());
            // SAFETY: `name` is NUL-terminated and outlives the call.
            let current = unsafe { GetFileAttributesW(PCWSTR(name.as_ptr())) };
            if current == INVALID_FILE_ATTRIBUTES {
                return Err(std::io::Error::last_os_error().into());
            }
            let old = current & SETTABLE;
            let new = (old | set) & !clear;
            if new == old {
                continue;
            }
            let new = if new == 0 { NORMAL } else { new };
            // SAFETY: as above.
            unsafe { SetFileAttributesW(PCWSTR(name.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(new)) }?;
        }
        Ok(())
    }

    fn is_blocked(&self, path: &Path) -> bool {
        debug_assert!(!arke_core::fs::is_ui_thread());
        std::fs::metadata(zone_stream(path)).is_ok()
    }

    fn unblock(&self, path: &Path) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        Ok(std::fs::remove_file(zone_stream(path))?)
    }

    fn default_app(&self, path: &Path) -> Option<String> {
        use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW};
        use windows::core::PWSTR;
        debug_assert!(!arke_core::fs::is_ui_thread());
        let ext = path.extension()?;
        let assoc = wide(std::ffi::OsString::from(format!(
            ".{}",
            ext.to_string_lossy()
        )));
        let mut buffer = [0u16; 260];
        let mut len = 260u32;
        // SAFETY: `assoc` is NUL-terminated; the buffer holds `len` characters.
        let asked = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_FRIENDLYAPPNAME,
                PCWSTR(assoc.as_ptr()),
                PCWSTR::null(),
                Some(PWSTR(buffer.as_mut_ptr())),
                &raw mut len,
            )
        };
        if asked.is_err() {
            return None;
        }
        let end = (len as usize).saturating_sub(1).min(buffer.len());
        let name = String::from_utf16_lossy(&buffer[..end]);
        (!name.is_empty()).then_some(name)
    }

    fn volume_info(&self, root: &Path) -> Option<crate::shell::VolumeInfo> {
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceW;
        debug_assert!(!arke_core::fs::is_ui_thread());
        let root = wide(root.as_os_str());
        let mut label = [0u16; 261];
        let mut system = [0u16; 261];
        // SAFETY: `root` is a NUL-terminated wide string; the buffers are as large as stated.
        unsafe {
            GetVolumeInformationW(
                PCWSTR(root.as_ptr()),
                Some(&mut label),
                None,
                None,
                None,
                Some(&mut system),
            )
            .ok()?;
        }
        let text = |buffer: &[u16]| {
            let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            String::from_utf16_lossy(&buffer[..len])
        };
        let (mut per_cluster, mut per_sector) = (0u32, 0u32);
        // SAFETY: the out parameters are valid for the call.
        let cluster = unsafe {
            GetDiskFreeSpaceW(
                PCWSTR(root.as_ptr()),
                Some(&raw mut per_cluster),
                Some(&raw mut per_sector),
                None,
                None,
            )
        }
        .map_or(0, |()| u64::from(per_cluster) * u64::from(per_sector));
        Some(crate::shell::VolumeInfo {
            label: text(&label),
            file_system: text(&system),
            cluster,
        })
    }

    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "create_shortcuts on the UI thread"
        );
        let _com = crate::platform::windows::fileops::Com::init()?;
        let mut made = Vec::new();
        // The shortcuts made, told to Explorer windows and the desktop when this returns, also
        // after a failure part way.
        let mut told = shell_notify::Pending::default();
        let naming = shortcut_naming();
        for source in sources {
            let path = crate::shell::shortcut_path(source, dest, &naming, Path::exists);
            save_shortcut(source, &path)?;
            told.push(shell_notify::Change::Created {
                path: path.clone(),
                is_dir: false,
            });
            made.push(path);
        }
        Ok(made)
    }

    fn add_to_start(&self, sources: &[PathBuf]) -> Result<Vec<PathBuf>, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "add_to_start on the UI thread"
        );
        let programs = known_folder(&FOLDERID_Programs).ok_or(ShellError::Unsupported)?;
        add_to_apps(sources, &programs)
    }

    fn set_cloud_pin(&self, paths: &[PathBuf], pin: CloudPin) -> Result<(), ShellError> {
        use windows::Win32::Foundation::GENERIC_ACCESS_RIGHTS;
        use windows::Win32::Storage::CloudFilters::{
            CF_PIN_STATE_PINNED, CF_PIN_STATE_UNPINNED, CF_PIN_STATE_UNSPECIFIED,
            CF_SET_PIN_FLAG_NONE, CF_SET_PIN_FLAG_RECURSE, CfSetPinState,
        };
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
        };
        use windows::core::Owned;
        debug_assert!(!arke_core::fs::is_ui_thread());
        // The menu items are hidden without the Cloud Files API; this is the backstop, so a
        // delayed load can't fail.
        if !crate::platform::windows::cloud::available() {
            return Err(ShellError::CloudPin {
                failed: paths
                    .iter()
                    .map(|path| {
                        let name = path.file_name().map_or_else(
                            || path.display().to_string(),
                            |n| n.to_string_lossy().into_owned(),
                        );
                        (
                            name,
                            windows::core::Error::from(
                                windows::Win32::Foundation::ERROR_MOD_NOT_FOUND.to_hresult(),
                            )
                            .into(),
                        )
                    })
                    .collect(),
            });
        }
        let state = match pin {
            CloudPin::Keep => CF_PIN_STATE_PINNED,
            CloudPin::Free => CF_PIN_STATE_UNPINNED,
            CloudPin::Default => CF_PIN_STATE_UNSPECIFIED,
        };
        let set = |path: &Path| {
            // Verbatim: paths of 260 characters and more aren't found otherwise (#1010).
            let path = arke_core::path::verbatim(path);
            let name = wide(path.as_os_str());
            // Attribute rights only, so opening doesn't read content and won't trigger a download.
            // Directories need BACKUP_SEMANTICS.
            // SAFETY: name is NUL-terminated; the handle is closed by the Owned below.
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    GENERIC_ACCESS_RIGHTS(FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    None,
                )
            };
            handle.and_then(|handle| {
                // SAFETY: CreateFileW just opened this handle for us; Owned closes it once, when
                // this closure returns.
                let handle = unsafe { Owned::new(handle) };
                let flags = if path.is_dir() {
                    CF_SET_PIN_FLAG_RECURSE
                } else {
                    CF_SET_PIN_FLAG_NONE
                };
                // SAFETY: handle was just opened and is valid; synchronous call (no OVERLAPPED).
                unsafe { CfSetPinState(*handle, state, flags, None) }
            })
        };
        let denied = windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult();
        // A sync program busy with the folder may refuse for a moment (#1035): the files it
        // refuses are tried again, with at most this many waits for all of them.
        let mut waits = 4;
        let mut failed = Vec::new();
        for path in paths {
            let mut result = set(path);
            while waits > 0 && result.as_ref().is_err_and(|e| e.code() == denied) {
                waits -= 1;
                std::thread::sleep(std::time::Duration::from_millis(500));
                result = set(path);
            }
            if let Err(e) = result {
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                failed.push((name, e.into()));
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(ShellError::CloudPin { failed })
        }
    }

    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        Ok(crate::platform::windows::takeover::reveal_in_explorer(
            path, select,
        )?)
    }

    fn hand_drive_to_explorer(&self, root: &Path) {
        crate::platform::windows::takeover::hand_drive_to_explorer(root);
    }

    fn is_namespace_path(&self, text: &str) -> bool {
        crate::platform::windows::takeover::is_shell_namespace_path(text)
    }

    fn open_namespace_in_explorer(&self, target: &str) -> Result<(), ShellError> {
        Ok(crate::platform::windows::takeover::open_namespace_in_explorer(target)?)
    }

    fn net_probe(&self) -> Option<std::sync::Arc<dyn arke_core::net::NetProbe>> {
        Some(std::sync::Arc::new(
            crate::platform::windows::net::WinNetProbe,
        ))
    }

    fn set_autostart(&self, on: bool) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        set_autostart(on)
    }

    fn set_start_menu(&self, on: bool) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        set_start_menu(on)
    }

    fn taskbar_app_id(&self) -> Option<String> {
        Some(taskbar_identity().0.to_owned())
    }

    fn update_pinned_shortcuts(&self) -> Result<usize, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        update_pinned_shortcuts()
    }

    fn net_connect(&self, request: &crate::shell::NetConnect) -> Result<Option<u32>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        Ok(crate::platform::windows::net::connect(request)?)
    }

    fn net_disconnect(&self, drive: &Path) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        Ok(crate::platform::windows::net::disconnect(drive)?)
    }

    fn add_network_location(&self, share: &Path) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let root = known_folder(&FOLDERID_NetHood).ok_or(ShellError::Unsupported)?;
        make_network_location(&root, &network_location_name(share), share, |lnk, share| {
            write_share_link(lnk, share).map_err(|e| std::io::Error::other(e.to_string()))
        })?;
        Ok(())
    }

    fn map_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        Ok(crate::platform::windows::net::drive_dialog(owner, true)?)
    }

    fn disconnect_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        Ok(crate::platform::windows::net::drive_dialog(owner, false)?)
    }

    fn pick_file(
        &self,
        request: &crate::shell::PickRequest,
        owner: Option<WindowRef>,
    ) -> Result<Option<PathBuf>, ShellError> {
        crate::platform::windows::picker::pick(request, owner).map_err(ShellError::from)
    }

    fn render_pdf(
        &self,
        path: &Path,
        page: u32,
        max: (u32, u32),
    ) -> Result<crate::shell::PdfRender, ShellError> {
        crate::platform::windows::pdf::render_page(path, page, max)
            .map_err(ShellError::from)
            // What a preview finds out, the thumbnails need not ask again.
            .inspect_err(|e| {
                if e.pdf_component_missing() {
                    crate::thumb_host::note_pdf_missing();
                }
            })
    }

    fn pdf_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        crate::thumb_host::pdf_thumbnail(path, max_side)
            .map_err(|e| ShellError::Host(e.to_string()))
    }

    fn cloud_scan(&self, dir: &Path, items: &[std::sync::Arc<str>]) -> crate::shell::CloudScan {
        crate::platform::windows::cloud::scan(dir, items)
    }

    fn cloud_verify(
        &self,
        dir: &Path,
        plain: Vec<std::sync::Arc<str>>,
    ) -> (Vec<std::sync::Arc<str>>, Vec<std::sync::Arc<str>>) {
        crate::platform::windows::cloud::verify(dir, plain)
    }

    fn cloud_item_states(
        &self,
        dir: &Path,
        items: &[(std::sync::Arc<str>, bool)],
    ) -> Vec<(std::sync::Arc<str>, arke_core::entry::CloudSync)> {
        crate::platform::windows::cloud::item_states(dir, items)
    }

    fn folder_visit(&self, slot: u64, visit: Option<crate::shell::FolderVisit>) {
        crate::platform::windows::folder_visit::visit(slot, visit);
    }

    fn folder_revisit(&self, slot: u64) {
        crate::platform::windows::folder_visit::revisit(slot);
    }

    fn beep(&self) {
        arke_platform::windows::beep();
    }

    fn decode_ansi(&self, bytes: &[u8]) -> String {
        use windows::Win32::Globalization::{
            CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
        };
        if bytes.is_empty() {
            return String::new();
        }
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        // SAFETY: pure conversion; without a buffer it only returns the length needed.
        let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
        let Ok(len) = usize::try_from(len) else {
            return String::from_utf8_lossy(bytes).into_owned();
        };
        let mut buf = vec![0u16; len];
        // SAFETY: pure conversion into buf, which has the length the first call asked for.
        let n = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut buf)) };
        String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)])
    }
}

/// FILETIME ticks of a time at or after 1970 (`None` before it, as these lookups always did).
fn unix_filetime(time: SystemTime) -> Option<u64> {
    if time < UNIX_EPOCH {
        return None;
    }
    arke_core::time::filetime_from_system_time(time)
}

/// Current time and UTC offset, for date filters like `dm:today` in global search.
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now();
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    arke_core::index_query::Clock {
        now: secs,
        utc_offset: utc_offset(now).unwrap_or(0),
    }
}

/// Local offset from UTC in seconds, including DST.
fn utc_offset(now: SystemTime) -> Option<i64> {
    let ticks = unix_filetime(now)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut local_ft = FILETIME::default();
    // SAFETY: pure conversion on valid locals.
    unsafe { FileTimeToSystemTime(&raw const ft, &raw mut utc) }.ok()?;
    // SAFETY: as above. Time zone data is cached by the system; no I/O.
    unsafe { SystemTimeToTzSpecificLocalTime(None, &raw const utc, &raw mut local) }.ok()?;
    // SAFETY: pure conversion on valid locals.
    unsafe { SystemTimeToFileTime(&raw const local, &raw mut local_ft) }.ok()?;
    let local_ticks =
        (u64::from(local_ft.dwHighDateTime) << 32) | u64::from(local_ft.dwLowDateTime);
    // 100 ns to seconds. Local time loses sub-ms precision, so round to whole minutes.
    let diff = (i128::from(local_ticks) - i128::from(ticks)) / 10_000_000;
    let minutes = (diff as f64 / 60.0).round() as i64;
    Some(minutes * 60)
}

/// Date and time in the user's regional format (#467, #897, #1073): Windows' short date (the long
/// one when `long`) and its short time pattern, which carries the seconds if the user added them
/// to it. Falls back to `2023-11-14 22:13` if the system can't format it.
fn format_local_time(time: SystemTime, long: bool) -> Option<String> {
    let local = local_time(time)?;
    let date = regional_date(&local, long);
    let clock = regional_time(&local);
    Some(match (date, clock) {
        (Some(date), Some(clock)) => format!("{date} {clock}"),
        _ => iso_time(&local),
    })
}

/// The fixed form used when the regional format can't be read.
fn iso_time(local: &SYSTEMTIME) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

/// `local`'s date as Windows writes it for the user's region: the short date, or the long one.
fn regional_date(local: &SYSTEMTIME, long: bool) -> Option<String> {
    use windows::Win32::Globalization::{DATE_LONGDATE, DATE_SHORTDATE, GetDateFormatEx};
    let mut buf = [0u16; 128];
    let flags = if long { DATE_LONGDATE } else { DATE_SHORTDATE };
    // SAFETY: a null locale name is the user's locale; `local` and `buf` outlive the call, and no
    // format or calendar string is given. Pure formatting from cached locale data.
    let n = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            flags,
            Some(std::ptr::from_ref(local)),
            PCWSTR::null(),
            Some(&mut buf),
            PCWSTR::null(),
        )
    };
    let n = usize::try_from(n).ok().filter(|&n| n > 1)?;
    Some(String::from_utf16_lossy(&buf[..n - 1]))
}

/// `local`'s month and day as the user's short date has them, without its year (#1494).
fn regional_month_day(local: &SYSTEMTIME) -> Option<String> {
    use windows::Win32::Globalization::{
        ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetLocaleInfoEx, LOCALE_SSHORTDATE,
    };
    let mut short = [0u16; 80];
    // SAFETY: a null locale name is the user's locale; `short` is a valid out buffer.
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SSHORTDATE, Some(&mut short)) };
    let n = usize::try_from(n).ok().filter(|&n| n > 1)?;
    let short = String::from_utf16_lossy(&short[..n - 1]);
    let pattern = wide(crate::shell::month_day_pattern(&short)?);
    let mut buf = [0u16; 128];
    // SAFETY: as above; `pattern` is NUL-terminated, and it, `local` and `buf` outlive the call.
    let n = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            ENUM_DATE_FORMATS_FLAGS(0),
            Some(std::ptr::from_ref(local)),
            PCWSTR(pattern.as_ptr()),
            Some(&mut buf),
            PCWSTR::null(),
        )
    };
    let n = usize::try_from(n).ok().filter(|&n| n > 1)?;
    Some(String::from_utf16_lossy(&buf[..n - 1]))
}

/// `local`'s time of day in the user's short time pattern (with seconds when that pattern has
/// them, as set in Windows' regional settings).
fn regional_time(local: &SYSTEMTIME) -> Option<String> {
    use windows::Win32::Globalization::{
        GetLocaleInfoEx, GetTimeFormatEx, LOCALE_SSHORTTIME, TIME_FORMAT_FLAGS,
    };
    let mut pattern = [0u16; 80];
    // SAFETY: a null locale name is the user's locale; `pattern` is a valid out buffer.
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SSHORTTIME, Some(&mut pattern)) };
    // The pattern comes back NUL-terminated, as GetTimeFormatEx wants it.
    if n <= 1 {
        return None;
    }
    let mut buf = [0u16; 64];
    // SAFETY: as above; `pattern` is NUL-terminated and `local` and `buf` outlive the call.
    let n = unsafe {
        GetTimeFormatEx(
            PCWSTR::null(),
            TIME_FORMAT_FLAGS(0),
            Some(std::ptr::from_ref(local)),
            PCWSTR(pattern.as_ptr()),
            Some(&mut buf),
        )
    };
    let n = usize::try_from(n).ok().filter(|&n| n > 1)?;
    Some(String::from_utf16_lossy(&buf[..n - 1]))
}

fn local_time(time: SystemTime) -> Option<SYSTEMTIME> {
    let ticks = unix_filetime(time)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: pure conversion on valid locals.
    unsafe { FileTimeToSystemTime(&raw const ft, &raw mut utc) }.ok()?;
    // SAFETY: as above. Time zone data is cached by the system; no I/O.
    unsafe { SystemTimeToTzSpecificLocalTime(None, &raw const utc, &raw mut local) }.ok()?;
    Some(local)
}

/// Restores the window (GPUI only exposes maximize). `ShowWindowAsync` doesn't wait, so it's
/// fine on the UI thread.
pub(crate) fn restore_window(window: WindowRef) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync};
    let hwnd = window.raw();
    // Ignored: the answer only says whether the request was queued; a window that isn't restored
    // stays as it was, and there is nothing else to try.
    // SAFETY: hwnd is Arke's own live window.
    let _ = unsafe { ShowWindowAsync(HWND(hwnd as *mut _), SW_RESTORE) };
}

/// Opens `target` (a path or `shell:::{CLSID}`), something Arke can't show, in File Explorer. A
/// place of the shell's is opened past Arke's folder verb ([`to_explorer`]); a path, or a place
/// the shell can't read by its name, is given to `explorer.exe`. Should a target still come
/// straight back to Arke (#913), the callers stop handing it over after a few rounds
/// (`open_request::hand_back`). Runs before any other initialization (the folder handler path of
/// `arke.exe`).
pub(crate) fn open_in_explorer(target: &str) -> bool {
    use windows::Win32::UI::Shell::SEE_MASK_FLAG_NO_UI;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if target.starts_with("shell:::") && to_explorer::open_named(target) {
        return true;
    }
    let file = wide("explorer.exe");
    let params = wide(format!("\"{target}\""));
    // Ignored: ShellExecuteEx is tried either way, and its result is what is returned.
    // SAFETY: initializes STA on this thread; ShellExecuteEx needs COM. The process ends soon after,
    // so there is no matching CoUninitialize.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info stay valid for the call.
    unsafe { ShellExecuteExW(&raw mut info) }.is_ok()
}

/// Brings Arke's window to the foreground when another program owns it, without synthesized key
/// presses or hooks: a short-lived thread briefly shares input state with the thread that holds the
/// foreground (and `also`, e.g. the File Explorer window just replaced), which makes
/// `SetForegroundWindow` allowed. It runs on its own thread because activating the window sends
/// messages to it, which must not happen while the UI thread is busy inside GPUI.
pub(crate) fn bring_to_front(window: WindowRef, also: Option<u32>) {
    let hwnd = window.raw();
    let spawned = std::thread::Builder::new()
        .name("to-front".into())
        .spawn(move || {
            let front = raise(hwnd, also);
            log::info!("window to front: {}", if front { "yes" } else { "no" });
        });
    if let Err(err) = spawned {
        log::warn!("cannot start the to-front thread: {err}");
    }
}

/// Moves Arke's window `hwnd` so its content is at `bounds`, in the logical pixels gpui gives
/// windows on the monitor `monitor` (whose bounds in those pixels are `screen`). Neither activates
/// it nor changes which window is in front.
pub(crate) fn move_window(
    window: WindowRef,
    monitor: u64,
    screen: gpui::Bounds<gpui::Pixels>,
    bounds: gpui::Bounds<gpui::Pixels>,
) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    let hwnd = window.raw();
    let hwnd = HWND(hwnd as *mut _);
    let target = HMONITOR(monitor as *mut _);
    let mut info = MONITORINFO {
        cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or_default(),
        ..Default::default()
    };
    // SAFETY: a monitor handle gpui got from Windows (a monitor unplugged since fails
    // harmlessly); info is a local.
    if !unsafe { GetMonitorInfoW(target, &raw mut info) }.as_bool() {
        return;
    }
    let Some(scale) = crate::window_place::monitor_scale(
        info.rcMonitor.right - info.rcMonitor.left,
        f32::from(screen.size.width),
    ) else {
        return;
    };
    // SAFETY: a plain Win32 call on Arke's own window.
    let was_on = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if !set_window_rect(hwnd, bounds, scale) {
        return;
    }
    // Moved onto another monitor, the window took Windows' suggested size for that monitor's DPI
    // on top of the size already converted for it, and its frame changed (#466). Placed again
    // from there it lands exactly, with no further DPI change.
    if was_on != target {
        set_window_rect(hwnd, bounds, scale);
    }
}

/// [`move_window`] once: the frame measured at the window's current DPI. False if it failed.
fn set_window_rect(
    hwnd: windows::Win32::Foundation::HWND,
    bounds: gpui::Bounds<gpui::Pixels>,
    scale: f32,
) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };
    let (mut frame, mut client) = (RECT::default(), RECT::default());
    // SAFETY: a plain Win32 call on Arke's own window; frame is a local.
    if unsafe { GetWindowRect(hwnd, &raw mut frame) }.is_err() {
        return false;
    }
    // SAFETY: as above, with client.
    if unsafe { GetClientRect(hwnd, &raw mut client) }.is_err() {
        return false;
    }
    let extra = (
        (frame.right - frame.left) - (client.right - client.left),
        (frame.bottom - frame.top) - (client.bottom - client.top),
    );
    let [x, y, width, height] = crate::window_place::device_rect(bounds, scale, extra);
    // SAFETY: a plain Win32 call on Arke's own window.
    if let Err(err) = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    } {
        log::warn!("cannot move the window to its saved place: {err}");
        return false;
    }
    true
}

/// Stacks Arke's windows as `front_to_back` lists them, each right behind the one before it,
/// without activating any (#1730): restored windows open in their taskbar order, so each new one
/// came in front of the others.
pub(crate) fn stack_windows(front_to_back: &[WindowRef]) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    for pair in front_to_back.windows(2) {
        let above = HWND(pair[0].raw() as *mut _);
        let hwnd = HWND(pair[1].raw() as *mut _);
        // SAFETY: a plain Win32 call on Arke's own windows.
        if let Err(err) = unsafe {
            SetWindowPos(
                hwnd,
                Some(above),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
        } {
            log::warn!("cannot stack the restored windows: {err}");
            return;
        }
    }
}

/// How long `raise` waits for a minimized window to be restored before it tries to activate it.
const RESTORE_WAIT: std::time::Duration = std::time::Duration::from_millis(400);
/// How long `raise` keeps trying to take the foreground, and how far apart. Windows can apply the
/// switch a moment after the call returns, or refuse it at first: right after a restore, and while
/// the Start menu or another shell flyout that asked for the folder is still closing. Until it is
/// gone it holds the foreground, and its thread can't be attached to, so an open from it ("Documents"
/// in the Start menu) only flashed Arke's taskbar button (#573). Once it has closed, the foreground
/// is a window Arke can attach to, or none, and the switch is allowed.
const RAISE_FOR: std::time::Duration = std::time::Duration::from_millis(800);
const RAISE_RETRY_AFTER: std::time::Duration = std::time::Duration::from_millis(40);
/// After how many refused tries (some 80 ms) an open Start is closed.
const CLOSE_START_AFTER: u32 = 3;

/// Returns whether the window ended up in front. Runs on the `to-front` thread.
fn raise(hwnd: isize, also: Option<u32>) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, SW_RESTORE, ShowWindowAsync,
    };
    let target = HWND(hwnd as *mut _);
    // SAFETY: a plain Win32 call on Arke's own window.
    if unsafe { IsIconic(target) }.as_bool() {
        // Ignored: whether the window came to the front is read back at the end.
        // SAFETY: as above.
        let _ = unsafe { ShowWindowAsync(target, SW_RESTORE) };
        // The restore is carried out by the window's own thread, a moment later. Activating the
        // window before that leaves it minimized behind the foreground program with a flashing
        // taskbar button, which is what Win+E on a minimized Arke did at times (#573).
        let waited = std::time::Instant::now();
        // SAFETY: as above.
        while unsafe { IsIconic(target) }.as_bool() && waited.elapsed() < RESTORE_WAIT {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let started = std::time::Instant::now();
    let mut tries = 0u32;
    loop {
        tries += 1;
        // SAFETY: no arguments.
        if unsafe { GetForegroundWindow() } == target || take_foreground(target, also) {
            if tries > 1 {
                log::info!(
                    "window to front: took {tries} tries over {} ms",
                    started.elapsed().as_millis()
                );
            }
            return true;
        }
        if started.elapsed() >= RAISE_FOR {
            // SAFETY: no arguments.
            let front = unsafe { GetForegroundWindow() };
            log::info!(
                "window to front: refused {tries} times over {} ms; in front: {}",
                started.elapsed().as_millis(),
                window_class(front)
            );
            return false;
        }
        // Start closes by itself in the first tries, or stays (#1824).
        if tries == CLOSE_START_AFTER {
            close_start();
        }
        std::thread::sleep(RAISE_RETRY_AFTER);
    }
}

/// Closes Start if it is open, as a click on its button does: a folder opened from it at times
/// leaves it there, and nothing may come in front of it (#1824). Asks Windows whether it is open
/// first, because the same command opens it. For a thread without COM of its own.
fn close_start() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{AppVisibility, IAppVisibility};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, PostMessageW, SC_TASKLIST, WM_SYSCOMMAND,
    };
    // SAFETY: initializes COM on this short-lived thread, undone below.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    // SAFETY: COM is initialized; a part of Windows, released before CoUninitialize.
    let open = unsafe { CoCreateInstance(&AppVisibility, None, CLSCTX_INPROC_SERVER) }
        // SAFETY: a plain call on the object just made.
        .and_then(|shell: IAppVisibility| unsafe { shell.IsLauncherVisible() })
        .is_ok_and(windows::core::BOOL::as_bool);
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    if !open {
        return;
    }
    // SAFETY: a NUL-terminated literal; the taskbar is asked by a posted message without pointers.
    let asked = unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), None) }.and_then(|bar| {
        let command = WPARAM(usize::try_from(SC_TASKLIST).unwrap_or(0));
        // SAFETY: as above.
        unsafe { PostMessageW(Some(bar), WM_SYSCOMMAND, command, LPARAM(0)) }
    });
    log::info!("window to front: Start was open, closing it: {asked:?}");
}

/// A window's class name, for the log ("none" without a window).
fn window_class(hwnd: windows::Win32::Foundation::HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    if hwnd.0.is_null() {
        return "none".to_owned();
    }
    let mut name = [0u16; 128];
    // SAFETY: name is a writable buffer of the length passed; a window closed since gives 0.
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    String::from_utf16_lossy(&name[..usize::try_from(len).unwrap_or(0).min(name.len())])
}

/// One try at making `target` the foreground window, sharing input state with the thread that holds
/// the foreground (and `also`) while `SetForegroundWindow` runs. True when it is in front after.
fn take_foreground(target: windows::Win32::Foundation::HWND, also: Option<u32>) -> bool {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };
    // SAFETY: no arguments.
    let front = unsafe { GetForegroundWindow() };
    // SAFETY: no arguments.
    let me = unsafe { GetCurrentThreadId() };
    let mut threads: Vec<u32> = Vec::new();
    if !front.0.is_null() {
        // SAFETY: front came from GetForegroundWindow; a window closed since gives 0, dropped
        // below.
        threads.push(unsafe { GetWindowThreadProcessId(front, None) });
    }
    threads.extend(also);
    threads.retain(|&t| t != 0 && t != me);
    threads.sort_unstable();
    threads.dedup();
    let attached: Vec<u32> = threads
        .into_iter()
        // SAFETY: thread ids only used for AttachThreadInput, which fails harmlessly for a thread
        // that is gone; every attach is detached again below.
        .filter(|&t| unsafe { AttachThreadInput(me, t, true) }.as_bool())
        .collect();
    // Ignored, both: whether the window came to the front is read back at the end, and the
    // caller logs it.
    // SAFETY: a plain Win32 call on Arke's own window.
    let _ = unsafe { BringWindowToTop(target) };
    // SAFETY: as above.
    let _ = unsafe { SetForegroundWindow(target) };
    for thread in attached {
        // Ignored: a detach fails only for a thread that is gone, which leaves nothing attached.
        // SAFETY: undoes an attach made above, with the same thread ids.
        let _ = unsafe { AttachThreadInput(me, thread, false) };
    }
    // SAFETY: no arguments.
    let now = unsafe { GetForegroundWindow() };
    now == target
}

/// What `SHFormatDrive` answered: a cancelled dialog is not a failure, the other special
/// codes are; anything else is the drive's format result (success).
fn format_drive_result(code: u32) -> Result<(), ShellError> {
    const SHFMT_ERROR: u32 = 0xFFFF_FFFF;
    const SHFMT_NOFORMAT: u32 = 0xFFFF_FFFD;
    match code {
        SHFMT_ERROR => Err(ShellError::Host(t!("error.format_failed").into_owned())),
        SHFMT_NOFORMAT => Err(ShellError::Host(
            t!("error.format_unsupported").into_owned(),
        )),
        // Formatted, or SHFMT_CANCEL (0xFFFF_FFFE): the dialog was closed.
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn optical_drives_have_their_space_read_with_a_limit() {
        assert_eq!(space_read(DRIVE_CDROM), SpaceRead::Optical);
        assert_eq!(space_read(DRIVE_FIXED), SpaceRead::Direct);
        // Network drives, removable media (read earlier) and unknown types are not asked again.
        assert_eq!(space_read(DRIVE_REMOTE), SpaceRead::Skip);
        assert_eq!(space_read(DRIVE_REMOVABLE), SpaceRead::Skip);
        assert_eq!(space_read(0), SpaceRead::Skip);
    }

    /// A locked BitLocker stick is told from an empty card reader slot, which isn't listed (#1450).
    #[test]
    fn a_locked_stick_is_no_empty_slot() {
        use windows::Win32::Foundation::{ERROR_NOT_READY, WIN32_ERROR};
        let failed = |code: u32| media_of(Err(WIN32_ERROR(code).to_hresult().into()));
        // What GetDiskFreeSpaceExW leaves as the last error for a locked drive.
        assert_eq!(failed(0x8031_0000), Media::Locked);
        assert_eq!(failed(ERROR_NOT_READY.0), Media::None);
        assert_eq!(media_of(Ok(None)), Media::None);
        assert_eq!(media_of(Ok(Some((1, 2)))), Media::Space(1, 2));
    }

    /// A stick that is not formatted, or damaged, is listed: only a drive that says "no disk" is an
    /// empty slot (#1516).
    #[test]
    fn a_damaged_stick_is_no_empty_slot() {
        use windows::Win32::Foundation::WIN32_ERROR;
        let failed = |code: u32| media_of(Err(WIN32_ERROR(code).to_hresult().into()));
        // Unrecognized volume, unrecognized media, corrupt disk, I/O device error.
        for code in [1005, 1785, 1393, 1117] {
            assert_ne!(failed(code), Media::None, "error {code}");
        }
    }

    /// What a drive is told about itself on its page (#1516).
    #[test]
    fn a_drive_fault_is_told_from_the_error() {
        use crate::shell::DriveFault;
        use windows::Win32::Foundation::WIN32_ERROR;
        let failed = |code: u32| fault_of(Err(WIN32_ERROR(code).to_hresult().into()));
        assert_eq!(failed(1005), Some(DriveFault::Unformatted));
        assert_eq!(failed(1785), Some(DriveFault::Unformatted));
        assert!(matches!(failed(1393), Some(DriveFault::Unreadable(_))));
        // A drive that answers, or one that is locked, has no fault to tell.
        assert_eq!(fault_of(Ok(Some((1, 2)))), None);
        assert_eq!(failed(0x8031_0000), None);
    }

    /// Two drives that take seconds to answer cost the list one wait together, and the drive that
    /// answers at once is not held up by them (#1516).
    #[test]
    fn slow_drives_do_not_hold_each_other_up() {
        let started = std::time::Instant::now();
        let answers = probe_within(vec![0u64, 3000, 3000], Duration::from_millis(300), |ms| {
            std::thread::sleep(Duration::from_millis(ms));
            ms
        });
        assert_eq!(answers, vec![Some(0), None, None]);
        assert!(started.elapsed() < Duration::from_millis(1500));
    }

    #[test]
    fn a_missing_optical_drive_does_not_hold_the_list_up() {
        // A drive that doesn't exist answers "not ready" or "not found" at once.
        let started = std::time::Instant::now();
        assert_eq!(optical_disc(&wide(r"Q:\")), None);
        assert!(started.elapsed() < OPTICAL_SPACE_WAIT + Duration::from_millis(500));
    }

    /// The line for drives slow to answer the drive list names each with its time (#1409).
    #[test]
    fn slow_drives_are_named_with_their_time() {
        let slow = [
            ('P', Duration::from_millis(5_400)),
            ('W', Duration::from_millis(612)),
        ];
        assert_eq!(slow_drives(&slow), "P: 5400 ms, W: 612 ms");
        assert_eq!(slow_drives(&[]), "");
    }

    #[test]
    fn shortcuts_are_not_recorded_as_recent() {
        assert!(is_lnk(Path::new(r"C:\x\a.LNK")));
        assert!(!is_lnk(Path::new(r"C:\x\a.txt")));
        assert!(!records_as_recent(Path::new(r"C:\x\a.lnk")));
    }

    #[test]
    fn arke_temp_copies_are_not_recorded_as_recent() {
        let temp = Path::new(r"C:\Users\u\AppData\Local\Temp");
        assert!(in_arke_temp(&temp.join(r"Arke\remote\h\a.txt"), temp));
        assert!(in_arke_temp(&temp.join(r"ARKE\Remote\a.txt"), temp));
        assert!(in_arke_temp(&temp.join(r"Arke drops\1\a.txt"), temp));
        assert!(!in_arke_temp(&temp.join("a.txt"), temp));
        assert!(!in_arke_temp(&temp.join(r"Arkeology\a.txt"), temp));
        assert!(!in_arke_temp(Path::new(r"C:\Docs\a.txt"), temp));
    }

    #[test]
    fn format_drive_codes_map_to_errors() {
        assert!(format_drive_result(0).is_ok());
        assert!(format_drive_result(0xFFFF_FFFE).is_ok());
        assert!(format_drive_result(0xFFFF_FFFF).is_err());
        assert!(format_drive_result(0xFFFF_FFFD).is_err());
    }

    /// Real shortcuts in a temp folder: the target reads back, and a name clash gets a number.
    #[test]
    fn creates_shortcuts_that_point_back() {
        let tmp_dir = crate::platform::windows::long_tempdir("arke-lnk-");
        let dir = tmp_dir.path().to_path_buf();
        // Non-ASCII name: the target must read back intact through the shell link API.
        let target = dir.join("報告.txt");
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&target, "x").unwrap();
        let shell = WinShell;
        let first = shell
            .create_shortcuts(std::slice::from_ref(&target), &dest)
            .unwrap();
        let second = shell
            .create_shortcuts(std::slice::from_ref(&target), &dest)
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_ne!(
            first, second,
            "a name clash gets a number, not an overwrite"
        );
        assert!(first[0].exists() && second[0].exists());
        assert_eq!(shell.shortcut_target(&first[0]), Some((target, false)));
    }

    /// Real shortcuts, in a temp folder in the Start menu's place: named like the item, once
    /// each, a shortcut as it is, and another item of the same name beside it.
    #[test]
    fn an_app_is_added_once() {
        let tmp_dir = crate::platform::windows::long_tempdir("arke-start-");
        let dir = tmp_dir.path();
        let programs = dir.join("Programs");
        let other = dir.join("other");
        std::fs::create_dir_all(&programs).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let (tool, twin) = (dir.join("工具.v2.exe"), other.join("工具.v2.exe"));
        std::fs::write(&tool, "x").unwrap();
        std::fs::write(&twin, "x").unwrap();
        let add = |source: &Path| add_to_apps(&[source.to_path_buf()], &programs).unwrap();
        let made = add(&tool);
        assert_eq!(made, [programs.join("工具.v2.lnk")]);
        assert_eq!(read_shortcut(&made[0]), Some((tool.clone(), false)));
        assert!(add(&tool).is_empty(), "it is there already");
        assert_eq!(add(&twin), [programs.join("工具.v2 (2).lnk")]);
        assert!(add(&twin).is_empty(), "so is this one");
        assert!(add(&made[0]).is_empty(), "one from the list itself");
        assert_eq!(add(&other), [programs.join("other.lnk")]);
        let link = WinShell
            .create_shortcuts(&[tool], &other)
            .unwrap()
            .remove(0);
        let copied = add(&link);
        assert_eq!(copied[0].file_name(), link.file_name());
        assert_eq!(
            std::fs::read(&copied[0]).unwrap(),
            std::fs::read(&link).unwrap()
        );
        assert!(add(&link).is_empty());
    }

    #[test]
    fn clock_has_a_sane_offset() {
        let c = clock();
        assert!(c.now > 1_700_000_000);
        assert!(
            c.utc_offset.abs() <= 14 * 3600 && c.utc_offset % 60 == 0,
            "{c:?}"
        );
    }

    #[test]
    fn formats_time() {
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let s = WinShell.format_time(t);
        // The regional format varies (order, separators, 12 or 24 hours), but it always has the
        // year and a time of day.
        assert!(s.contains("2023") || s.contains("23"), "{s}");
        assert!(s.contains(' '), "{s}");
        assert!(!WinShell.format_time_long(t).is_empty());
    }

    /// Whatever drives this PC has, the optical ones are listed after all the others (#1100).
    #[test]
    fn optical_drives_come_after_the_other_drives() {
        let shell = WinShell;
        let optical: Vec<bool> = shell
            .load_places()
            .iter()
            .filter(|p| matches!(p.kind, PlaceKind::Drive { .. }))
            .map(|p| shell.is_optical(&p.path))
            .collect();
        assert!(
            optical.is_sorted(),
            "an optical drive is listed before another drive: {optical:?}"
        );
    }

    #[test]
    fn iso_time_is_the_fixed_fallback() {
        let local = SYSTEMTIME {
            wYear: 2023,
            wMonth: 11,
            wDay: 4,
            wHour: 9,
            wMinute: 5,
            ..Default::default()
        };
        assert_eq!(iso_time(&local), "2023-11-04 09:05");
    }

    #[test]
    fn expands_env() {
        let s = WinShell.expand_env("%SystemRoot%\\System32");
        assert!(!s.contains('%'), "{s}");
        assert!(WinShell.expand_env("~").len() > 3);
    }
}

/// The file type (`.pdf`) to open a file of a share's previous version as
/// (`\\nas\share\@GMT-...\plan.pdf`, #1125): Windows takes such a path for a folder and hands it
/// to the folders' program (Arke, when it opens folders), which can't list it, so its type's
/// program is named instead. `None` for any other file.
fn previous_version_class(path: &Path) -> Option<Vec<u16>> {
    if !arke_core::index::in_previous_version(path) {
        return None;
    }
    let mut dotted = std::ffi::OsString::from(".");
    dotted.push(path.extension()?);
    Some(wide(&dotted))
}

/// Whether a file Arke just opened goes into the Shell's recent documents: not folders and not
/// shortcuts, which are resolved to their target before opening, and not Arke's own temporary
/// copies (remote downloads), whose entries would go dead once the cache is pruned.
fn records_as_recent(path: &Path) -> bool {
    !is_lnk(path) && !in_arke_temp(path, &std::env::temp_dir()) && !path.is_dir()
}

/// Hands `files` to their program in one call (`open_together`) and, when it went, lists them in
/// Recent items as `open` does. False, with nothing started, when they couldn't go together.
fn open_group(files: &[PathBuf]) -> bool {
    if let Err(error) = open_together::open_together(files) {
        log::debug!("could not open {} files together: {error:?}", files.len());
        return false;
    }
    log::info!("opened {} files together", files.len());
    for path in files.iter().filter(|p| records_as_recent(p)) {
        // As in `open`: File Explorer lists the files it opens in Recent items.
        let file = wide(path.as_os_str());
        // SAFETY: file is a NUL-terminated wide path that lives past the call.
        unsafe { SHAddToRecentDocs(SHARD_PATHW.0 as u32, Some(file.as_ptr().cast())) };
    }
    true
}

/// Whether `path` is under Arke's folders in `temp`: `Arke` (holds the remote cache, see
/// `paths::remote_cache_dir`) or `Arke drops` ([`arke_core::path::key`]), not the folder itself.
/// Pure.
fn in_arke_temp(path: &Path, temp: &Path) -> bool {
    let path = arke_core::path::key(path);
    [crate::paths::APP_DIR, "Arke drops"].iter().any(|name| {
        let root = arke_core::path::key(&temp.join(name));
        path != root && arke_core::path::key_within(&path, &root)
    })
}

fn is_lnk(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// Explorer's "Choose another app" for one file: the `openas` verb Windows registers on the
/// `Unknown` class (`OpenWith.exe "%1"`, a COM local server). This dialog has "Always", and
/// Windows itself saves that choice. `SHOpenWithDialog` ignores the registration flags since
/// Windows 10 and only offers "Just once". Nothing third-party loads into Arke.
fn open_as(
    path: &Path,
    owner: Option<windows::Win32::Foundation::HWND>,
) -> windows::core::Result<()> {
    use windows::Win32::UI::Shell::{SEE_MASK_CLASSNAME, SEE_MASK_FLAG_NO_UI};
    let verb = wide("openas");
    let class = wide("Unknown");
    // Past `MAX_PATH`, by a form short enough (#645).
    let file = wide(long_path::shell_form(path).as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // CLASSNAME: use the Unknown class's verb whatever app the file type has.
        // NOASYNC: return only once OpenWith.exe is started, since this thread exits after.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_CLASSNAME | SEE_MASK_FLAG_NO_UI,
        hwnd: owner.unwrap_or_default(),
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpClass: PCWSTR(class.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info are valid for the call; owner is Arke's own window.
    unsafe { ShellExecuteExW(&raw mut info) }
}

/// The `openas` verb of a file's item (#712): for a path the shell can't take as a string.
fn open_item_as(
    item: &long_path::ShellItem,
    owner: Option<windows::Win32::Foundation::HWND>,
) -> windows::core::Result<()> {
    use windows::Win32::UI::Shell::SEE_MASK_FLAG_NO_UI;
    let verb = wide("openas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI,
        hwnd: owner.unwrap_or_default(),
        lpVerb: PCWSTR(verb.as_ptr()),
        lpIDList: item.as_ptr().cast_mut().cast(),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the verb and the item are valid for the call; owner is Arke's own window.
    unsafe { ShellExecuteExW(&raw mut info) }
}

/// Windows' own window for `ask` (#1004 #1019 #1865), and how it ended; `None` when it can't be
/// asked, with nothing shown.
fn ask_launcher(
    path: &Path,
    owner: Option<windows::Win32::Foundation::HWND>,
    ask: arke_platform::windows::open_with_launcher::Ask,
) -> Option<windows::core::Result<()>> {
    match arke_platform::windows::open_with_launcher::Launcher::start() {
        Ok(launcher) => Some(launcher.show(path, owner, ask)),
        Err(e) => {
            log::warn!("OpenWith.exe can't be asked, falling back to SHOpenWithDialog: {e:?}");
            None
        }
    }
}

/// `SHOpenWithDialog`, "Just once" only (see [`open_as`]). Blocks until the dialog closes;
/// Cancel is not an error.
fn open_with_dialog(
    path: &Path,
    owner: Option<windows::Win32::Foundation::HWND>,
) -> windows::core::Result<()> {
    use windows::Win32::UI::Shell::{OAIF_EXEC, OPENASINFO, SHOpenWithDialog};
    // Past `MAX_PATH`, by a form short enough (#645).
    let file = wide(long_path::shell_form(path).as_os_str());
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_EXEC,
    };
    // SAFETY: info and file are valid for the call; owner is Arke's own window or none.
    // The dialog is shown by OpenWith.exe, so no third-party extensions load into Arke.
    match unsafe { SHOpenWithDialog(owner, &raw const info) } {
        Err(e) if e.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() => Ok(()),
        other => other,
    }
}

/// `SHOpenWithDialog` as File Explorer's Properties "Change..." calls it (#830): the "from now
/// on" chooser, registering the pick as the default app of the file's extension. No `OAIF_EXEC`,
/// so nothing is opened. Blocks until the dialog closes; Cancel is not an error.
fn set_default_app_dialog(
    path: &Path,
    owner: Option<windows::Win32::Foundation::HWND>,
) -> windows::core::Result<()> {
    use windows::Win32::UI::Shell::{
        OAIF_ALLOW_REGISTRATION, OAIF_FORCE_REGISTRATION, OAIF_REGISTER_EXT, OPENASINFO,
        SHOpenWithDialog,
    };
    // Past `MAX_PATH`, by a form short enough (#645).
    let file = wide(long_path::shell_form(path).as_os_str());
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_FORCE_REGISTRATION,
    };
    // SAFETY: info and file are valid for the call; owner is Arke's own window or none.
    // The dialog is shown by OpenWith.exe, so no third-party extensions load into Arke.
    match unsafe { SHOpenWithDialog(owner, &raw const info) } {
        Err(e) if e.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() => Ok(()),
        other => other,
    }
}

/// Starts `program` in `dir` via ShellExecuteEx, which resolves PATH and app execution aliases.
fn shell_execute(program: &str, args: &str, dir: &Path) -> Result<(), ShellError> {
    let file = wide(program);
    let params = wide(args);
    let directory = wide(dir.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // No Windows error dialog for a missing program; Arke reports it itself.
        fMask: SEE_MASK_NOASYNC | windows::Win32::UI::Shell::SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: PCWSTR(directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info are valid for the call.
    Ok(unsafe { ShellExecuteExW(&raw mut info) }?)
}

/// For PowerShell or cmd, builds Windows Terminal arguments (`-d "dir" powershell ...`); `None`
/// otherwise. A `;` in the dir and args is one of theirs ([`arke_platform::terminal`]).
fn through_terminal(program: &str, args: &str, dir: &Path) -> Option<String> {
    let lower = program.to_ascii_lowercase();
    let name = lower.strip_suffix(".exe").unwrap_or(&lower);
    if !matches!(name, "powershell" | "pwsh" | "cmd") {
        return None;
    }
    let mut out = format!("{} {name}", terminal_folder(dir));
    if !args.is_empty() {
        out.push(' ');
        out.push_str(&arke_platform::terminal::escaped(args));
    }
    Some(out)
}

/// Starts Windows Terminal with `args`, in `dir` if given: by its execution alias
/// ([`arke_platform::terminal::alias`]), else as `PATH` has `wt.exe`, else by its app ID, as the
/// alias can be off in Settings with the app still there (#1094). The error when none did.
fn start_terminal(args: &str, dir: Option<&Path>) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;
    let start = |program: &Path| {
        let mut command = std::process::Command::new(program);
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        command.raw_arg(args).spawn()
    };
    let by_name = Path::new("wt.exe");
    if let Some(alias) = arke_platform::terminal::alias(by_name)
        && start(&alias).is_ok()
    {
        return Ok(());
    }
    let Err(err) = start(by_name) else {
        return Ok(());
    };
    if TERMINAL_APPS
        .iter()
        .any(|app| packaged::activate(app, args).is_ok())
    {
        log::info!("wt.exe didn't start ({err}); opened Windows Terminal by its app ID");
        return Ok(());
    }
    Err(err)
}

/// Windows Terminal and its Preview, by app ID.
const TERMINAL_APPS: [&str; 2] = [
    "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
    "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe!App",
];

/// Windows Terminal's argument to start in `dir` (`-d "dir"`). A trailing backslash (`C:\`) is
/// doubled: alone it would escape the closing quote.
fn terminal_folder(dir: &Path) -> String {
    let dir = arke_platform::terminal::escaped(&dir.to_string_lossy());
    let end = if dir.ends_with('\\') { "\\" } else { "" };
    format!("-d \"{dir}{end}\"")
}

/// Splits a command line into program and arguments. The program may be quoted to contain
/// spaces; the rest is passed through as is.
fn split_command(line: &str) -> (&str, &str) {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return (&rest[..end], rest[end + 1..].trim_start());
    }
    match line.split_once(char::is_whitespace) {
        Some((program, args)) => (program, args.trim_start()),
        None => (line, ""),
    }
}

#[cfg(test)]
mod command_tests {
    use super::{split_command, through_terminal};

    /// PowerShell and cmd go through Windows Terminal with the current folder; others don't.
    #[test]
    fn shells_go_through_windows_terminal() {
        let dir = std::path::Path::new(r"C:\work;dir");
        assert_eq!(
            through_terminal("powershell", "", dir).as_deref(),
            Some(r#"-d "C:\work\;dir" powershell"#)
        );
        assert_eq!(
            through_terminal("CMD.exe", "/k echo hi; ver", dir).as_deref(),
            Some(r#"-d "C:\work\;dir" cmd /k echo hi\; ver"#)
        );
        assert_eq!(
            through_terminal("pwsh", "-NoExit", dir).as_deref(),
            Some(r#"-d "C:\work\;dir" pwsh -NoExit"#)
        );
        assert_eq!(
            through_terminal("cmd", "", std::path::Path::new(r"C:\")).as_deref(),
            Some(r#"-d "C:\\" cmd"#),
            "a drive's root keeps its closing quote"
        );
        assert_eq!(through_terminal("code", ".", dir), None);
        assert_eq!(through_terminal("bash", "", dir), None);
    }

    #[test]
    fn splits_the_program_from_its_arguments() {
        assert_eq!(split_command("cmd"), ("cmd", ""));
        assert_eq!(split_command("  code .  "), ("code", "."));
        assert_eq!(
            split_command(r#""C:\My Tools\x.exe" -a b"#),
            (r"C:\My Tools\x.exe", "-a b")
        );
        assert_eq!(
            split_command("powershell -NoExit -c ls"),
            ("powershell", "-NoExit -c ls")
        );
    }
}

/// For a copy or a move to another drive: totals the size in the background (for the speed)
/// without holding the operation up.
fn count_size(op: &FileOp, progress: &Arc<crate::shell::OpProgress>) {
    let sources = match op {
        FileOp::Copy { sources, .. } => Some(sources.clone()),
        FileOp::Move { sources, dest } => {
            let drive = |p: &Path| {
                p.components()
                    .next()
                    .map(|c| c.as_os_str().to_ascii_lowercase())
            };
            sources
                .iter()
                .any(|s| drive(s) != drive(dest))
                .then(|| sources.clone())
        }
        _ => None,
    };
    if let Some(sources) = sources {
        let progress = Arc::clone(progress);
        crate::platform::spawn_thread("op-size", move || {
            if let Some(total) = total_size(&sources) {
                progress
                    .bytes_total
                    .store(total, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }
}

/// Total size of these files and folders (recursive, symlinks not followed). Gives up with `None`
/// past 300k entries or 5 seconds; speed then uses completed files. Call from a background thread.
fn total_size(sources: &[PathBuf]) -> Option<u64> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut stack: Vec<PathBuf> = sources.to_vec();
    let mut total = 0u64;
    let mut seen = 0usize;
    while let Some(path) = stack.pop() {
        seen += 1;
        if seen > 300_000 || std::time::Instant::now() > deadline {
            return None;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                stack.extend(entries.flatten().map(|e| e.path()));
            }
        } else if meta.is_file() {
            total += meta.len();
        }
    }
    Some(total)
}

/// Replaces the taskbar's jump list with the pinned and the recent folders, and the task that
/// opens a new window. Call from a background thread.
pub(crate) fn update_jump_list(pinned: &[PathBuf], recent: &[PathBuf]) -> Result<(), ShellError> {
    let labels = jumplist::Labels {
        favorites: &t!("sidebar.favorites"),
        recent: &t!("jumplist.recent"),
        new_window: &t!("tray.open"),
        new_window_args: crate::instance::NEW_WINDOW_ARG,
    };
    Ok(jumplist::update(pinned, recent, &labels)?)
}

/// Cloud sync roots registered with Windows via the Cloud Files API, as (label, path). Only reads
/// the registration: no network, doesn't wake the sync client. Call from a background thread.
fn cloud_roots() -> Vec<crate::cloud_places::SyncRoot> {
    use windows::Storage::IStorageItem;
    use windows::Storage::Provider::StorageProviderSyncRootManager;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;
    use windows::core::Interface;
    // SAFETY: this background thread's own COM init; CoUninitialize only on success.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let read = || -> windows::core::Result<Vec<crate::cloud_places::SyncRoot>> {
        let roots = StorageProviderSyncRootManager::GetCurrentSyncRoots()?;
        let one = |ix: u32| -> windows::core::Result<crate::cloud_places::SyncRoot> {
            let root = roots.GetAt(ix)?;
            let path = PathBuf::from(root.Path()?.cast::<IStorageItem>()?.Path()?.to_string());
            let name = root.DisplayNameResource()?.to_string();
            let folder = path
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned());
            let label = crate::cloud_places::root_label(&name, folder);
            let id = root.Id()?.to_string();
            let provider = id.split('!').next().unwrap_or_default().to_owned();
            Ok(crate::cloud_places::SyncRoot {
                provider,
                label,
                path,
            })
        };
        Ok(crate::cloud_places::gather((0..roots.Size()?).map(one)))
    };
    let roots = read().unwrap_or_default();
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    roots
}

/// Whether `path` is inside one of OneDrive's sync roots ([`cloud_roots`], read again at most
/// every five minutes, so a account signed in later is seen). Background thread.
fn in_onedrive(path: &Path) -> bool {
    use arke_core::path::{key, key_within};
    const FRESH: std::time::Duration = std::time::Duration::from_secs(300);
    static ROOTS: parking_lot::Mutex<Option<(std::time::Instant, Vec<String>)>> =
        parking_lot::Mutex::new(None);
    let mut roots = ROOTS.lock();
    if roots
        .as_ref()
        .is_none_or(|(read, _)| read.elapsed() > FRESH)
    {
        let onedrive = cloud_roots()
            .into_iter()
            .filter(|r| r.provider.eq_ignore_ascii_case("OneDrive"))
            .map(|r| key(&r.path))
            .collect();
        *roots = Some((std::time::Instant::now(), onedrive));
    }
    let file = key(path);
    roots
        .as_ref()
        .is_some_and(|(_, onedrive)| onedrive.iter().any(|root| key_within(&file, root)))
}

#[cfg(test)]
mod onedrive_live {
    use std::path::Path;

    /// Against this PC's own OneDrive (`ARKE_LIVE_ONEDRIVE_FILE`, a file in it): it is known as
    /// OneDrive's, a system file isn't (#1317).
    #[test]
    #[ignore = "needs a signed-in OneDrive and ARKE_LIVE_ONEDRIVE_FILE"]
    fn files_in_onedrive_are_known_as_its() {
        let file = std::env::var("ARKE_LIVE_ONEDRIVE_FILE").unwrap();
        assert!(super::in_onedrive(Path::new(&file)), "{file}");
        assert!(!super::in_onedrive(Path::new(r"C:\Windows\notepad.exe")));
    }
}

/// Which cloud folders came from where, for reports like #93. Every tab loads the places, so only
/// when it changes.
fn log_cloud_folders(
    roots: &[crate::cloud_places::SyncRoot],
    pinned: &[crate::cloud_places::Pinned],
    shown: &[(String, PathBuf)],
) {
    static LOGGED: parking_lot::Mutex<String> = parking_lot::Mutex::new(String::new());
    let line = format!(
        "cloud folders: sync roots {:?}, pinned {:?}, shown {:?}",
        roots
            .iter()
            .map(|r| (&r.provider, &r.path))
            .collect::<Vec<_>>(),
        pinned.iter().map(|p| &p.path).collect::<Vec<_>>(),
        shown.iter().map(|(_, p)| p).collect::<Vec<_>>()
    );
    let mut logged = LOGGED.lock();
    if *logged != line {
        log::info!("{line}");
        *logged = line;
    }
}

/// Folders pinned to File Explorer's navigation pane (`Desktop\NameSpace` items with
/// `System.IsPinnedToNameSpaceTree`), the way cloud providers add theirs: name and target folder
/// (`TargetFolderPath`, or `TargetKnownFolder` for OneDrive). Reads the registry only.
fn pinned_cloud_folders() -> Vec<crate::cloud_places::Pinned> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const NAMESPACE: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";
    let mut out = Vec::new();
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for clsid in reg_subkeys(hive, NAMESPACE) {
            // Per-user classes win over machine ones, as in HKEY_CLASSES_ROOT.
            let class = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
                .into_iter()
                .map(|h| (h, format!(r"Software\Classes\CLSID\{clsid}")))
                .find(|(h, k)| reg_key_exists(*h, k));
            let Some((h, class)) = class else { continue };
            if read_reg_dword(h, &class, "System.IsPinnedToNameSpaceTree") != Some(1) {
                continue;
            }
            let bag = format!(r"{class}\Instance\InitPropertyBag");
            let target = read_reg_string(h, &bag, "TargetFolderPath")
                .map(|p| PathBuf::from(expand_env(&p)))
                .or_else(|| {
                    let id = read_reg_string(h, &bag, "TargetKnownFolder")?;
                    known_folder(&GUID::try_from(id.trim_matches(['{', '}'])).ok()?)
                });
            let Some(path) = target else { continue };
            let label = read_reg_string(h, &class, "").unwrap_or_else(|| {
                path.file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned())
            });
            out.push(crate::cloud_places::Pinned { label, path });
        }
    }
    out
}

/// Whether a registry key exists. Read only.
fn reg_key_exists(root: windows::Win32::System::Registry::HKEY, key: &str) -> bool {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegOpenKeyExW};
    use windows::core::Owned;
    let name = wide(key);
    let mut handle = HKEY::default();
    // SAFETY: name is NUL-terminated; the handle is closed right away.
    let opened =
        unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, KEY_READ, &raw mut handle) };
    if opened.is_ok() {
        // SAFETY: RegOpenKeyExW just opened this key for us; dropping the Owned closes it, once.
        drop(unsafe { Owned::new(handle) });
    }
    opened.is_ok()
}

/// `%USERPROFILE%\x` and the like, expanded.
fn expand_env(text: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    let src = wide(text);
    let mut buf = vec![0u16; 1024];
    // SAFETY: src is NUL-terminated; buf is writable for its length.
    let len = unsafe { ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
    if len == 0 || len > buf.len() {
        return text.to_owned();
    }
    String::from_utf16_lossy(&buf[..len.saturating_sub(1)])
}

/// The place of the WSL distro `name`.
fn wsl_place(name: String) -> Place {
    Place {
        path: PathBuf::from(format!(r"\\wsl.localhost\{name}")),
        label: name,
        kind: PlaceKind::Wsl,
    }
}

/// Installed WSL distros, read from the registry where WSL keeps them (`Lxss\{id}`,
/// `DistributionName`). No process is started: running `wsl.exe` on every drive listing made
/// behavior-based antivirus flag Arke (#734), and it cost up to 3 seconds when WSL was slow.
/// Called from a background thread.
fn wsl_distros() -> Vec<String> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
    let distros = reg_subkeys(HKEY_CURRENT_USER, LXSS).into_iter().map(|id| {
        let key = format!(r"{LXSS}\{id}");
        let name = read_reg_string(HKEY_CURRENT_USER, &key, "DistributionName");
        let state = read_reg_dword(HKEY_CURRENT_USER, &key, "State");
        (name, state)
    });
    wsl_names(distros)
}

/// The names of the installed distros among `(DistributionName, State)` pairs: `State` 1 is
/// installed (others are being installed, converted or removed); a missing state counts as
/// installed. Names that can't be a share name are left out.
fn wsl_names(distros: impl IntoIterator<Item = (Option<String>, Option<u32>)>) -> Vec<String> {
    distros
        .into_iter()
        .filter(|(_, state)| state.is_none_or(|s| s == 1))
        .filter_map(|(name, _)| name)
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && !name.contains(['\\', '/', ':']))
        .collect()
}

#[cfg(test)]
mod pin_flag_tests {
    use super::only_process_flags;

    #[test]
    fn only_the_flags_of_arkes_own_processes_go() {
        for flags in [
            "--background",
            " --background ",
            "--relaunched --background",
            "--after-update 1234",
            "--after-update 0 --background",
            "--from-setup",
            "--relaunched --from-setup --background",
            "-Embedding",
        ] {
            assert!(only_process_flags(flags), "{flags}");
        }
        for kept in [
            "",
            r#""C:\Work""#,
            r"--background C:\Work",
            "--new-window",
            "--search notes",
        ] {
            assert!(!only_process_flags(kept), "{kept}");
        }
    }
}

#[cfg(test)]
mod wsl_tests {
    use super::wsl_names;

    /// Installed distros are listed by name; ones being installed or removed, nameless ones and
    /// names that can't be a share are not (#734: read from the registry, not `wsl.exe`).
    #[test]
    fn lists_installed_distros_by_name() {
        let name = |s: &str| Some(s.to_owned());
        let distros = [
            (name("Ubuntu-24.04"), Some(1)),
            (name("docker-desktop"), None),
            (name("Debian"), Some(3)),
            (None, Some(1)),
            (name("  "), Some(1)),
            (name(r"bad\name"), Some(1)),
        ];
        assert_eq!(wsl_names(distros), ["Ubuntu-24.04", "docker-desktop"]);
        assert!(wsl_names([]).is_empty());
    }
}

/// The server (`\\nas`) a shortcut points to. It is no file system path, so the link only holds
/// it as a shell item; anything else that is one (a printer, a web address) is `None` (#938).
fn shortcut_server(link: &windows::Win32::UI::Shell::IShellLinkW) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetNameFromIDList, SIGDN_DESKTOPABSOLUTEPARSING};
    // SAFETY: a plain call on a valid link; the list it returns is freed below.
    let item = unsafe { link.GetIDList() }.ok()?;
    // SAFETY: item is the list above, or null, which is an error.
    let name = unsafe { SHGetNameFromIDList(item, SIGDN_DESKTOPABSOLUTEPARSING) };
    // SAFETY: GetIDList allocated the list for this caller; not used after this.
    unsafe { CoTaskMemFree(Some(item.cast_const().cast())) };
    let name = name.ok()?;
    // SAFETY: a NUL-terminated string the call allocated.
    let text = unsafe { name.to_string() }.ok();
    // SAFETY: allocated for this caller; not used after this.
    unsafe { CoTaskMemFree(Some(name.0.cast_const().cast())) };
    let path = PathBuf::from(text?);
    arke_core::net::share_server(&path)
        .is_some()
        .then_some(path)
}

/// Writes a shortcut to `source` at `path`, over one that is there. COM must be initialized on this
/// thread.
fn save_shortcut(source: &Path, path: &Path) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    let target = wide(source.as_os_str());
    let link_path = wide(path.as_os_str());
    // SAFETY: COM is initialized on this thread. ShellLink is a built-in Windows component.
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: a plain call on a valid link; target is NUL-terminated and outlives it.
    unsafe { link.SetPath(PCWSTR(target.as_ptr())) }?;
    if let Some(dir) = source.parent() {
        let dir = wide(dir.as_os_str());
        // Ignored: the working directory is a convenience; the shortcut opens its target
        // without one, as the user asked.
        // SAFETY: as above, with dir.
        let _ = unsafe { link.SetWorkingDirectory(PCWSTR(dir.as_ptr())) };
    }
    let file: IPersistFile = link.cast()?;
    // SAFETY: a plain call on a valid object; link_path is NUL-terminated and outlives it.
    unsafe { file.Save(PCWSTR(link_path.as_ptr()), true) }
}

/// [`Shell::add_to_start`] into `programs`, the folder the Start menu lists. A shortcut goes in as
/// it is, with its arguments and icon.
fn add_to_apps(sources: &[PathBuf], programs: &Path) -> Result<Vec<PathBuf>, ShellError> {
    let _com = crate::platform::windows::fileops::Com::init()?;
    let mut made = Vec::new();
    let mut told = shell_notify::Pending::default();
    for source in sources {
        // Listed there already, maybe in a program's own folder.
        if source.starts_with(programs) {
            continue;
        }
        let is_link = is_lnk(source);
        let same = |there: &Path| {
            if is_link {
                matches!((std::fs::read(source), std::fs::read(there)), (Ok(a), Ok(b)) if a == b)
            } else {
                read_shortcut(there).is_some_and(|(target, _)| target == *source)
            }
        };
        let is_dir = source.is_dir();
        let path = crate::shell::shortcut_path_named(
            source,
            programs,
            |name| crate::shell::app_name(name, is_dir),
            |path| path.exists() && !same(path),
        );
        if path.exists() {
            continue;
        }
        if is_link {
            std::fs::copy(source, &path)?;
        } else {
            save_shortcut(source, &path)?;
        }
        told.push(shell_notify::Change::Created {
            path: path.clone(),
            is_dir: false,
        });
        made.push(path);
    }
    Ok(made)
}

/// What the shortcut at `path` points to, and whether that is a folder. Reads the `.lnk` only.
pub(crate) fn read_shortcut(path: &Path) -> Option<(PathBuf, bool)> {
    read_shortcut_record(path).map(|(target, folder)| (target, folder.unwrap_or(false)))
}

/// What the shortcut at `path` points to, and whether it recorded that as a folder: `None` when it
/// has no attributes of its target. Reads the `.lnk` only.
fn read_shortcut_record(path: &Path) -> Option<(PathBuf, Option<bool>)> {
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, WIN32_FIND_DATAW};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface;
    let _com = crate::platform::windows::fileops::Com::init().ok()?;
    let path_w = wide(path.as_os_str());
    let mut buf = vec![0u16; 32_768];
    let mut data = WIN32_FIND_DATAW::default();
    // Only the .lnk is read; no Resolve, so no UI.
    // SAFETY: COM is initialized on this thread. ShellLink is built in.
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let file: IPersistFile = link.cast().ok()?;
    // SAFETY: a plain call on a valid object; path_w is NUL-terminated and outlives the call.
    unsafe { file.Load(PCWSTR(path_w.as_ptr()), STGM_READ) }.ok()?;
    // SAFETY: a plain call on a valid link; buf and data are valid for the call.
    unsafe { link.GetPath(&mut buf, &raw mut data, 0) }.ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if len == 0 {
        return shortcut_server(&link).map(|server| (server, Some(true)));
    }
    let target = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    let attributes = data.dwFileAttributes;
    let folder = (attributes != 0).then_some(attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0);
    Some((target, folder))
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    /// A shortcut to a server holds no path, only a shell item (#938); one to This PC is no
    /// server and stays unread.
    #[test]
    fn a_shortcut_to_a_server_is_read() {
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, SHParseDisplayName, ShellLink};
        use windows::core::Interface as _;
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, target: &str| {
            let _com = crate::platform::windows::fileops::Com::init().unwrap();
            let target = wide(target);
            let mut item = std::ptr::null_mut();
            // SAFETY: target is NUL-terminated; the list is freed below.
            unsafe {
                SHParseDisplayName(PCWSTR(target.as_ptr()), None, &raw mut item, 0, None).unwrap();
            }
            // SAFETY: COM is initialized on this thread; ShellLink is built in.
            let link: IShellLinkW =
                unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
            // SAFETY: item is the list made above.
            unsafe { link.SetIDList(item) }.unwrap();
            // SAFETY: made for this caller; not used after this.
            unsafe { CoTaskMemFree(Some(item.cast_const().cast())) };
            let path = dir.path().join(name);
            let file = wide(path.as_os_str());
            let saved: IPersistFile = link.cast().unwrap();
            // SAFETY: file is NUL-terminated and outlives the call.
            unsafe { saved.Save(PCWSTR(file.as_ptr()), true) }.unwrap();
            path
        };
        let server = read_shortcut(&make("server.lnk", r"\\localhost"));
        assert_eq!(
            server.map(|(path, dir)| (path.to_string_lossy().to_lowercase(), dir)),
            Some((r"\\localhost".to_owned(), true))
        );
        let this_pc = make("pc.lnk", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");
        assert_eq!(read_shortcut(&this_pc), None);
    }
}

/// Reads Windows Explorer's "Network locations" (`FOLDERID_NetHood`).
fn network_shortcuts() -> Vec<Place> {
    let Some(root) = known_folder(&FOLDERID_NetHood) else {
        return Vec::new();
    };
    read_network_shortcuts(&root, read_shortcut)
}

/// Makes the network location `name` for `share` in the network locations folder `root`, as File
/// Explorer's "Add a network location" does: a folder with a `desktop.ini` that makes it a folder
/// shortcut, and a `target.lnk` that `write_link(lnk, share)` writes. A name that is taken gets
/// " (2)" and so on; the folder made is returned (#1291).
fn make_network_location(
    root: &Path,
    name: &str,
    share: &Path,
    write_link: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    // Not in a folder's name: its separators, the characters Windows forbids, and the dots and
    // spaces it can't end with.
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "\\/:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim().trim_end_matches('.').trim_end();
    let clean = if clean.is_empty() { "_" } else { clean };
    std::fs::create_dir_all(root)?;
    let mut folder = None;
    for n in 1..100 {
        let candidate = if n == 1 {
            root.join(clean)
        } else {
            root.join(format!("{clean} ({n})"))
        };
        match std::fs::create_dir(&candidate) {
            Ok(()) => {
                folder = Some(candidate);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let folder = folder.ok_or_else(|| std::io::Error::other("no free name for the location"))?;
    if let Err(e) = fill_network_location(&folder, share, &write_link) {
        // Nothing half made is left behind.
        let _ = std::fs::remove_dir_all(&folder);
        return Err(e);
    }
    Ok(folder)
}

/// The files of the network location `folder`, just made empty (see [`make_network_location`]).
fn fill_network_location(
    folder: &Path,
    share: &Path,
    write_link: &impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    /// Attribute bits: read-only (what makes the shell read the folder's `desktop.ini`), hidden
    /// and system.
    const READ_ONLY: u32 = 0x1;
    const HIDDEN_SYSTEM: u32 = 0x2 | 0x4;
    let ini = folder.join("desktop.ini");
    std::fs::write(
        &ini,
        "[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\nFlags=2\r\n",
    )?;
    write_link(&folder.join("target.lnk"), share)?;
    // Without them the shell shows a plain folder, and the file where it shouldn't be. Only
    // asked for: a folder that stays plain is still listed here.
    for (path, bits) in [(ini.as_path(), HIDDEN_SYSTEM), (folder, READ_ONLY)] {
        let name = wide(path.as_os_str());
        // SAFETY: name is NUL-terminated and outlives the call.
        let _ =
            unsafe { SetFileAttributesW(PCWSTR(name.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(bits)) };
    }
    Ok(())
}

/// A network location's `target.lnk`: a shortcut to `share`.
fn write_share_link(lnk: &Path, share: &Path) -> Result<(), ShellError> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface;
    let _com = crate::platform::windows::fileops::Com::init()?;
    let target = wide(share.as_os_str());
    let save_to = wide(lnk.as_os_str());
    // SAFETY: COM is initialized on this thread. ShellLink is a built-in Windows component.
    let shell_link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: a plain call on a valid link; target is NUL-terminated and outlives the call.
    unsafe { shell_link.SetPath(PCWSTR(target.as_ptr())) }?;
    let file: IPersistFile = shell_link.cast()?;
    // SAFETY: a plain call on a valid object; save_to is NUL-terminated and outlives the call.
    Ok(unsafe { file.Save(PCWSTR(save_to.as_ptr()), true) }?)
}

/// What File Explorer calls a network location it makes for `share` (`\\server\share`):
/// "share on server".
fn network_location_name(share: &Path) -> String {
    let text = share.to_string_lossy();
    let mut parts = text.trim_start_matches('\\').split('\\');
    if let (Some(server), Some(name)) = (parts.next(), parts.next())
        && !server.is_empty()
        && !name.is_empty()
    {
        return t!("net.location_name", share = name, server = server).into_owned();
    }
    text.into_owned()
}

fn read_network_shortcuts(
    root: &Path,
    resolve: impl Fn(&Path) -> Option<(PathBuf, bool)>,
) -> Vec<Place> {
    use std::io::Read as _;

    const MAX_INI: u64 = 64 * 1024;
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let folder = entry.path();
        let Ok(file) = std::fs::File::open(folder.join("desktop.ini")) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(MAX_INI).read_to_end(&mut bytes).is_err()
            || !arke_core::folder_shortcut::is_folder_shortcut_bytes(&bytes)
        {
            continue;
        }
        let lnk = folder.join("target.lnk");
        if !lnk.is_file() {
            continue;
        }
        let Some((target, _)) = resolve(&lnk) else {
            continue;
        };
        let label = entry.file_name().to_string_lossy().into_owned();
        found.push(Place {
            label,
            path: target,
            kind: PlaceKind::Drive {
                remote: true,
                space: None,
            },
        });
    }
    found.sort_by_cached_key(|p| arke_core::sort::NameKey::new(&p.label));
    found
}

#[cfg(test)]
mod floppy_tests {
    use super::*;

    #[test]
    fn floppy_drives_are_told_by_their_device() {
        assert!(looks_like_floppy('A', Some(r"\Device\Floppy0")));
        // A USB floppy drive can get any letter.
        assert!(looks_like_floppy('F', Some(r"\Device\Floppy1")));
        // A card reader or USB stick moved to A: is not one.
        assert!(!looks_like_floppy('A', Some(r"\Device\HarddiskVolume7")));
        assert!(!looks_like_floppy('E', Some(r"\Device\HarddiskVolume7")));
        // Unknown device: A: and B: are kept for floppy drives.
        assert!(looks_like_floppy('B', None));
        assert!(!looks_like_floppy('E', None));
    }

    #[test]
    fn the_dos_device_table_answers_for_the_system_drive() {
        let device = dos_device('C').expect("C: is mapped");
        assert!(device.starts_with(r"\Device\"), "{device}");
        assert!(!looks_like_floppy('C', Some(&device)));
    }
}

#[cfg(test)]
mod network_shortcut_tests {
    use super::*;

    /// A network location made here is read back as one, and a name that is taken is not
    /// overwritten (#1291).
    #[test]
    fn a_network_location_made_here_is_listed_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let share = Path::new(r"\\nas\media");
        let link =
            |lnk: &Path, share: &Path| std::fs::write(lnk, share.to_string_lossy().as_bytes());
        make_network_location(root, "media on nas", share, link).unwrap();
        make_network_location(root, "media on nas", share, link).unwrap();
        make_network_location(root, "a/b:c", Path::new(r"\\nas\other"), link).unwrap();
        let places = read_network_shortcuts(root, |lnk| {
            let text = std::fs::read_to_string(lnk).ok()?;
            Some((PathBuf::from(text), true))
        });
        let labels: Vec<&str> = places.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["a_b_c", "media on nas", "media on nas (2)"]);
        // As text: `\\nas` alone is no UNC prefix, so `Path::starts_with` would never match it.
        assert!(
            places
                .iter()
                .all(|p| p.path.to_string_lossy().starts_with(r"\\nas\"))
        );
    }

    #[test]
    fn imports_valid_folder_shortcuts_and_skips_incomplete_or_unresolvable_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Valid shortcut #1 (sorted second).
        let nas = root.join("NAS Share");
        std::fs::create_dir(&nas).unwrap();
        std::fs::write(
            nas.join("desktop.ini"),
            "[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\nFlags=2\r\n",
        )
        .unwrap();
        std::fs::write(nas.join("target.lnk"), b"lnk").unwrap();

        // Valid shortcut #2 (sorted first by lowercase label).
        let docs = root.join("alpha Docs");
        std::fs::create_dir(&docs).unwrap();
        std::fs::write(
            docs.join("desktop.ini"),
            "[.ShellClassInfo]\r\nCLSID2={0afaced1-e828-11d1-9187-b532f1e9575d}\r\n",
        )
        .unwrap();
        std::fs::write(docs.join("target.lnk"), b"lnk").unwrap();

        // Missing CLSID2 -> skipped.
        let plain = root.join("PlainFolder");
        std::fs::create_dir(&plain).unwrap();
        std::fs::write(
            plain.join("desktop.ini"),
            "[.ShellClassInfo]\r\nFlags=2\r\n",
        )
        .unwrap();
        std::fs::write(plain.join("target.lnk"), b"lnk").unwrap();

        // Missing target.lnk -> skipped.
        let no_lnk = root.join("NoTargetLnk");
        std::fs::create_dir(&no_lnk).unwrap();
        std::fs::write(
            no_lnk.join("desktop.ini"),
            "[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\n",
        )
        .unwrap();

        // Unresolvable target.lnk (e.g. non-filesystem URL) -> skipped.
        let ftp = root.join("FtpSite");
        std::fs::create_dir(&ftp).unwrap();
        std::fs::write(
            ftp.join("desktop.ini"),
            "[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\n",
        )
        .unwrap();
        std::fs::write(ftp.join("target.lnk"), b"lnk").unwrap();

        // Plain file at root -> skipped.
        std::fs::write(root.join("stray.txt"), b"x").unwrap();

        let places = read_network_shortcuts(root, |lnk| {
            let folder = lnk.parent()?.file_name()?.to_str()?;
            match folder {
                "NAS Share" => Some((PathBuf::from(r"\\nas\share"), true)),
                "alpha Docs" => Some((PathBuf::from(r"\\server\docs"), true)),
                _ => None,
            }
        });

        assert_eq!(places.len(), 2);
        assert_eq!(places[0].label, "alpha Docs");
        assert_eq!(places[0].path, PathBuf::from(r"\\server\docs"));
        assert_eq!(
            places[0].kind,
            PlaceKind::Drive {
                remote: true,
                space: None,
            }
        );
        assert_eq!(places[1].label, "NAS Share");
        assert_eq!(places[1].path, PathBuf::from(r"\\nas\share"));
        assert_eq!(
            places[1].kind,
            PlaceKind::Drive {
                remote: true,
                space: None,
            }
        );
    }
}

#[cfg(test)]
mod vmware_staging_tests {
    use super::{bytes_under, vmware_staging};
    use std::path::{Path, PathBuf};

    /// #678: inside a virtual machine the listed path names VMware's folder (above the batch);
    /// on the host only names are listed, and the folder is the one in the user's temp folder.
    #[test]
    fn vmwares_folder_is_found_from_the_listed_paths_or_the_temp_folder() {
        let temp = Path::new(r"C:\Users\x\AppData\Local\Temp");
        let inside = [PathBuf::from(
            r"C:\Users\tester\AppData\Local\Temp\vmware-tester\VMwareDnD\2bb06846\big.bin",
        )];
        assert_eq!(
            vmware_staging(&inside, temp, "x"),
            Some(PathBuf::from(
                r"C:\Users\tester\AppData\Local\Temp\vmware-tester\VMwareDnD"
            ))
        );
        let host = [PathBuf::from("vm-folder"), PathBuf::from("vm-big.bin")];
        assert_eq!(
            vmware_staging(&host, temp, "felix"),
            Some(temp.join("vmware-felix").join("VMwareDnD"))
        );
        assert_eq!(vmware_staging(&host, temp, ""), None, "no user to go by");
        assert_eq!(vmware_staging(&[], temp, "felix"), None);
    }

    /// What has come is counted in every batch folder below, and a folder not there yet counts
    /// as nothing.
    #[test]
    fn bytes_under_counts_files_in_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a").join("b")).unwrap();
        std::fs::write(dir.path().join("a").join("one.bin"), [0u8; 300]).unwrap();
        std::fs::write(dir.path().join("a").join("b").join("two.bin"), [0u8; 45]).unwrap();
        assert_eq!(bytes_under(dir.path()), 345);
        assert_eq!(bytes_under(&dir.path().join("not-yet")), 0);
    }
}
