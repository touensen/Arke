// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! [`crate::platform::sys`] where Arke isn't ported, grouped as there. What each answers follows
//! the rule of the module above: nothing found, nothing done, unsupported, or a neutral default.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
#[cfg(not(target_os = "linux"))]
use std::sync::Arc;
#[cfg(not(target_os = "linux"))]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arke_core::journal::{Cursor, Journal, JournalCallback};
use arke_core::net::{NetProbe, Reach};
#[cfg(not(target_os = "linux"))]
use arke_remote::RemoteResult;
#[cfg(not(target_os = "linux"))]
use arke_remote::mtp::{Device, NoDevices, Object, Portable};

use super::VirtualDrop;
#[cfg(not(target_os = "linux"))]
use crate::instance::{Asked, Quit, Reply, Request, SendOutcome};
use crate::platform::DropEffect;
#[cfg(not(target_os = "linux"))]
use crate::platform::{DriveEvent, error::PlatformError};
use crate::shell::{ShellError, WindowRef};

// ─── The current user, the whole-computer search service and remote places

/// The current user's SID: a Windows notion, so none here.
pub(crate) fn current_user_sid() -> Option<String> {
    None
}

/// The search service's journal of the drives' changes and file tables: there is no service
/// here, so no drive has a position, and following or listing one is unsupported.
#[cfg(not(target_os = "linux"))] // Ported: `arke_indexd::client`.
#[derive(Default)]
pub(crate) struct SearchServiceJournal;

#[cfg(not(target_os = "linux"))]
impl SearchServiceJournal {
    /// The service's journal (there is none to connect to).
    pub(crate) fn new() -> Self {
        Self
    }
}

#[cfg(not(target_os = "linux"))]
impl Journal for SearchServiceJournal {
    fn cursor(&self, _root: &Path) -> Option<Cursor> {
        None
    }

    fn follow(
        &self,
        _root: &Path,
        _from: Cursor,
        _on_event: JournalCallback,
    ) -> io::Result<Box<dyn Send>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Whether the search service is installed: there is none here.
#[cfg(not(target_os = "linux"))]
pub(crate) fn search_service_installed() -> bool {
    false
}

/// The installed search service's version: none here.
#[cfg(not(target_os = "linux"))]
pub(crate) fn search_service_version() -> Option<String> {
    None
}

/// Whose profile folders the search service lists without contents: no service here.
#[cfg(not(target_os = "linux"))]
pub(crate) fn search_service_profiles() -> Option<arke_core::dirsize::Profiles> {
    None
}

/// Who the search service is installed for: no service here.
#[cfg(not(target_os = "linux"))]
pub(crate) fn search_service_user() -> Option<String> {
    None
}

/// The encoding of the system's language: not read here.
#[cfg(not(target_os = "linux"))] // Ported: `arke_platform::linux::system`.
pub(crate) const fn ansi_encoding() -> Option<&'static arke_remote::Encoding> {
    None
}

/// Where remembered passwords go: nowhere here, nothing is remembered.
pub(crate) use arke_remote::creds::NoSecrets as SystemSecrets;

/// Phones and other portable devices: none are found here.
#[cfg(not(target_os = "linux"))] // Ported: `arke_platform::linux::gvfs_devices`.
#[derive(Default)]
pub(crate) struct SystemPortable;

#[cfg(not(target_os = "linux"))]
impl SystemPortable {
    /// The devices' backend (none are found).
    pub(crate) fn new() -> Self {
        Self
    }
}

#[cfg(not(target_os = "linux"))]
impl Portable for SystemPortable {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        NoDevices.devices()
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        NoDevices.list(device, path)
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        NoDevices.stat(device, path)
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn io::Write,
        max: u64,
        sink: &dyn arke_remote::TransferSink,
    ) -> RemoteResult<u64> {
        NoDevices.read(device, path, out, max, sink)
    }
}

// ─── Locale

/// The UI language: `ARKE_LANG` when set, as on Windows, else English (the system's language
/// isn't read here).
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn ui_locale() -> String {
    std::env::var("ARKE_LANG").unwrap_or_else(|_| "en".to_owned())
}

