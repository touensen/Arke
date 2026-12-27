// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Linux's answers to the system queries (`platform/sys.rs`). Those defined or imported here are
//! ported; the glob takes `unported/sys.rs`'s stand-ins for the rest, which the names here shadow.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) use super::super::unported::sys::*;
use crate::shell::WindowRef;
pub(crate) use arke_platform::linux::gvfs_devices::Gvfs as SystemPortable;
pub(crate) use arke_platform::linux::locale::{system_display_locale, ui_locale, user_locale_name};
/// Remembered passwords: the desktop's keyring (Secret Service).
pub(crate) use arke_platform::linux::secrets::SecretService as SystemSecrets;
pub(crate) use arke_platform::linux::system::locale_encoding as ansi_encoding;
/// Closes the descriptor of a ring of frames a video host handed over (`video_host.rs`).
pub(crate) use arke_video::ring::close as close_shared_handle;

/// Linux's one-shot helpers: `arke --desktop-entry` ([`super::shell::DESKTOP_ENTRY_ARG`]) and
/// `arke --polkit-policy` ([`super::admin::POLICY_ARG`]).
pub(crate) fn run_helper(args: &[String]) -> Option<std::process::ExitCode> {
    match args.get(1).map(String::as_str) {
        Some(super::shell::DESKTOP_ENTRY_ARG) => Some(super::shell::print_desktop_entry()),
        Some(super::admin::POLICY_ARG) => Some(super::admin::print_policy()),
        _ => None,
    }
}

/// Hands `target`, a place Arke doesn't show (`smb://`, `network:///`), to the desktop's other file
/// manager, as Windows hands such places to File Explorer (`lib.rs`, `hand_to_explorer`).
pub(crate) fn open_in_explorer(target: &str) -> bool {
    super::shell::open_in_other_file_manager(target)
}

/// Who the search service is installed for: this user's uid, which the service then answers.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the same signature as Windows', whose SID can be unreadable"
)]
pub(crate) fn search_service_user() -> Option<String> {
    Some(arke_platform::linux::admin::current_uid().to_string())
}

/// Runs Arke's program with `args` as root, asking through `pkexec`, and waits for it: its exit
/// code. A "no" or a closed prompt is `PermissionDenied`. `exe` must be Arke's own program: only
/// it is run, and only if it is safe to (`admin.rs`).
pub(crate) fn run_elevated(exe: &std::path::Path, args: &str) -> std::io::Result<u32> {
    super::admin::run_program(exe, args)
}

/// `arke --admin-helper`, started by `pkexec` to run an operation as administrator
/// (`admin.rs`); started by `pkexec` for anything else, Arke's program refuses to run.
pub(crate) fn admin_helper(args: &[String]) -> Option<std::process::ExitCode> {
    super::admin::helper(args)
}

/// Tests: sets a file's or folder's access and change times to `when` (Linux keeps no creation
/// time one can set).
#[cfg(test)]
pub(crate) fn set_file_times(path: &std::path::Path, when: SystemTime) -> std::io::Result<()> {
    let times = std::fs::FileTimes::new()
        .set_accessed(when)
        .set_modified(when);
    std::fs::File::open(path)?.set_times(times)
}

/// The current time and the local time zone's offset, for date filters in global search.
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let utc_offset = arke_platform::linux::time::local_time(now).map_or(0, |t| t.utc_offset);
    arke_core::index_query::Clock {
        now,
        utc_offset: i64::from(utc_offset),
    }
}

// ─── Arke's windows under X11 (`arke_platform::linux::x11_windows`). Under Wayland the protocol
// gives a client no way to place a window, restore it for itself or see the others', and
// `shell::window_ref` finds no handle there, so nothing asks for these: the stand-ins of
// `unported/sys.rs` (`bring_to_front` too: GPUI raises its windows itself) stay.

/// Arke's windows front to back, as the window manager stacks them (`WindowRef`s of X11 windows).
pub(crate) fn windows_front_to_back() -> Vec<isize> {
    arke_platform::linux::x11_windows::front_to_back()
        .into_iter()
        .filter_map(|window| isize::try_from(window).ok())
        .collect()
}

