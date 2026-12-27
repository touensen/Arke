// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! System queries the rest of Arke makes, one implementation per operating system with the same
//! signatures (no trait object: tests don't replace these). Grouped as in the port plan. Where
//! Arke isn't ported, the stand-ins of `unported/sys.rs` take these names (on Linux through
//! `linux/sys.rs`, which replaces those it has ported); what only Windows'
//! helper processes use (the menu and thumbnail hosts) has none.

// The current user's SID as text (`None` when it can't be read)
#[cfg(not(windows))]
pub(crate) use super::port::sys::current_user_sid;
#[cfg(windows)]
pub(crate) use arke_indexd::sec::current_user_sid;

/// What tells this computer from the others on its network: its name on Windows, the id made when
/// the system was installed elsewhere. `None` when there is none.
pub(crate) fn computer_id() -> Option<String> {
    let id = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else {
        std::fs::read_to_string("/etc/machine-id").ok()
    };
    id.map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

// The whole-computer search service (arke-indexd, `arke --indexd`; Windows: the USN journal and
// MFT, Linux: fanotify): whether it is installed and its version, its journal of the drives'
// changes and file tables, whose profile folders it lists without contents, and who to install
// it for (Windows: the user's SID, Linux: their uid)
#[cfg(target_os = "linux")]
pub(crate) use super::port::sys::search_service_user;
#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) use super::port::sys::{
    SearchServiceJournal, search_service_installed, search_service_profiles, search_service_user,
    search_service_version,
};
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use arke_indexd::client::{
    ServiceJournal as SearchServiceJournal, installed as search_service_installed,
    installed_version as search_service_version, profiles as search_service_profiles,
};
#[cfg(windows)]
pub(crate) use arke_indexd::sec::current_user_sid as search_service_user;
// Whether the system's configuration (NixOS) decides if the service runs, not Arke's button
#[cfg(target_os = "linux")]
pub(crate) use arke_indexd::client::from_config as search_service_from_config;
/// Whether the system's configuration decides if the search service runs: only on NixOS.
#[cfg(not(target_os = "linux"))]
pub(crate) const fn search_service_from_config() -> bool {
    false
}

// Remote places: where remembered passwords go (Windows: Credential Manager), and phones and
// other portable devices (Windows: WPD, in a process of its own, `phone_host.rs`)
#[cfg(not(windows))]
pub(crate) use super::port::sys::{SystemPortable, SystemSecrets};
#[cfg(windows)]
pub(crate) use crate::phone_host::PhoneHost as SystemPortable;
#[cfg(windows)]
pub(crate) use arke_remote::creds::CredentialManager as SystemSecrets;

// Text: bytes in a code page to and from Unicode (`None`: a character has no place in it), and
// an indirect string such as `@%SystemRoot%\system32\shell32.dll,-21769` resolved (empty when it
// can't be)
#[cfg(windows)]
pub(crate) use super::windows::text::{
    decode as decode_code_page, encode as encode_code_page,
    resolve_indirect as resolve_indirect_string,
};

// The encoding of the system's language, for bytes that say none (`None`: UTF-8, or not known)
#[cfg(not(windows))]
pub(crate) use super::port::sys::ansi_encoding;
#[cfg(windows)]
pub(crate) use super::windows::text::ansi_encoding;

// Locale
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    system_display_locale, text_locale, ui_locale, user_locale_name,
};
#[cfg(windows)]
pub(crate) use super::windows::{system_display_locale, text_locale, ui_locale, user_locale_name};

// System UI preferences
#[cfg(not(windows))]
pub(crate) use super::port::sys::keyboard_cues_always;
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    double_click_time, mouse_hover_time, move_cursor_to, pointer_is_touch_or_pen,
    refresh_ui_settings, set_dark_frame, snap_to_default_button, supports_mica, sync_ui_settings,
    system_accent, wheel_lines_per_notch,
};
#[cfg(windows)]
pub(crate) use super::windows::menu::keyboard_cues_always;
#[cfg(windows)]
pub(crate) use super::windows::{
    double_click_time, mouse_hover_time, move_cursor_to, pointer_is_touch_or_pen,
    refresh_ui_settings, set_dark_frame, snap_to_default_button, supports_mica, sync_ui_settings,
    system_accent, wheel_lines_per_notch,
};