/// The user's locale name: a neutral default, the system's isn't read here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn user_locale_name() -> String {
    "en-US".to_owned()
}

/// The language the system shows its own texts in: not known here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn system_display_locale() -> Option<&'static str> {
    None
}

/// The locale text is laid out in for UI language `ui`: the system's is kept.
pub(crate) fn text_locale(_ui: &str, _system: &str) -> Option<&'static str> {
    None
}

// ─── System UI preferences: the defaults Windows ships with, nothing read from the system

/// Whether access keys are always underlined: not by default.
pub(crate) fn keyboard_cues_always() -> bool {
    false
}

/// The double-click time: Windows' default, 500 ms.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn double_click_time() -> Duration {
    Duration::from_millis(500)
}

/// How long the pointer rests before it counts as hovering: Windows' default, 400 ms.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn mouse_hover_time() -> Duration {
    Duration::from_millis(400)
}

/// How many `ScrollDelta::Lines` one wheel notch is worth: here a notch is one line.
pub(crate) const fn wheel_lines_per_notch() -> f32 {
    1.
}

/// Whether the pointer moves to a dialog's default button: not here.
pub(crate) fn snap_to_default_button() -> bool {
    false
}

/// Puts the pointer at a point on the screen: not here.
pub(crate) fn move_cursor_to(_x: i32, _y: i32) {}

/// Whether the mouse event being handled came from a finger or a pen: not told here.
pub(crate) fn pointer_is_touch_or_pen() -> bool {
    false
}

/// Re-reads the system's animation and scrollbar settings: none are read here, the widgets keep
/// their defaults.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn refresh_ui_settings() {}

/// [`refresh_ui_settings`], and the animation setting applied to GPUI, as on Windows.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn sync_ui_settings(cx: &mut gpui::App) {
    refresh_ui_settings();
    cx.set_reduce_motion(!crate::motion::enabled());
}

/// Gives a window a dark or light frame: the frame is the system's here, left as it is.
pub(crate) fn set_dark_frame(_window: WindowRef, _dark: bool) {}

/// Whether the system draws Mica behind windows: not here.
pub(crate) fn supports_mica() -> bool {
    false
}

/// The system's accent color: not read here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn system_accent() -> Option<u32> {
    None
}

// ─── Arke's own windows: the system's handles to them aren't used here, so nothing is moved,
// raised, restored or labelled, and no other program sends them requests

/// Arke's windows front to back: not known here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs` (X11).
pub(crate) fn windows_front_to_back() -> Vec<isize> {
    Vec::new()
}

/// Brings `window` to the foreground: left to the system here.
pub(crate) fn bring_to_front(_window: WindowRef, _also: Option<u32>) {}

/// Whether each of `windows` is on the virtual desktop in use: none are told apart here, so all
/// are.
pub(crate) fn on_current_desktop(windows: &[WindowRef]) -> Vec<bool> {
    vec![true; windows.len()]
}

/// Whether the window in front is one of Arke's: GPUI's active window says it here.
pub(crate) const fn owns_foreground() -> bool {
    true
}

/// Shows file operations' progress on `window`'s taskbar button: there is no such bar here.
pub(crate) fn set_taskbar_progress(
    _window: WindowRef,
    _progress: crate::platform::types::TaskbarProgress,
) {
}

/// Moves `window` to `bounds` on a monitor: left where it is here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs` (X11).
pub(crate) fn move_window(
    _window: WindowRef,
    _monitor: u64,
    _screen: gpui::Bounds<gpui::Pixels>,
    _bounds: gpui::Bounds<gpui::Pixels>,
) {
}

/// Stacks Arke's windows front to back: left to the system here.
pub(crate) fn stack_windows(_front_to_back: &[WindowRef]) {}

/// Restores `window` from maximized or minimized: left as it is here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs` (X11).
pub(crate) fn restore_window(_window: WindowRef) {}