/// Moves `window` so its content is at `bounds`, logical pixels of the display `screen` (GPUI's
/// X11 display is the whole X screen, which `screen_size` gives in X pixels).
pub(crate) fn move_window(
    window: WindowRef,
    _monitor: u64,
    screen: gpui::Bounds<gpui::Pixels>,
    bounds: gpui::Bounds<gpui::Pixels>,
) {
    let Some((device_width, _)) = arke_platform::linux::x11_windows::screen_size() else {
        return;
    };
    let Ok(device_width) = i32::try_from(device_width) else {
        return;
    };
    let Some(scale) =
        crate::window_place::monitor_scale(device_width, f32::from(screen.size.width))
    else {
        return;
    };
    let [x, y, width, height] = crate::window_place::device_rect(bounds, scale, (0, 0));
    if let Ok(id) = u32::try_from(window.raw()) {
        arke_platform::linux::x11_windows::move_resize(
            id,
            x,
            y,
            u32::try_from(width).unwrap_or(1),
            u32::try_from(height).unwrap_or(1),
        );
    }
}

/// Restores `window` from maximized (GPUI only exposes maximize).
pub(crate) fn restore_window(window: WindowRef) {
    if let Ok(id) = u32::try_from(window.raw()) {
        arke_platform::linux::x11_windows::unmaximize(id);
    }
}