// Arke's own windows
// Requests other programs send to one of Arke's windows (Windows: `WM_COPYDATA`), answered with
// the handler's bytes, and Arke's windows front to back (their HWNDs)
#[cfg(not(windows))]
pub(crate) use super::port::sys::serve_window_requests;
#[cfg(not(windows))]
pub(crate) use super::port::sys::windows_front_to_back;
#[cfg(not(windows))]
pub(crate) use super::port::sys::{bring_to_front, move_window, restore_window, stack_windows};
#[cfg(windows)]
pub(crate) use super::windows::windows_front_to_back;
#[cfg(windows)]
pub(crate) use super::windows::{bring_to_front, move_window, restore_window, stack_windows};
#[cfg(windows)]
pub(crate) use gpui_windows::set_copydata_handler as serve_window_requests;
// Whether each of Arke's windows is on the virtual desktop in use, so a request from outside reuses
// only a window there (#664; where there are no virtual desktops, every window is)
#[cfg(not(windows))]
pub(crate) use super::port::sys::on_current_desktop;
#[cfg(windows)]
pub(crate) use super::windows::virtual_desktop::on_current_desktop;
// What the UI thread is busy with, as the message loop marks it, for the stall log (`ui_stall.rs`;
// `None` while the mark is being changed, or always where no mark is kept)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    note_ui_thread, ui_activity, wait_ui_busy, when_devices_ready,
};
#[cfg(windows)]
pub(crate) use super::windows::{note_ui_thread, ui_activity, wait_ui_busy, when_devices_ready};
// The progress bar on a window's taskbar button, for file operations under way (#895)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::set_taskbar_progress;
#[cfg(windows)]
pub(crate) use super::windows::taskbar_progress::set as set_taskbar_progress;
// Whether the window in front on the desktop is one of Arke's (elsewhere than on Windows, GPUI's
// active window says it)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::owns_foreground;
#[cfg(windows)]
pub(crate) use super::windows::process::owns_foreground;
// Arke's identity on the taskbar: the process takes it before its first window, and each window
// as it opens, so that a pin starts a plain Arke (#589)
#[cfg(not(windows))]
pub(crate) use super::port::sys::{label_app_window, take_taskbar_identity};
#[cfg(windows)]
pub(crate) use super::windows::{label_app_window, take_taskbar_identity};
// Whether Shift is held as Arke starts: Shift+click on its taskbar button starts another copy,
// which is to open a new window, as File Explorer's does (#1833)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::shift_down;
#[cfg(windows)]
pub(crate) use arke_platform::windows::takeover::shift_down;

// Process and system
// Whether the system is shutting down, and whether the network connection is metered
/// The Windows version, for bug reports; Linux gives its os-release instead (report_page.rs).
#[cfg(all(not(windows), not(target_os = "linux")))]
pub(crate) use super::port::sys::windows_version;
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    background_work_ok, clock, elevation_declined, lower_io_priority, open_in_explorer,
    run_elevated,
};
#[cfg(not(windows))]
pub(crate) use super::port::sys::{connection_metered, shutting_down};
#[cfg(windows)]
pub(crate) use super::windows::{
    background_work_ok, clock, elevation_declined, lower_io_priority, open_in_explorer,
    run_elevated, windows_version,
};
#[cfg(windows)]
pub(crate) use super::windows::{connection_metered, shutting_down};