/// Answers requests other programs send to Arke's windows: none arrive here.
pub(crate) fn serve_window_requests(
    _handler: impl Fn(isize, &[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) {
}

/// Labels `window` as Arke's on the taskbar: no taskbar identity here.
pub(crate) fn label_app_window(_window: WindowRef) {}

/// Takes Arke's taskbar identity for this process: none here.
pub(crate) fn take_taskbar_identity() {}

/// Whether Shift is held now: never known here.
pub(crate) const fn shift_down() -> bool {
    false
}

/// What the UI thread is busy with: GPUI's message loop keeps no mark here, so never known (and
/// the stall log doesn't start).
pub(crate) fn ui_activity() -> Option<crate::ui_stall::UiSample> {
    None
}

/// Runs `f` once the graphics devices made ahead exist: none are made ahead here, so at once.
/// Returns whether `f` is still to run (never here).
pub(crate) fn when_devices_ready(f: impl FnOnce() + Send + 'static) -> bool {
    f();
    false
}

/// Remembers the UI thread for the stall log: there is none here.
pub(crate) fn note_ui_thread() {}

/// Waits for the UI thread to become busy: never called here, as the stall log doesn't start.
pub(crate) fn wait_ui_busy(_timeout: Option<std::time::Duration>) {}

// ─── Process and system

/// Whether background work may run now: nothing here says otherwise.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn background_work_ok() -> bool {
    true
}

/// The current time, for date filters in global search. The local time zone isn't read here,
/// so times are UTC.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    arke_core::index_query::Clock { now, utc_offset: 0 }
}

/// Lowers this thread's I/O priority: left as it is here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn lower_io_priority() {}

/// Opens `target` in the system's file manager: not supported here.
pub(crate) fn open_in_explorer(_target: &str) -> bool {
    false
}

/// Runs `exe` as administrator and waits for it: not supported here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn run_elevated(_exe: &Path, _args: &str) -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether running something as administrator failed because the answer was no.
pub(crate) fn elevation_declined(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
}

/// The Windows version: none here.
pub(crate) fn windows_version() -> Option<(u32, u32, u32)> {
    None
}

/// Whether the network connection is metered: not known here, so not.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn connection_metered() -> bool {
    false
}

/// Whether the system is shutting down: not told here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn shutting_down() -> bool {
    false
}

// ─── Drives: no drive letters here, and nothing is known about the disks

/// Whether the drive at `root` is a spinning disk: not known here, so not.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn drive_seeks(_root: &Path) -> bool {
    false
}

/// Whether the drive at `root` is a spinning disk: not known here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn drive_seek_penalty(_root: &Path) -> Option<bool> {
    None
}

/// Whether watching a whole tree for changes costs nothing until something changes: not known
/// here, so not.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) const fn tree_watch_is_free() -> bool {
    false
}

/// The device behind drive letter `letter`: no drive letters here.
pub(crate) fn dos_device(_letter: char) -> Option<String> {
    None
}

/// The fixed drives' roots: no drive letters here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn fixed_drive_roots() -> Vec<PathBuf> {
    Vec::new()
}

/// The network drives' roots: no drive letters here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn network_drive_roots() -> Vec<PathBuf> {
    Vec::new()
}

/// Where file systems are mounted: not known here, so no folder gets thumbnails.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn mount_points() -> Vec<PathBuf> {
    Vec::new()
}

/// The mount point `path` is on: not known here, so a drag copies between any two folders.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn mount_point_of(_path: &Path) -> Option<PathBuf> {
    None
}

/// Whether `path` is on the network: not told here, so not.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn is_network_path(_path: &Path) -> bool {
    false
}

/// The room left on the drive holding `dir`: not known here.
pub(crate) fn free_space(_dir: &Path) -> Option<u64> {
    None
}

/// The drive letters, for a problem report: none here.
pub(crate) fn report_drives() -> Vec<crate::platform::types::DriveReport> {
    Vec::new()
}

/// The full Windows version, for a problem report: none here (Linux says its distribution).
pub(crate) fn report_edition() -> Option<crate::platform::types::WindowsEdition> {
    None
}