/// Re-reads the desktop's settings Arke follows: its UI and monospace fonts, through the desktop
/// portal (`arke_platform::linux::desktop`). On a thread of its own, as the portal may be slow to
/// start or missing; a change shows when each window next syncs its look (on activation). The
/// first read starts with fontconfig's own fonts, ready before the first window draws, so it never
/// asks for Windows' fonts.
pub(crate) fn refresh_ui_settings() {
    /// A read is under way: a second would only answer the same.
    static READING: AtomicBool = AtomicBool::new(false);
    /// The fonts were read once.
    static READ: AtomicBool = AtomicBool::new(false);
    if READING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("desktop-settings".into())
        .spawn(|| {
            if !READ.swap(true, Ordering::AcqRel) {
                let fonts = arke_platform::linux::desktop::fontconfig_fonts();
                crate::theme::set_system_fonts(fonts.ui.as_deref(), fonts.mono.as_deref());
            }
            let fonts = arke_platform::linux::desktop::fonts();
            if crate::theme::set_system_fonts(fonts.ui.as_deref(), fonts.mono.as_deref()) {
                log::info!("desktop fonts: {:?}, {:?}", fonts.ui, fonts.mono);
            }
            READING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        READING.store(false, Ordering::Release);
    }
}

/// [`refresh_ui_settings`], and the animation setting applied to GPUI, as on Windows. Called
/// first as the app starts, so it also starts the clipboard's bridge to the UI thread (once).
pub(crate) fn sync_ui_settings(cx: &mut gpui::App) {
    refresh_ui_settings();
    cx.set_reduce_motion(!crate::motion::enabled());
    super::clipboard::serve(cx);
}

// ─── Drives: the mount table and sysfs (`arke_platform::linux::{disks, mount_watch}`)

/// Whether the disk under `root` spins (two reads at once slow each other down): by sysfs for a
/// disk of this machine, and always for a network mount, whose every read waits on a round trip
/// as a seek does. False when sysfs can't tell.
pub(crate) fn drive_seeks(root: &std::path::Path) -> bool {
    drive_seek_penalty(root) == Some(true)
}

/// [`drive_seeks`], with `None` when sysfs can't tell.
pub(crate) fn drive_seek_penalty(root: &std::path::Path) -> Option<bool> {
    arke_platform::linux::disks::seeks(root)
}

/// Whether watching a whole tree for changes costs nothing until something changes. Not here:
/// inotify watches one folder at a time, so a tree watch first goes through every folder below
/// (`arke_core::tree_watch`), a walk of its own.
pub(crate) const fn tree_watch_is_free() -> bool {
    false
}

/// The mount points of the fixed disks the user browses.
pub(crate) fn fixed_drive_roots() -> Vec<std::path::PathBuf> {
    arke_platform::linux::disks::fixed_roots(&arke_platform::paths::home())
}

/// The mount points of fixed disks the sidebar doesn't list, next to the `indexed` drives: part of
/// this computer, so of "This PC" search.
pub(crate) fn unlisted_fixed_roots(indexed: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    arke_platform::linux::disks::unlisted_fixed_roots(indexed, &arke_platform::paths::home())
}

/// The mount points of the network shares (NFS, SMB, sshfs, WebDAV...) the user browses.
pub(crate) fn network_drive_roots() -> Vec<std::path::PathBuf> {
    let mut roots = arke_platform::linux::disks::network_roots(&arke_platform::paths::home());
    // Shares gvfs mounted (Arke's own "Connect to a shared folder", or the desktop's): each is a
    // folder of gvfs's one mount, which the mount table can't tell apart (#2214).
    let gvfs = arke_platform::linux::gvfs_devices::gvfs_root();
    for share in arke_platform::linux::smb::shares(&gvfs) {
        if !roots.contains(&share.folder) {
            roots.push(share.folder);
        }
    }
    roots
}

/// Whether `path` is on a network mount, from the mount table alone.
pub(crate) fn is_network_path(path: &std::path::Path) -> bool {
    arke_platform::linux::disks::is_network_path(path)
}

/// Bytes this user may still write on the file system holding the existing folder `dir` (what
/// `df` shows as available: root's reserve left out), so an extraction stops before the disk
/// fills. Can block on a network mount: not for the UI thread.
pub(crate) fn free_space(dir: &std::path::Path) -> Option<u64> {
    arke_platform::linux::mounts::space(dir).map(|(free, _total)| free)
}

/// Mounts coming and going, from the kernel's note that the mount table changed.
pub(crate) fn watch_drives() -> flume::Receiver<crate::platform::DriveEvent> {
    arke_platform::linux::mount_watch::watch_drives()
}

/// The HTTP transport for WebDAV: ureq with the distribution's certificates and the
/// environment's proxy (`arke_platform::linux::dav`).
pub(crate) fn webdav_transport() -> Option<std::sync::Arc<dyn arke_remote::dav::Transport>> {
    arke_platform::linux::dav::webdav_transport()
}

// ─── Priorities, memory, power and the desktop's input settings (`arke_platform::linux::system`)

/// Lowers this thread's I/O and CPU priority: idle I/O class, nicer.
pub(crate) fn lower_io_priority() {
    arke_platform::linux::system::lower_io_priority();
}

/// Lowers or restores the whole process's priority in the background.
pub(crate) fn set_background_priority(background: bool) {
    arke_platform::linux::system::set_process_background(background);
}

/// This thread at background priority: idle I/O class and the nicest CPU value.
pub(crate) fn set_thread_background_priority() -> std::io::Result<()> {
    arke_platform::linux::system::set_thread_background_priority()
}

/// The program that replaced the running one on disk while it ran (a package manager upgraded
/// Arke and the resident process kept the old file open, #1920): the kernel names the old file
/// `<path> (deleted)` once it was unlinked or renamed over, so the new one is at `<path>`. `None`
/// while the file is the one running.
pub(crate) fn replaced_program() -> Option<std::path::PathBuf> {
    let running = std::fs::read_link("/proc/self/exe").ok()?;
    let path = std::path::PathBuf::from(running.to_str()?.strip_suffix(" (deleted)")?);
    path.is_file().then_some(path)
}

/// Whether background work may run now: memory isn't short, the system isn't saving energy.
pub(crate) fn background_work_ok() -> bool {
    arke_platform::linux::system::background_work_ok()
}

/// This process's memory use, as `/proc/self/status` tells it.
pub(crate) fn memory_use() -> Option<(u64, u64, u64, u64)> {
    arke_platform::linux::system::memory_use()
}

/// The descriptors and threads this process holds, from `/proc/self`.
pub(crate) fn resource_counts() -> crate::platform::types::ResourceCounts {
    arke_platform::linux::system::resource_counts()
}

/// Whether NetworkManager says the connection is metered.
pub(crate) fn connection_metered() -> bool {
    arke_platform::linux::system::connection_metered()
}

/// Whether logind has announced a shutdown or restart.
pub(crate) fn shutting_down() -> bool {
    arke_platform::linux::system::shutting_down()
}

/// Calls `handler` when a fatal signal is about to end the process, with the signal, the address
/// and the module (Linux reports no stack or touched address).
pub(crate) fn on_crash(handler: fn(&Crash<'_>)) {
    static HANDLER: std::sync::OnceLock<fn(&Crash<'_>)> = std::sync::OnceLock::new();
    fn report(code: u32, address: usize, module: &str) {
        if let Some(handler) = HANDLER.get() {
            handler(&Crash::new(code, address, module.to_owned()));
        }
    }
    let _ = HANDLER.set(handler);
    arke_platform::linux::system::on_crash(report);
}

/// The desktop's double-click time.
pub(crate) fn double_click_time() -> std::time::Duration {
    arke_platform::linux::system::double_click_time()
}

/// How long the pointer rests before it counts as hovering.
pub(crate) fn mouse_hover_time() -> std::time::Duration {
    arke_platform::linux::system::mouse_hover_time()
}

/// The desktop's accent color as 0xRRGGBB.
pub(crate) fn system_accent() -> Option<u32> {
    arke_platform::linux::system::system_accent()
}

// Arke's own socket: the resident process serves it, later launches send it what to open
// (`linux/instance.rs`); and the processes it deals with
pub(crate) use super::instance::{
    Listener, apply_activation_token, ask, listen, quit_resident_of, resident_exists, send, serve,
};
pub(crate) use arke_platform::linux::instance::{process_exe, process_running, wait_for_process};

// What the desktop calls a file type, its icon, and whether a thumbnailer makes its pictures.
pub(crate) use super::icons::{
    has_thumbnail_handler, registered_default_icon, registered_type_name,
};

/// Runs `f` for a file operation: Arke's own (`file_ops.rs`) need no thread set up for them, so
/// it runs on this one.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the signature Windows' has, whose thread can fail to start"
)]
pub(crate) fn run_on_file_op_thread<T: Send>(f: impl FnOnce() -> T + Send) -> std::io::Result<T> {
    Ok(f())
}

/// Whether a program has `path` open. Linux locks are advisory, so the file could still be
/// changed; this tells that someone may still be working on it. Reads `/proc`: background thread.
pub(crate) fn file_in_use(path: &std::path::Path) -> bool {
    arke_platform::linux::open_files::is_open(path)
}

/// Where the file systems are mounted now, from the mount table: the volumes thumbnails go by
/// (`media::mount_root`). Reads `/proc`: background thread.
pub(crate) fn mount_points() -> Vec<std::path::PathBuf> {
    arke_platform::linux::mounts::mounts()
        .into_iter()
        .map(|mount| mount.point)
        .collect()
}

/// The mount point `path` is on, the part a drive letter is on Windows: what a drag compares to
/// tell a move from a copy (`explorer::dnd::volume`). `path` isn't resolved, so a link to another
/// disk counts as on the link's. The mount table is read again at most every two seconds; the
/// read is of the kernel's memory, never of a disk or a server, so the UI thread may ask.
pub(crate) fn mount_point_of(path: &std::path::Path) -> Option<std::path::PathBuf> {
    /// The mount points and when they were read.
    static POINTS: parking_lot::Mutex<
        Option<(std::time::Instant, std::sync::Arc<[std::path::PathBuf]>)>,
    > = parking_lot::Mutex::new(None);
    let points = {
        let mut points = POINTS.lock();
        match &*points {
            Some((read, known)) if read.elapsed() < std::time::Duration::from_secs(2) => {
                std::sync::Arc::clone(known)
            }
            _ => {
                let known: std::sync::Arc<[std::path::PathBuf]> = mount_points().into();
                *points = Some((std::time::Instant::now(), std::sync::Arc::clone(&known)));
                known
            }
        }
    };
    crate::media::mount_root(&points, path)
}

#[cfg(test)]
mod tests {
    /// The room left is the file system's, for a folder on it; none for a folder that isn't there.
    #[test]
    fn free_space_is_the_file_systems() {
        let dir = tempfile::tempdir().unwrap();
        let free = super::free_space(dir.path()).expect("the temp folder's file system answers");
        assert!(free > 0);
        assert_eq!(super::free_space(&dir.path().join("missing")), None);
    }
}