// Drives
#[cfg(not(windows))]
pub(crate) use super::port::sys::{dos_device, fixed_drive_roots, network_drive_roots};
#[cfg(not(windows))]
pub(crate) use super::port::sys::{drive_seek_penalty, drive_seeks, tree_watch_is_free};
// Disks mounted where the sidebar lists no drive (a `/home` on a partition of its own)
#[cfg(target_os = "linux")]
pub(crate) use super::port::sys::unlisted_fixed_roots;
#[cfg(windows)]
pub(crate) use super::windows::disk_seeks::seek_penalty_at as drive_seek_penalty;
#[cfg(windows)]
pub(crate) use super::windows::tree_watch_is_free;
// Where file systems are mounted, the volumes thumbnails go by where there are no drive letters
#[cfg(not(windows))]
pub(crate) use super::port::sys::{mount_point_of, mount_points};
#[cfg(windows)]
pub(crate) use super::windows::disk_seeks::seeks as drive_seeks;
#[cfg(windows)]
pub(crate) use super::windows::{dos_device, fixed_drive_roots, network_drive_roots};
// Whether a path is on the network (a UNC path or a mapped drive), without network access
#[cfg(not(windows))]
pub(crate) use super::port::sys::is_network_path;
#[cfg(windows)]
pub(crate) use super::windows::is_network_path;

// Network: where a mapped drive points, whether a server answers
#[cfg(not(windows))]
pub(crate) use super::port::sys::SystemNetProbe;
#[cfg(windows)]
pub(crate) use super::windows::net::{WinNetProbe as SystemNetProbe, is_windows_share};

// File operations: the settings for the fast paths, and drops that stand for virtual files
#[cfg(not(windows))]
pub(crate) use super::port::sys::is_virtual_drop;
#[cfg(not(windows))]
pub(crate) use super::port::sys::set_fast_copy;
#[cfg(not(windows))]
pub(crate) use super::port::sys::set_fast_recycle;
#[cfg(windows)]
pub(crate) use super::windows::fast_copy::set_enabled as set_fast_copy;
#[cfg(windows)]
pub(crate) use super::windows::fast_recycle::set_enabled as set_fast_recycle;
#[cfg(windows)]
pub(crate) use super::windows::is_virtual_drop;
// Drops for the shell's drop target (a source naming no files, #553): which they are, and handing
// the one being handled on
#[cfg(not(windows))]
pub(crate) use super::port::sys::{drop_for_shell, is_shell_drop};
#[cfg(windows)]
pub(crate) use super::windows::{drop_for_shell, is_shell_drop};
// A program's placeholder folders let go on a folder: copied through the shell's copy engine before
// the drop returns, for the program's copy hook to see where (#699)
#[cfg(not(windows))]
pub(crate) use super::port::sys::copy_placeholders;
#[cfg(windows)]
pub(crate) use super::windows::placeholders::copy_placeholders;
// The menu host's side of a drop for the shell: dropping the marshaled data object on the folder
#[cfg(windows)]
pub(crate) use super::windows::shell_drop::drop_on_folder as drop_marshaled_on_folder;
// The menu host's side of a paste the copy engine couldn't make (#678): the clipboard dropped on
// the folder, for a virtual machine's tools to bring the files over
#[cfg(windows)]
pub(crate) use super::windows::shell_drop::bring_over_clipboard;
// The menu host's side of ejecting an optical drive and of unlocking a BitLocker drive: the
// shell's `eject` or `unlock-bde` verb on the drive
#[cfg(windows)]
pub(crate) use super::windows::eject::run_shell_verb;
// The menu host's side of a double-click on a disc drive: its default command, unless that opens
// it (#2316)
#[cfg(windows)]
pub(crate) use super::windows::eject::run_drive_default;
// The virtual files of the drop being handled (`None`: nothing to read), and setting a thread up
// to read and write them, or the clipboard's
#[cfg(not(windows))]
pub(crate) use super::port::sys::take_virtual_drop;
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    ask_for_clipboard_files, bring_over_files, cancel_source_calls, clipboard_thread, drop_thread,
    paste_clipboard_object,
};
#[cfg(windows)]
pub(crate) use super::windows::take_virtual_drop;
#[cfg(windows)]
pub(crate) use super::windows::{
    ask_for_clipboard_files, bring_over_files, cancel_source_calls, clipboard_thread, drop_thread,
    paste_clipboard_object,
};
// Drags from other programs: what a drop where the cursor is would do, shown on the cursor (while
// a drag move is handled), and whether the drag's source allows an effect (true with no such drag)
#[cfg(not(windows))]
pub(crate) use super::port::sys::{drop_allows, show_drop_effect};
#[cfg(windows)]
pub(crate) use super::windows::{drop_allows, show_drop_effect};
// Drags from other programs: whether a drop where the cursor is can start before the files are
// there (while a drag move is handled), and asking for them in the background as it is dropped
// (`None`: they are there, or this drop can't wait)
#[cfg(not(windows))]
pub(crate) use super::port::sys::{files_after_drop, let_drop_wait};
#[cfg(windows)]
pub(crate) use super::windows::late_drop::{files_after_drop, let_drop_wait};
// Drags from other programs: whether the one under way is made with the right button, whose drop
// asks what to do (false with no such drag)
#[cfg(not(windows))]
pub(crate) use super::port::sys::dropped_with_right_button;
#[cfg(windows)]
pub(crate) use super::windows::dropped_with_right_button;
#[cfg(all(windows, test))]
pub(crate) use super::windows::set_right_button_drop;
// Tests: what the drag from another program allows (copy, move, link)
#[cfg(all(windows, test))]
pub(crate) use super::windows::set_drop_allowed;
// Tests: the copies of a program's placeholder folders through the shell, recorded instead of made
#[cfg(all(windows, test))]
pub(crate) use super::windows::placeholders::{record_placeholder_copies, take_placeholder_copies};
// Tests: what the cursor of a drag from another program last showed
#[cfg(all(windows, test))]
pub(crate) use super::windows::take_shown_drop_effect;
// Runs `f` on a thread of its own set up as the system's file operations need (Windows: a
// single-threaded apartment for the copy engine, #461), and waits for it
#[cfg(not(windows))]
pub(crate) use super::port::sys::run_on_file_op_thread;
#[cfg(windows)]
pub(crate) use super::windows::fileops::run_on_sta as run_on_file_op_thread;