/// The libraries from other companies in Arke's process, for a problem report: not told here.
pub(crate) fn report_modules() -> Vec<crate::platform::types::LoadedModule> {
    Vec::new()
}

/// The monitors, for a problem report: not told here (the window's own size and scale are).
pub(crate) fn report_display(
    _window: Option<crate::platform::types::WindowRef>,
) -> crate::platform::types::DisplayReport {
    crate::platform::types::DisplayReport::default()
}

/// What a drive letter is: there are no drive letters here.
pub(crate) fn drive_type(_letter: char) -> u32 {
    0
}

/// The security software, for a problem report: there is no security center to ask here.
pub(crate) fn report_security() -> crate::platform::types::SecurityReport {
    crate::platform::types::SecurityReport::default()
}

/// Network paths: no mapped drives to resolve, and whether a server answers isn't known.
pub(crate) struct SystemNetProbe;

impl NetProbe for SystemNetProbe {
    fn unc(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    fn reach(&self, _server: &str) -> Reach {
        Reach::Unknown
    }
}

// ─── File operations and drags from other programs: no fast paths, and nothing a drop carries
// but its paths

/// Follows the "fast copy" setting: there is no fast path here.
pub(crate) fn set_fast_copy(_on: bool) {}

/// Follows the "fast recycle" setting: there is no fast path here.
pub(crate) fn set_fast_recycle(_on: bool) {}

/// Whether dropped paths stand for virtual files: never here.
pub(crate) fn is_virtual_drop(_paths: &[PathBuf]) -> bool {
    false
}

/// Whether dropped paths stand for a drop for the shell: never here.
pub(crate) fn is_shell_drop(_paths: &[PathBuf]) -> bool {
    false
}

/// Hands the drop being handled to the shell's drop target in `dest`: no drop carries one here.
pub(crate) fn drop_for_shell(
    _dest: &Path,
    _modifiers: gpui::Modifiers,
) -> Option<Result<(), ShellError>> {
    None
}

/// Copies a program's placeholder folders through the shell's copy engine: no program drags them
/// here, so the drop goes on as any other.
pub(crate) fn copy_placeholders(
    _paths: &[PathBuf],
    _dest: &Path,
) -> Option<Result<(), ShellError>> {
    None
}

/// The virtual files of the drop being handled: there are none to read here.
pub(crate) fn take_virtual_drop() -> Option<Result<VirtualDrop, ShellError>> {
    None
}

/// What a thread is set up as for reading dropped or copied data: nothing needs setting up
/// here, so dropping it does nothing.
pub(crate) struct ThreadSetup;

/// Sets this thread up for the clipboard's data: nothing to set up here.
pub(crate) fn clipboard_thread() -> ThreadSetup {
    ThreadSetup
}

/// Lets Cancel interrupt the calls into the program that copied the clipboard's files: none are
/// made here.
pub(crate) fn cancel_source_calls(
    _progress: &std::sync::Arc<crate::shell::OpProgress>,
) -> ThreadSetup {
    ThreadSetup
}

/// Asks the program that put files on the clipboard for them: not asked here.
pub(crate) fn ask_for_clipboard_files() -> Option<ThreadSetup> {
    None
}

/// Pastes the clipboard's data object through the copy engine (#678): no such engine here, so
/// files the clipboard lists that aren't there can't be pasted.
pub(crate) fn paste_clipboard_object(
    _dest: &std::path::Path,
    _owner: Option<WindowRef>,
    _progress: &std::sync::Arc<crate::shell::OpProgress>,
) -> (
    Result<crate::shell::OpOutcome, crate::shell::ShellError>,
    Option<crate::shell::Undo>,
) {
    (Err(crate::shell::ShellError::ClipboardEmpty), None)
}

/// Has a virtual machine's tools bring over the files the clipboard lists (#678): there is no
/// shell here to make them do it.
pub(crate) fn bring_over_files(
    _listed: &[std::path::PathBuf],
    _dest: &std::path::Path,
    _progress: &std::sync::Arc<crate::shell::OpProgress>,
) -> Result<crate::shell::BroughtOver, crate::shell::ShellError> {
    Err(crate::shell::ShellError::ClipboardEmpty)
}

/// Sets this thread up for a drop's data: nothing to set up here.
pub(crate) fn drop_thread() -> ThreadSetup {
    ThreadSetup
}

/// Whether the source of the drag from another program allows `effect`: true, as with no such
/// drag (the source isn't asked here).
pub(crate) fn drop_allows(_effect: DropEffect) -> bool {
    true
}

/// Shows what a drop where the cursor is would do: the cursor is the system's here.
pub(crate) fn show_drop_effect(_effect: Option<DropEffect>) {}

/// Says whether a drop where the cursor is can start before its files are there: they always are
/// here.
pub(crate) fn let_drop_wait(_may: bool) {}

/// The files of the drop being handled, asked for in the background: they are there already.
pub(crate) fn files_after_drop<T>(
    _hold: impl FnOnce(Vec<PathBuf>) -> T + Send + 'static,
) -> Option<flume::Receiver<T>> {
    None
}

/// Whether the drag from another program is made with the right button: not told here.
pub(crate) fn dropped_with_right_button() -> bool {
    false
}

/// Runs `f` as the system's file operations need: nothing needs a thread of its own here, so it
/// runs on this one.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn run_on_file_op_thread<T: Send>(f: impl FnOnce() -> T + Send) -> io::Result<T> {
    Ok(f())
}

/// Whether a program has `path` open: not told here, so not.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn file_in_use(_path: &Path) -> bool {
    false
}

/// The HTTP transport for WebDAV: none here, and the log says so.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn webdav_transport() -> Option<Arc<dyn arke_remote::dav::Transport>> {
    log::info!("WebDAV: no HTTP transport on this system yet");
    None
}

/// Whether the system's cloud file API is there: not here.
pub(crate) fn cloud_files_available() -> bool {
    false
}

// ─── Arke's process: how it starts and ends, priority, consoles and crashes

/// What the system needs before Arke's process ends: nothing here.
pub(crate) fn before_quit() {}

/// What the system needs once Arke's last window closes and it waits in the background: nothing
/// here.
pub(crate) fn before_background() {}

/// Letting the GPU devices go with no window needed: the renderer here keeps them.
pub(crate) fn release_gpu() {}

/// Telling the app as the user goes away or comes back: not told apart here.
pub(crate) fn on_user_presence(_callback: impl Fn(Option<&'static str>) + Send + Sync + 'static) {}

/// Making the GPU devices again ahead of a window: nothing was let go here.
pub(crate) fn prepare_gpu() {}

/// Whether a window is minimized: not told apart here, so none is taken for one.
pub(crate) const fn is_minimized(_window: WindowRef) -> bool {
    false
}

/// A minimized window giving back its swap chain when memory is short: the renderer here keeps
/// it.
pub(crate) const fn release_minimized_surface(_window: WindowRef) -> bool {
    false
}

/// Sums the Recycle Bin ahead of the first delete: no fast Recycle Bin here.
pub(crate) fn warm_up_recycle_bin() {}

/// The platform's one-shot helper commands: none here.
pub(crate) fn run_helper(_args: &[String]) -> Option<ExitCode> {
    None
}

/// Arke's program started to run an operation as administrator: no such helper here.
pub(crate) fn admin_helper(_args: &[String]) -> Option<ExitCode> {
    None
}

/// What a starting Arke does about running as administrator: here it always starts as usual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElevationPlan {
    /// Start as usual, resident included.
    Normal,
}

/// The plan for this process: as usual, elevation isn't looked at here.
pub(crate) fn elevation_plan() -> ElevationPlan {
    ElevationPlan::Normal
}

/// Starts Arke again without administrator rights: never needed here, so it runs on.
pub(crate) fn start_unelevated(_plan: ElevationPlan) -> bool {
    false
}