// Whether a program has a file open (opening it without sharing fails)
#[cfg(not(windows))]
pub(crate) use super::port::sys::file_in_use;
#[cfg(windows)]
pub(crate) use super::windows::file_in_use;
// Tests: sets all of a file's times, the creation time included
#[cfg(all(windows, test))]
pub(crate) use super::windows::set_file_times;
// (Linux: its access and change times; there is no creation time to set)
#[cfg(all(target_os = "linux", test))]
pub(crate) use super::port::sys::set_file_times;

// The HTTP transport for WebDAV (`None`: there is none here; why is logged)
#[cfg(not(windows))]
pub(crate) use super::port::sys::webdav_transport;
#[cfg(windows)]
pub(crate) use super::windows::webdav_transport;

// Cloud files: whether the system's cloud file API is there
#[cfg(not(windows))]
pub(crate) use super::port::sys::cloud_files_available;
#[cfg(windows)]
pub(crate) use super::windows::cloud::available as cloud_files_available;

// The room left on the drive holding a folder (extracting stops before it fills a drive)
#[cfg(not(windows))]
pub(crate) use super::port::sys::free_space;
#[cfg(windows)]
pub(crate) use super::windows::free_space;

// What a problem report says about the system, read only while it is prepared: the drive
// letters (kind, file system, Dev Drive, locked, space, a network drive's provider), and the
// antivirus products and file system filter drivers in the antivirus range
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{report_drives, report_security};
#[cfg(windows)]
pub(crate) use arke_platform::windows::diagnostics::{
    drives as report_drives, security as report_security,
};
// More of what a problem report says about the PC: the full Windows version, the libraries in
// Arke's process that Microsoft didn't publish, and the monitors' and Arke's window's scaling
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{report_display, report_edition, report_modules};
#[cfg(windows)]
pub(crate) use arke_platform::windows::system_report::{
    display as report_display, edition as report_edition, foreign_modules as report_modules,
};
// What a drive letter is (`GetDriveTypeW`'s number), for the log's account of a failed operation
#[cfg(not(windows))]
pub(crate) use super::unported::sys::drive_type;
#[cfg(windows)]
pub(crate) use arke_platform::windows::diagnostics::drive_type_of as drive_type;