/// Marks a copy started again without a mitigation; the same as on Windows, so it never reads
/// as a path.
pub(crate) const RELAUNCHED_ARG: &str = "--relaunched";

/// The remembered RedirectionGuard policy setting: no such mitigation here, so it stays as
/// stored.
pub(crate) fn remembered_redirection_policy(stored: bool) -> bool {
    stored
}

/// Starts Arke again without RedirectionGuard: no such mitigation here, so it runs on.
pub(crate) fn restart_unguarded(_by_policy: impl FnOnce() -> bool) -> bool {
    false
}

/// The desktop's account's light or dark mode when Arke runs as another account: not known here.
pub(crate) fn desktop_user_light_theme() -> Option<bool> {
    None
}

/// Marks an Arke the installer starts; the same as on Windows, so it never reads as a path.
pub(crate) const FROM_SETUP_ARG: &str = "--from-setup";

/// Starts Arke again outside the installer: no installer here, so it runs on.
pub(crate) fn restart_outside_setup(_from_setup: bool) -> bool {
    false
}

/// Reaches the terminal that started Arke: its output already does here.
pub(crate) fn attach_parent_console() -> bool {
    false
}

/// Ends a helper process with Arke: not arranged here.
pub(crate) fn end_with_arke(_child: &Child) {}

/// This process's memory use: not read here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn memory_use() -> Option<(u64, u64, u64, u64)> {
    None
}

/// The handles, GDI and USER objects and threads this process holds: not read here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn resource_counts() -> crate::platform::types::ResourceCounts {
    crate::platform::types::ResourceCounts::default()
}

/// A crash about to end the process, as the Windows layer reports it (Linux's makes one from what
/// its signal handler reads, without the stack).
pub(crate) struct Crash<'a> {
    pub(crate) code: u32,
    pub(crate) address: usize,
    pub(crate) module: String,
    pub(crate) access: Option<(&'static str, usize)>,
    _context: std::marker::PhantomData<&'a ()>,
}

impl Crash<'_> {
    /// A crash with no more known of it than its code, address and module.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only Linux reports crashes without Windows")
    )]
    pub(crate) const fn new(code: u32, address: usize, module: String) -> Self {
        Self {
            code,
            address,
            module,
            access: None,
            _context: std::marker::PhantomData,
        }
    }

    /// The callers on the stack: none known here.
    #[cfg_attr(
        target_os = "linux",
        expect(
            clippy::unused_self,
            reason = "called as Windows' crash, which walks its context"
        )
    )]
    pub(crate) const fn stack(&self, _max: usize) -> Vec<String> {
        Vec::new()
    }
}

/// Calls `handler` when a crash is about to end the process: not hooked here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn on_crash(_handler: fn(&Crash<'_>)) {}

/// Whether the process `pid` still runs: not told here, so it counts as running and nothing of
/// it is cleaned up.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn process_running(_pid: u32) -> bool {
    true
}

/// Lowers or restores the whole process's priority in the background: left as it is here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn set_background_priority(_background: bool) {}

/// This thread at background priority: not supported here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn set_thread_background_priority() -> Result<(), impl std::fmt::Display> {
    Err::<(), _>(PlatformError::Unsupported)
}

/// The program that replaced the running one on disk while it ran: not told here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) const fn replaced_program() -> Option<PathBuf> {
    None
}

/// Waits for the process `pid` to end: not told here, so it returns at once.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn wait_for_process(_pid: u32, _timeout: Duration) {}

/// `command` starts without any console: consoles aren't the system's here, it is left as it is.
pub(crate) fn without_any_console(command: &mut Command) -> &mut Command {
    command
}

/// `command` starts without a console window: none opens here, it is left as it is.
pub(crate) fn without_console(command: &mut Command) -> &mut Command {
    command
}

// ─── Video in Quick Look: no player here. `Shell::open_video` finds none, and `arke
// --video-host` plays nothing.

/// Closes a texture handle a video host gave: none are given here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn close_shared_handle(_handle: u64) {}

/// A finer timer for the video host: left as it is here.
pub(crate) fn precise_video_timer() {}

// ─── Arke's own pipe: no resident Arke here, so every launch runs on its own

/// Holding it makes this process the resident Arke: never held here, so there is no value of
/// this type.
#[cfg(not(target_os = "linux"))] // Ported: `linux/instance.rs`.
pub(crate) enum Listener {}

/// Asks the resident Arke an integration API request: there is none.
#[cfg(not(target_os = "linux"))] // Ported: `linux/instance.rs`.
pub(crate) fn ask(_json: &str, _timeout: Duration) -> Asked {
    Asked::NoServer
}

/// Becomes the resident Arke: not here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/instance.rs`.
pub(crate) fn listen() -> Option<Listener> {
    None
}

/// The program the process `pid` runs: not read here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn process_exe(_pid: u32) -> Option<PathBuf> {
    None
}

/// Asks the resident Arke running `exe` to quit: there is none.
#[cfg(not(target_os = "linux"))] // Ported: `linux/instance.rs`.
pub(crate) fn quit_resident_of(_exe: &Path, _timeout: Duration) -> Quit {
    Quit::Gone
}

/// Whether a resident Arke runs: never here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/instance.rs`.
pub(crate) fn resident_exists() -> bool {
    false
}

/// Hands a request to the resident Arke: there is none.
#[cfg(not(target_os = "linux"))] // Ported: `linux/instance.rs`.
pub(crate) fn send(_req: &Request, _timeout: Duration) -> SendOutcome {
    SendOutcome::NoServer
}

/// Serves requests as the resident Arke: no listener exists here to serve with.
#[cfg(not(target_os = "linux"))] // Ported: `linux/instance.rs`.
pub(crate) fn serve<R: Into<Reply>>(
    listener: Listener,
    _handler: impl Fn(Request) -> R + Send + 'static,
) {
    match listener {}
}

// ─── OS strings as 16-bit units (protocols, the command line): through UTF-8 here, so bytes
// that aren't UTF-8 come back replaced

/// `s` as UTF-16 units.
pub(crate) fn os_str_to_wide(s: &OsStr) -> Vec<u16> {
    s.to_string_lossy().encode_utf16().collect()
}

/// The OS string `units` stand for.
pub(crate) fn os_string_from_wide(units: &[u16]) -> OsString {
    OsString::from(String::from_utf16_lossy(units))
}

/// The command line: the arguments joined by spaces, as the system doesn't keep it whole here.
pub(crate) fn raw_command_line() -> String {
    std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

// ─── Drives coming and going, the jump list, file types

/// Drives and devices coming and going: not watched here, so the channel is closed at once.
#[cfg(not(target_os = "linux"))] // Ported: `linux/sys.rs`.
pub(crate) fn watch_drives() -> flume::Receiver<DriveEvent> {
    flume::unbounded::<DriveEvent>().1
}

/// Replaces the taskbar's jump list: there is none here, nothing to update.
#[expect(clippy::unnecessary_wraps, reason = "the same signature as Windows'")]
pub(crate) fn update_jump_list(_pinned: &[PathBuf], _recent: &[PathBuf]) -> Result<(), ShellError> {
    Ok(())
}

/// The icon the system registered for files of type `ext`: none known here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/icons.rs`.
pub(crate) fn registered_default_icon(_ext: &str) -> Option<String> {
    None
}

/// Whether the system has a thumbnail provider for files of type `ext`: none known here.
#[cfg(not(target_os = "linux"))] // Ported: `linux/icons.rs`.
pub(crate) fn has_thumbnail_handler(_ext: &str) -> bool {
    false
}

/// Whether files dropped on a file of type `ext` run it with them: File Explorer's way with
/// scripts, which no other system has.
pub(crate) const fn runs_with_dropped_files(_ext: &str) -> bool {
    false
}

/// What the system calls files of type `ext`: none known here, Arke's own names stay.
#[cfg(not(target_os = "linux"))] // Ported: `linux/icons.rs`.
pub(crate) fn registered_type_name(_ext: &str) -> Option<String> {
    None
}