// Tests: a temp folder whose path is longer than `MAX_PATH`, and the profile folder's label.
#[cfg(all(windows, test))]
pub(crate) use super::windows::{long_tempdir, profile_label};

// Arke's process: what the system needs as it starts, once it waits in the background with no
// window, and before it ends
#[cfg(not(windows))]
pub(crate) use super::port::sys::{before_background, before_quit};
#[cfg(windows)]
pub(crate) use super::windows::{before_background, before_quit};
// Whether this Windows can't open Arke's windows (Windows only: elsewhere the package says what
// it needs)
#[cfg(windows)]
pub(crate) use super::windows::too_old_for_windows;
// The GPU devices while no window is needed: let go once the last window is torn down, and made
// again as soon as a window is asked for (any thread)
#[cfg(not(windows))]
pub(crate) use super::port::sys::{on_user_presence, prepare_gpu, release_gpu};
#[cfg(windows)]
pub(crate) use super::windows::{on_user_presence, prepare_gpu, release_gpu};
// A minimized window's swap chain, given back when the system is short of memory and made again
// when the window is restored (UI thread; whether it was given back now)
#[cfg(not(windows))]
pub(crate) use super::port::sys::{is_minimized, release_minimized_surface};
#[cfg(windows)]
pub(crate) use super::windows::{is_minimized, release_minimized_surface};
// The platform's one-shot helper commands of arke.exe (`None`: not one of them)
#[cfg(not(windows))]
pub(crate) use super::port::sys::run_helper;
// Off Windows, the helper that runs an operation as administrator, started by the system's
// permission prompt (`pkexec`), and the only thing Arke's program does when started so (`None`:
// it wasn't)
#[cfg(not(windows))]
pub(crate) use super::port::sys::admin_helper;
#[cfg(not(windows))]
pub(crate) use super::port::sys::warm_up_recycle_bin;
#[cfg(windows)]
pub(crate) use super::windows::fast_recycle::warm_up as warm_up_recycle_bin;
#[cfg(windows)]
pub(crate) use super::windows::run_helper;

// Arke's process: how it was started. A copy started with rights or restrictions the desktop's
// programs don't have (Windows: as administrator alone, or with the RedirectionGuard an installer
// passed on) starts again through the desktop shell; `RELAUNCHED_ARG` marks that copy.
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    ElevationPlan, desktop_user_light_theme, elevation_plan, start_unelevated,
};
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    FROM_SETUP_ARG, RELAUNCHED_ARG, remembered_redirection_policy, restart_outside_setup,
    restart_unguarded,
};
#[cfg(windows)]
pub(crate) use super::windows::elevation::{
    Plan as ElevationPlan, desktop_user_light_theme, plan as elevation_plan, start_unelevated,
};
#[cfg(windows)]
pub(crate) use super::windows::redirection_guard::{
    FROM_SETUP_ARG, RELAUNCHED_ARG, remembered_policy as remembered_redirection_policy,
    restart_outside_setup, restart_unguarded,
};

// Arke's processes: priority and memory while waiting in the background, and starting helpers
/// The program that replaced the running one on disk while it ran (a package manager's upgrade):
/// Linux only. Windows' installer closes Arke before it replaces the file.
#[cfg(not(windows))]
pub(crate) use super::port::sys::replaced_program;
#[cfg(windows)]
pub(crate) const fn replaced_program() -> Option<std::path::PathBuf> {
    None
}
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    Crash, attach_parent_console, end_with_arke, memory_use, on_crash, process_running,
    resource_counts, set_background_priority, set_thread_background_priority, wait_for_process,
    without_any_console, without_console,
};
#[cfg(windows)]
pub(crate) use super::windows::process::{
    Crash, allow_foreground, attach_parent_console, cap_working_set, end_with_arke, gpu_memory,
    has_visible_window, keep_stdio_private, lift_working_set_cap, memory_use, on_crash,
    private_working_set, process_running, resource_counts, set_background_priority,
    set_memory_priority_low, set_thread_background_priority, start_background_helper,
    trim_working_set, wait_for_process, without_any_console, without_console,
};
/// The private working set and the video memory this process uses, for the problem report's
/// memory line: not read where the system has no such counters.
#[cfg(not(windows))]
pub(crate) const fn private_working_set() -> Option<u64> {
    None
}
/// See [`private_working_set`].
#[cfg(not(windows))]
pub(crate) const fn gpu_memory() -> Option<(u64, u64)> {
    None
}
#[cfg(all(windows, test))]
pub(crate) use super::windows::process::{in_helper_job, process_alive};

// Thumbnails made in this process (`thumb_host.rs` runs these in its helper process): a video's,
// as the system's file manager shows it, and a PDF page. Test builds fake what the host makes.
#[cfg(all(windows, not(test)))]
pub(crate) use super::windows::icons::video_thumbnail_why as make_video_thumbnail;
// An online-only cloud file's, without downloading it (#1317).
#[cfg(all(windows, not(test)))]
pub(crate) use super::windows::icons::cloud_thumbnail as make_cloud_thumbnail;
#[cfg(all(windows, not(test)))]
pub(crate) use super::windows::pdf::render_page as render_pdf_page;
// A video's or audio file's details (frame size, length, bitrate) from the system's property
// handlers, which `thumb_host.rs` also keeps out of Arke's process.
#[cfg(all(windows, not(test)))]
pub(crate) use arke_platform::windows::media_info::media_details as read_media_details;

// Video in Quick Look (#37): closing a closed video's handles (Linux: its ring's descriptor), and
// on Windows the player `video_host.rs` runs in its helper process with the 1 ms timer it plays
// by (test builds play with a fake player; Linux plays in a program of its own)
#[cfg(not(windows))]
pub(crate) use super::port::sys::{close_shared_handle, precise_video_timer};
#[cfg(all(windows, not(test)))]
pub(crate) use arke_platform::windows::video::Player as VideoPlayer;
#[cfg(all(windows, not(test)))]
pub(crate) use arke_platform::windows::video::{
    OpenRequest as VideoOpenRequest, PlayerEvent as VideoEvent,
};
#[cfg(windows)]
pub(crate) use arke_platform::windows::video::{
    close_shared_handle, precise_timer as precise_video_timer,
};

// Arke's own pipe: the resident process listens on it, later launches send it what to open
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    Listener, ask, listen, process_exe, quit_resident_of, resident_exists, send, serve,
};
#[cfg(windows)]
pub(crate) use super::windows::pipe::{
    Listener, ask, listen, process_exe, quit_resident_of, resident_exists, send, serve,
};
// The activation token a request to the resident Arke came with, given to GPUI before it is
// handled so the window it opens may take the focus (Wayland; Windows passes foreground rights
// from the sender instead)
#[cfg(target_os = "linux")]
pub(crate) use super::port::sys::apply_activation_token;

// OS strings as the system's 16-bit units, exactly (protocols, the command line), and the
// command line as the system passed it
#[cfg(not(windows))]
pub(crate) use super::port::sys::{os_str_to_wide, os_string_from_wide, raw_command_line};
#[cfg(windows)]
pub(crate) use super::windows::{os_str_to_wide, os_string_from_wide, raw_command_line};

// Drives and devices coming and going
#[cfg(not(windows))]
pub(crate) use super::port::sys::watch_drives;
#[cfg(windows)]
pub(crate) use super::windows::devnotify::start as watch_drives;

// The taskbar's list of pinned and recent folders
#[cfg(not(windows))]
pub(crate) use super::port::sys::update_jump_list;
#[cfg(windows)]
pub(crate) use super::windows::update_jump_list;

// What the system calls a file type, and the icon it registered for it
#[cfg(not(windows))]
pub(crate) use super::port::sys::{
    has_thumbnail_handler, registered_default_icon, registered_type_name, runs_with_dropped_files,
};
#[cfg(windows)]
pub(crate) use super::windows::dragimage::{
    has_thumbnail_handler, registered_default_icon, registered_type_name, runs_with_dropped_files,
};
