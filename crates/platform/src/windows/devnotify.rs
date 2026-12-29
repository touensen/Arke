// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Lets drives be ejected, locked or dismounted from outside Arke (the taskbar's "Safely Remove
//! Hardware", another app, VeraCrypt, chkdsk) while Arke has folders on them open.
//!
//! Arke's directory watchers keep a handle on their folder, and Windows refuses to remove or lock
//! a volume with open handles. A hidden window on its own thread holds a query-only handle to the
//! root of every local drive and registers it for device notifications. Before a removal
//! (`DBT_DEVICEQUERYREMOVE`) or a lock (`GUID_IO_VOLUME_LOCK`) goes ahead, Windows asks that
//! window first: it closes its own handle and every watcher on the drive
//! (`arke_core::watches::release_volume`, which waits until the handles are gone) before
//! answering, and tells the UI to move tabs on that drive to the home folder like Arke's own
//! eject does. If the removal or lock is cancelled, everything is reopened and rescanned. Some
//! drives send none of this, or only that they are dismounted: the app looks for those itself
//! (`crates/app/src/drive_check.rs`, #1782).
//!
//! The same window is registered for the shell's folder rename notices (`SHCNE_RENAMEFOLDER`), so
//! a tab can follow its folder, or one above it, to the new name (#690), and for those of deleted
//! folders (`SHCNE_RMDIR`), so a tab in one leaves it (#2605). Nothing is delivered for ordinary
//! file changes, and nothing is polled.
//!
//! The shell's media notice (`SHCNE_MEDIAINSERTED`) comes the same way: a BitLocker stick that is
//! plugged in arrives locked, and unlocking it (by itself, with auto-unlock on) sends no device
//! message at all, only this one (#1450).
//!
//! So do the notices that icons or file types changed (`SHCNE_ASSOCCHANGED`, `SHCNE_UPDATEIMAGE`):
//! a program that gives a folder an icon sends one, and nothing else need tell (#2364).
//!
//! Network drives come and go with the broadcast about their letter, like any other, and the shell
//! tells of them as well (`SHCNE_DRIVEADD`, `SHCNE_DRIVEREMOVED`). Neither says that Windows forgot
//! a drive that wasn't connected, or remembers one from now on, so the registry key it keeps them
//! in is watched too (#1972); and Arke itself tells when it reconnected one ([`tell_changed`]).
//!
//! The same window hears when a phone or other portable device is plugged in or pulled out
//! (`GUID_DEVINTERFACE_WPD`), so This PC lists it (#292).
//!
//! And it hears the broadcast that the system's or the user's environment variables changed
//! (`WM_SETTINGCHANGE`, "Environment"), which `env_sync.rs` answers on a thread of its own, so
//! what Arke starts gets the new values (#1568).

use crate::DriveEvent;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use arke_core::wide;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDriveTypeW, GetLogicalDrives, OPEN_EXISTING,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    SHCNE_ASSOCCHANGED, SHCNE_DRIVEADD, SHCNE_DRIVEREMOVED, SHCNE_MEDIAINSERTED,
    SHCNE_RENAMEFOLDER, SHCNE_RMDIR, SHCNE_UPDATEIMAGE, SHCNRF_NewDelivery, SHCNRF_ShellLevel,
    SHChangeNotification_Lock, SHChangeNotification_Unlock, SHChangeNotifyEntry,
    SHChangeNotifyRegister, SHGetPathFromIDListW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DBT_CUSTOMEVENT, DBT_DEVICEARRIVAL, DBT_DEVICEQUERYREMOVE,
    DBT_DEVICEQUERYREMOVEFAILED, DBT_DEVICEREMOVECOMPLETE, DBT_DEVICEREMOVEPENDING,
    DBT_DEVTYP_DEVICEINTERFACE, DBT_DEVTYP_HANDLE, DBT_DEVTYP_VOLUME,
    DEV_BROADCAST_DEVICEINTERFACE_W, DEV_BROADCAST_HANDLE, DEV_BROADCAST_HDR, DEV_BROADCAST_VOLUME,
    DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DispatchMessageW, GUID_IO_VOLUME_DISMOUNT,
    GUID_IO_VOLUME_DISMOUNT_FAILED, GUID_IO_VOLUME_LOCK, GUID_IO_VOLUME_LOCK_FAILED,
    GUID_IO_VOLUME_MOUNT, GUID_IO_VOLUME_UNLOCK, GetMessageW, HDEVNOTIFY, MSG, RegisterClassW,
    RegisterDeviceNotificationW, WM_APP, WM_DEVICECHANGE, WM_SETTINGCHANGE, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{Owned, PCWSTR, w};

/// The shell's notices asked for (folders renamed, media inserted), delivered to the hidden window.
const WM_SHELL_NOTICE: u32 = WM_APP + 1;

/// A drive that takes longer than this to be looked at and opened is logged.
const SLOW_OPEN: Duration = Duration::from_millis(500);

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;

/// `GUID_DEVINTERFACE_WPD`: portable devices (phones, cameras) over Windows Portable Devices.
const WPD_INTERFACE: windows::core::GUID =
    windows::core::GUID::from_u128(0x6ac2_7878_a6fa_4155_ba85_f98f_491d_4f33);

/// A device message about one volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DevEvent {
    /// Asked whether it may be removed (`DBT_DEVICEQUERYREMOVE`).
    QueryRemove,
    /// A removal asked for was refused.
    QueryRemoveFailed,
    /// Removal pending or complete: the device is gone.
    Removed,
    /// Locked for exclusive use (`GUID_IO_VOLUME_LOCK`).
    Lock,
    /// A lock asked for failed.
    LockFailed,
    /// The lock was released.
    Unlock,
    /// Being dismounted (`GUID_IO_VOLUME_DISMOUNT`).
    Dismount,
    /// A dismount asked for failed.
    DismountFailed,
    /// Mounted.
    Mount,
}

/// Where a watched volume stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VolState {
    /// Handles open, watching.
    Open,
    /// Someone is locking it (chkdsk, format, VeraCrypt): handles closed until unlocked.
    Locked,
    /// Windows asked to remove it: handles closed until it is gone or the removal fails.
    Removing,
    /// Dismounted: handles closed; reopening now would mount it again, so wait for a mount.
    Dismounted,
    /// The device is gone.
    Gone,
}

/// What to do for an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Close the notification handle and every watcher on the volume.
    Release,
    /// Move tabs on the volume to the home folder.
    LeaveTabs,
    /// Reopen the notification handle and the watchers.
    Rearm,
    /// Unregister and forget the volume.
    Forget,
}

/// The state machine behind the window procedure, kept pure so it can be tested.
pub(crate) const fn next(state: VolState, event: DevEvent) -> (VolState, &'static [Step]) {
    use DevEvent as E;
    use Step::{Forget, LeaveTabs, Rearm, Release};
    use VolState as S;
    match (state, event) {
        (S::Gone, _) => (S::Gone, &[]),
        (_, E::Removed) => (S::Gone, &[Forget]),
        (S::Open, E::QueryRemove) => (S::Removing, &[Release, LeaveTabs]),
        (S::Locked | S::Dismounted, E::QueryRemove) => (S::Removing, &[LeaveTabs]),
        (S::Open, E::Lock) => (S::Locked, &[Release]),
        (S::Open, E::Dismount) => (S::Dismounted, &[Release, LeaveTabs]),
        (S::Locked, E::Dismount) => (S::Dismounted, &[LeaveTabs]),
        (S::Locked, E::LockFailed | E::Unlock)
        | (S::Removing, E::QueryRemoveFailed)
        | (S::Dismounted, E::Mount | E::DismountFailed) => (S::Open, &[Rearm]),
        (state, _) => (state, &[]),
    }
}

/// Drive letters in a `GetLogicalDrives` / `dbcv_unitmask` bit mask.
pub(crate) fn letters(mask: u32) -> impl Iterator<Item = char> {
    (0u8..26)
        .filter(move |bit| mask & (1 << bit) != 0)
        .map(|bit| char::from(b'A' + bit))
}

/// Maps a custom volume event to a [`DevEvent`].
fn custom_event(guid: windows::core::GUID) -> Option<DevEvent> {
    Some(match guid {
        g if g == GUID_IO_VOLUME_LOCK => DevEvent::Lock,
        g if g == GUID_IO_VOLUME_LOCK_FAILED => DevEvent::LockFailed,
        g if g == GUID_IO_VOLUME_UNLOCK => DevEvent::Unlock,
        g if g == GUID_IO_VOLUME_DISMOUNT => DevEvent::Dismount,
        g if g == GUID_IO_VOLUME_DISMOUNT_FAILED => DevEvent::DismountFailed,
        g if g == GUID_IO_VOLUME_MOUNT => DevEvent::Mount,
        _ => return None,
    })
}

fn root(letter: char) -> PathBuf {
    PathBuf::from(format!("{letter}:\\"))
}

struct Volume {
    /// Unregistered on drop, before `handle` is closed (fields drop in this order).
    notify: Option<Owned<HDEVNOTIFY>>,
    handle: Option<Owned<HANDLE>>,
    state: VolState,
}

struct Watcher {
    hwnd: HWND,
    volumes: HashMap<char, Volume>,
    events: flume::Sender<DriveEvent>,
    /// Tells the thread that follows the system's environment variables to read them again.
    environment: flume::Sender<()>,
}

thread_local! {
    static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
}

impl Watcher {
    /// Whether this drive is worth watching: local, not the system drive.
    fn wanted(letter: char) -> bool {
        let system = std::env::var("SystemDrive")
            .ok()
            .and_then(|s| s.chars().next())
            .unwrap_or('C');
        if letter.eq_ignore_ascii_case(&system) {
            return false;
        }
        let path = wide(format!("{letter}:\\"));
        // SAFETY: path is NUL-terminated; only reads mount information.
        let kind = unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) };
        matches!(kind, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_CDROM)
    }

    /// Opens a query-only handle to the drive root and registers it. `None` when the drive has
    /// no medium or can't be opened.
    fn open(&self, letter: char) -> Option<(Owned<HANDLE>, Owned<HDEVNOTIFY>)> {
        let path = wide(format!("{letter}:\\"));
        // SAFETY: path is NUL-terminated; no access rights are asked for, so this neither needs
        // admin rights nor reads anything.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        }
        .ok()?;
        // SAFETY: CreateFileW returned a new handle that only this function holds; closed here
        // when it can't be registered, else by the Volume it goes into.
        let handle = unsafe { Owned::new(handle) };
        let filter = DEV_BROADCAST_HANDLE {
            dbch_size: u32::try_from(size_of::<DEV_BROADCAST_HANDLE>()).unwrap_or(0),
            dbch_devicetype: DBT_DEVTYP_HANDLE.0,
            dbch_handle: *handle,
            ..DEV_BROADCAST_HANDLE::default()
        };
        // SAFETY: hwnd is this thread's window; filter is a valid DEV_BROADCAST_HANDLE that lives
        // through the call.
        let notify = unsafe {
            RegisterDeviceNotificationW(
                HANDLE(self.hwnd.0),
                (&raw const filter).cast(),
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        };
        match notify {
            Ok(notify) => {
                // SAFETY: a new registration that only the Volume it goes into holds.
                Some((handle, unsafe { Owned::new(notify) }))
            }
            Err(err) => {
                log::info!("{letter}: not registered for removal notices: {err}");
                None
            }
        }
    }

    fn watch(&mut self, letter: char) {
        if self.volumes.contains_key(&letter) {
            return;
        }
        let started = Instant::now();
        let opened = if Self::wanted(letter) {
            self.open(letter)
        } else {
            None
        };
        // A drive that shows as a local disk but answers like a network one (a cloud drive
        // mounted as a disk) is read directly by the drive list too, so its slowness is worth a
        // line (#1409). Timed at start and when a drive arrives, never on a timer.
        let took = started.elapsed();
        if took >= SLOW_OPEN {
            log::info!(
                "{letter}: answered in {} ms (removal notices)",
                took.as_millis()
            );
        }
        if let Some((handle, notify)) = opened {
            self.volumes.insert(
                letter,
                Volume {
                    notify: Some(notify),
                    handle: Some(handle),
                    state: VolState::Open,
                },
            );
        }
    }

    fn letter_of(&self, notify: HDEVNOTIFY) -> Option<char> {
        self.volumes
            .iter()
            .find(|(_, v)| v.notify.as_deref() == Some(&notify))
            .map(|(letter, _)| *letter)
    }

    fn apply(&mut self, letter: char, event: DevEvent) {
        let Some(volume) = self.volumes.get_mut(&letter) else {
            return;
        };
        let (state, steps) = next(volume.state, event);
        volume.state = state;
        log::info!("{letter}: {event:?} -> {state:?}");
        for step in steps {
            match step {
                Step::Release => {
                    // Closes our own handle (the registration stays, for the notices to come).
                    volume.handle = None;
                    let closed = arke_core::watches::release_volume(&root(letter));
                    log::info!("{letter}: closed {closed} watchers");
                }
                Step::LeaveTabs => {
                    let _ = self.events.send(DriveEvent::Leaving(root(letter)));
                }
                Step::Rearm => {
                    // Unregisters; `open` below registers the new handle.
                    volume.notify = None;
                    let opened = arke_core::watches::rearm_volume(&root(letter));
                    log::info!("{letter}: reopened {opened} watchers");
                }
                Step::Forget => {}
            }
        }
        if event == DevEvent::Dismount && !steps.is_empty() {
            let _ = self.events.send(DriveEvent::Dismounted);
        }
        // Reopening needs `self` (the window), so it happens after the volume borrow ends.
        if steps.contains(&Step::Rearm) {
            match self.open(letter) {
                Some((handle, notify)) => {
                    if let Some(volume) = self.volumes.get_mut(&letter) {
                        volume.handle = Some(handle);
                        volume.notify = Some(notify);
                    }
                }
                None => {
                    self.volumes.remove(&letter);
                }
            }
        }
        if steps.contains(&Step::Forget) {
            self.forget(letter);
        }
    }

    /// A drive arrives at `letter`: one dismounted there before whose removal was never told (an
    /// image another program ejected, #1782) is forgotten, or the new one would not be watched.
    fn forget_dismounted(&mut self, letter: char) {
        if self
            .volumes
            .get(&letter)
            .is_some_and(|volume| volume.state == VolState::Dismounted)
        {
            self.forget(letter);
        }
    }

    fn forget(&mut self, letter: char) {
        // Dropping the volume unregisters it and closes its handle.
        self.volumes.remove(&letter);
        arke_core::watches::forget_volume(&root(letter));
    }
}

/// `WM_DEVICECHANGE`: broadcasts about drive letters, and notices on our volume handles.
fn on_device_change(wparam: WPARAM, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let Ok(kind) = u32::try_from(wparam.0) else {
        return;
    };
    // SAFETY: for these events lparam points at a DEV_BROADCAST_HDR from Windows, valid for the
    // duration of the message.
    let header = unsafe { &*(lparam.0 as *const DEV_BROADCAST_HDR) };
    WATCHER.with(|cell| {
        // A notice sent while one is being handled (shouldn't happen) is skipped, not a panic.
        let Ok(mut watcher) = cell.try_borrow_mut() else {
            return;
        };
        let Some(watcher) = watcher.as_mut() else {
            return;
        };
        if header.dbch_devicetype == DBT_DEVTYP_VOLUME {
            // SAFETY: the header says this is a DEV_BROADCAST_VOLUME.
            let volume = unsafe { &*(lparam.0 as *const DEV_BROADCAST_VOLUME) };
            for letter in letters(volume.dbcv_unitmask) {
                match kind {
                    DBT_DEVICEARRIVAL => {
                        watcher.forget_dismounted(letter);
                        watcher.watch(letter);
                    }
                    DBT_DEVICEREMOVECOMPLETE => watcher.apply(letter, DevEvent::Removed),
                    _ => {}
                }
            }
            if matches!(kind, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) {
                let _ = watcher.events.send(DriveEvent::Changed);
            }
        } else if header.dbch_devicetype == DBT_DEVTYP_DEVICEINTERFACE {
            if matches!(kind, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) {
                let _ = watcher.events.send(DriveEvent::Phones);
            }
        } else if header.dbch_devicetype == DBT_DEVTYP_HANDLE {
            // SAFETY: the header says this is a DEV_BROADCAST_HANDLE.
            let notice = unsafe { &*(lparam.0 as *const DEV_BROADCAST_HANDLE) };
            let event = match kind {
                DBT_DEVICEQUERYREMOVE => Some(DevEvent::QueryRemove),
                DBT_DEVICEQUERYREMOVEFAILED => Some(DevEvent::QueryRemoveFailed),
                DBT_DEVICEREMOVEPENDING | DBT_DEVICEREMOVECOMPLETE => Some(DevEvent::Removed),
                DBT_CUSTOMEVENT => custom_event(notice.dbch_eventguid),
                _ => None,
            };
            if let (Some(event), Some(letter)) = (event, watcher.letter_of(notice.dbch_hdevnotify))
            {
                let was_gone = watcher
                    .volumes
                    .get(&letter)
                    .is_some_and(|volume| volume.state == VolState::Gone);
                watcher.apply(letter, event);
                // The device told our handle it is gone, which a drive a program provides (a virtual
                // disc drive) may do without the broadcast about its letter, and its letter goes a
                // moment later: the drives are looked at then, as after a dismount, and a repeat of
                // what was told already is no new change (#2111).
                if event == DevEvent::Removed && !was_gone {
                    let _ = watcher.events.send(DriveEvent::Dismounted);
                }
            }
        }
    });
}

/// The path a shell item id list names, if it is a file system folder (not longer than
/// `MAX_PATH`: longer ones are left to the next refresh).
fn path_of(pidl: *const ITEMIDLIST) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    if pidl.is_null() {
        return None;
    }
    let mut buf = [0u16; 260];
    // SAFETY: `pidl` is one of the two lists of a notice that is locked while this runs; `buf`
    // is the MAX_PATH buffer the call writes to.
    if !unsafe { SHGetPathFromIDListW(pidl, &mut buf) }.as_bool() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

/// Whether `folder` is one of the user's network locations, which are listed with the drives: taken
/// away or renamed in File Explorer, the lists are read again (#3074).
fn is_network_location(folder: &Path) -> bool {
    let kept_in = super::network_locations_folder();
    folder
        .parent()
        .is_some_and(|parent| kept_in.is_some_and(|kept_in| arke_core::path::same(parent, kept_in)))
}

/// What a rename notice means: a folder that went into a drive's Recycle Bin was deleted, and no
/// tab should follow it there.
fn moved(from: PathBuf, to: PathBuf) -> DriveEvent {
    let in_bin = to
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"));
    if in_bin {
        DriveEvent::FolderGone(from)
    } else {
        DriveEvent::Renamed { from, to }
    }
}

/// A drive can be read now that its media came or was unlocked: its removal notices are asked for,
/// which a locked drive refused when it arrived, and the drive list is read again.
fn on_media_inserted(drive: &Path) {
    WATCHER.with(|cell| {
        let Ok(mut watcher) = cell.try_borrow_mut() else {
            return;
        };
        let (Some(watcher), Some(letter)) =
            (watcher.as_mut(), crate::windows::eject::letter(drive))
        else {
            return;
        };
        log::info!("{letter}: media inserted");
        watcher.watch(letter);
        let _ = watcher.events.send(DriveEvent::Changed);
    });
}

/// The shell's notices this window is registered for, with new delivery: `wparam` is the notice's
/// handle, `lparam` the id of the process that sent it.
fn on_shell_notice(wparam: WPARAM, lparam: LPARAM) {
    let mut pidls: *mut *mut ITEMIDLIST = std::ptr::null_mut();
    let mut event = 0i32;
    // SAFETY: the handle and process id come from the shell with this message; `pidls` and
    // `event` are written by the call, and the lists stay valid until the unlock below.
    let lock = unsafe {
        SHChangeNotification_Lock(
            HANDLE(wparam.0 as *mut core::ffi::c_void),
            lparam.0 as u32,
            Some(&raw mut pidls),
            Some(&raw mut event),
        )
    };
    if lock.is_invalid() {
        return;
    }
    let tell = |what: DriveEvent| {
        WATCHER.with(|cell| {
            if let Ok(watcher) = cell.try_borrow()
                && let Some(watcher) = watcher.as_ref()
            {
                let _ = watcher.events.send(what);
            }
        });
    };
    // An association notice is also marked as an interrupt (`SHCNE_INTERRUPT`) when one caused it.
    let icons = SHCNE_ASSOCCHANGED.0 | SHCNE_UPDATEIMAGE.0;
    let drives = SHCNE_DRIVEADD.0 | SHCNE_DRIVEREMOVED.0;
    if event.cast_unsigned() & icons != 0 {
        // It names no item (or only a place in Windows' own icon list).
        tell(DriveEvent::Icons);
    } else if event.cast_unsigned() & drives != 0 {
        tell(DriveEvent::MayHaveChanged);
    } else if !pidls.is_null() && event.cast_unsigned() == SHCNE_MEDIAINSERTED.0 {
        // SAFETY: every notice carries two lists, valid while it is locked; for this one the
        // first is the drive.
        if let Some(drive) = path_of(unsafe { *pidls }) {
            on_media_inserted(&drive);
        }
    } else if !pidls.is_null() && event.cast_unsigned() == SHCNE_RMDIR.0 {
        // SAFETY: as above; for this one the first is the folder that was deleted.
        if let Some(folder) = path_of(unsafe { *pidls }) {
            if is_network_location(&folder) {
                tell(DriveEvent::MayHaveChanged);
            }
            tell(DriveEvent::FolderGone(folder));
        }
    } else if !pidls.is_null() {
        // SAFETY: a rename notice carries two lists, the old item and the new one, valid while
        // the notice is locked.
        let old = unsafe { *pidls };
        // SAFETY: as above, the second of the two.
        let second = unsafe { pidls.add(1) };
        // SAFETY: as above.
        let new = unsafe { *second };
        let (from, to) = (path_of(old), path_of(new));
        if let (Some(from), Some(to)) = (from, to) {
            if is_network_location(&from) || is_network_location(&to) {
                tell(DriveEvent::MayHaveChanged);
            }
            tell(moved(from, to));
        }
    }
    // SAFETY: the lock taken above.
    let _ = unsafe { SHChangeNotification_Unlock(lock) };
}

/// `WM_SETTINGCHANGE` with "Environment": the system or user variables changed (#1568). The
/// reading is done on a thread of its own, so this window answers the broadcast at once.
fn on_setting_change(wparam: WPARAM, lparam: LPARAM) {
    // The variables' notice has no setting number (`wparam` 0) and names the area; for another
    // `wparam`, `lparam` isn't necessarily a string.
    if wparam.0 != 0 || lparam.0 == 0 {
        return;
    }
    // SAFETY: for this notice `lparam` is a NUL-terminated string that Windows keeps valid while
    // the message is handled.
    let area = unsafe { PCWSTR(lparam.0 as *const u16).to_string() };
    if area.is_ok_and(|area| area == "Environment") {
        WATCHER.with(|cell| {
            if let Ok(watcher) = cell.try_borrow()
                && let Some(watcher) = watcher.as_ref()
            {
                // Full: a refresh is already waiting, which reads what changed since.
                let _ = watcher.environment.try_send(());
            }
        });
    }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_SETTINGCHANGE {
        on_setting_change(wparam, lparam);
    }
    if msg == WM_DEVICECHANGE {
        on_device_change(wparam, lparam);
        // TRUE: never deny a removal (BROADCAST_QUERY_DENY); Arke only gets out of the way.
        return LRESULT(1);
    }
    if msg == WM_SHELL_NOTICE {
        on_shell_notice(wparam, lparam);
        return LRESULT(0);
    }
    // SAFETY: default handling for every other message of our own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Where [`tell_changed`] sends: the channel [`start`] returned the other end of.
static TELL: OnceLock<flume::Sender<DriveEvent>> = OnceLock::new();

/// Tells the app that the drives changed, for what Arke itself did to one. Does nothing before
/// [`start`]. From any thread.
pub(crate) fn tell_changed() {
    if let Some(events) = TELL.get() {
        let _ = events.send(DriveEvent::Changed);
    }
}

/// The keys to watch for the mapped drives Windows remembers: theirs, else (while nothing was ever
/// mapped) the one it would appear in, without all that is below that.
fn remembered_drive_keys() -> [super::reg_watch::Watched; 2] {
    [
        (super::net::REMEMBERED_DRIVES.to_owned(), true),
        (String::new(), false),
    ]
}

/// Hears when Windows remembers or forgets a mapped drive, or its share changes: rare, and by hand.
fn watch_remembered_drives() -> Option<super::reg_watch::RegistryWatch> {
    super::reg_watch::RegistryWatch::start(
        "drive-memory",
        remembered_drive_keys().into(),
        tell_changed,
    )
}

/// Starts the device notification thread. Drive events arrive on the returned channel.
pub fn start() -> flume::Receiver<DriveEvent> {
    let (tx, rx) = flume::unbounded();
    // Started once; a second channel would hear the window but not Arke's own doings.
    let _ = TELL.set(tx.clone());
    crate::spawn_thread("device-notify", move || {
        if let Err(err) = run(tx) {
            log::warn!("removal notices unavailable: {err}");
        }
    });
    rx
}

fn run(events: flume::Sender<DriveEvent>) -> windows::core::Result<()> {
    let class = w!("ArkeDeviceNotify");
    // SAFETY: module handle of this exe; the class struct and its strings outlive the call.
    let instance = unsafe { GetModuleHandleW(None) }?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..WNDCLASSW::default()
    };
    // SAFETY: wc is fully initialized.
    if unsafe { RegisterClassW(&raw const wc) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    // A hidden top-level window (not message-only): drive arrival broadcasts only reach top-level
    // windows. Never shown, and a tool window, so it stays out of the taskbar and Alt+Tab.
    // SAFETY: the class was registered above on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("Arke device notifications"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }?;
    let mut watcher = Watcher {
        hwnd,
        volumes: HashMap::new(),
        events,
        environment: crate::windows::env_sync::start(),
    };
    // SAFETY: only reads which drive letters exist.
    for letter in letters(unsafe { GetLogicalDrives() }) {
        watcher.watch(letter);
    }
    log::info!("watching {} drives for removal", watcher.volumes.len());
    let phones = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: u32::try_from(size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>()).unwrap_or(0),
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
        dbcc_classguid: WPD_INTERFACE,
        ..DEV_BROADCAST_DEVICEINTERFACE_W::default()
    };
    // SAFETY: hwnd is this thread's window; the filter lives through the call. The registration
    // lasts as long as the window (the process).
    if let Err(err) = unsafe {
        RegisterDeviceNotificationW(
            HANDLE(hwnd.0),
            (&raw const phones).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    } {
        log::info!("portable devices: no plug-in notices: {err}");
    }
    WATCHER.set(Some(watcher));
    // Folders renamed or deleted, drives, media and icons anywhere (a null list is the desktop, so
    // everything under it).
    let everywhere = SHChangeNotifyEntry {
        pidl: std::ptr::null_mut(),
        fRecursive: true.into(),
    };
    // SAFETY: hwnd is this thread's window; the entry lives through the call. The registration
    // lasts as long as the window (the process).
    let id = unsafe {
        SHChangeNotifyRegister(
            hwnd,
            SHCNRF_ShellLevel | SHCNRF_NewDelivery,
            (SHCNE_RENAMEFOLDER.0
                | SHCNE_RMDIR.0
                | SHCNE_MEDIAINSERTED.0
                | SHCNE_DRIVEADD.0
                | SHCNE_DRIVEREMOVED.0
                | SHCNE_ASSOCCHANGED.0
                | SHCNE_UPDATEIMAGE.0)
                .cast_signed(),
            WM_SHELL_NOTICE,
            1,
            &raw const everywhere,
        )
    };
    if id == 0 {
        log::info!("folder renames, drives, media and icons: no shell notices");
    }
    // Runs as long as this thread, which is the process.
    let _remembered = watch_remembered_drives();
    let mut msg = MSG::default();
    // SAFETY: standard message loop for this thread's window.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
        // SAFETY: msg was filled in by GetMessageW.
        unsafe { DispatchMessageW(&raw const msg) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use DevEvent as E;
    use VolState as S;

    /// Runs events from `Open`, collecting the steps taken.
    fn run(events: &[DevEvent]) -> (VolState, Vec<Step>) {
        let mut state = S::Open;
        let mut steps = Vec::new();
        for event in events {
            let (to, taken) = next(state, *event);
            state = to;
            steps.extend_from_slice(taken);
        }
        (state, steps)
    }

    #[test]
    fn removal_closes_handles_and_moves_tabs_then_forgets() {
        assert_eq!(
            run(&[E::QueryRemove, E::Removed]),
            (S::Gone, vec![Step::Release, Step::LeaveTabs, Step::Forget])
        );
        // Nothing more after the device is gone.
        assert_eq!(run(&[E::Removed, E::Mount]), (S::Gone, vec![Step::Forget]));
    }

    /// A folder that is moved into the Recycle Bin is deleted, not renamed.
    #[test]
    fn a_folder_moved_to_the_recycle_bin_is_gone() {
        let from = PathBuf::from(r"C:\a\x");
        let bin = PathBuf::from(r"C:\$RECYCLE.BIN\S-1-5-21\$RAB12CD");
        assert_eq!(
            moved(from.clone(), bin),
            DriveEvent::FolderGone(from.clone())
        );
        let to = PathBuf::from(r"C:\a\y");
        assert_eq!(
            moved(from.clone(), to.clone()),
            DriveEvent::Renamed { from, to }
        );
    }

    #[test]
    fn a_cancelled_removal_rearms() {
        assert_eq!(
            run(&[E::QueryRemove, E::QueryRemoveFailed]),
            (S::Open, vec![Step::Release, Step::LeaveTabs, Step::Rearm])
        );
    }

    #[test]
    fn a_lock_only_closes_handles_until_unlocked() {
        assert_eq!(
            run(&[E::Lock, E::Unlock]),
            (S::Open, vec![Step::Release, Step::Rearm])
        );
        assert_eq!(
            run(&[E::Lock, E::LockFailed]),
            (S::Open, vec![Step::Release, Step::Rearm])
        );
        // Locked and then removed: handles are already closed, tabs still move.
        assert_eq!(
            run(&[E::Lock, E::QueryRemove]),
            (S::Removing, vec![Step::Release, Step::LeaveTabs])
        );
    }

    /// VeraCrypt and format: lock, dismount, unlock. Reopening after a dismount would mount the
    /// volume again, so only a mount (or a failed dismount) rearms.
    #[test]
    fn nothing_reopens_a_dismounted_volume_until_it_mounts() {
        assert_eq!(
            run(&[E::Lock, E::Dismount, E::Unlock]),
            (S::Dismounted, vec![Step::Release, Step::LeaveTabs])
        );
        assert_eq!(
            run(&[E::Dismount, E::Mount]),
            (S::Open, vec![Step::Release, Step::LeaveTabs, Step::Rearm])
        );
        assert_eq!(
            run(&[E::Dismount, E::DismountFailed]).1.last(),
            Some(&Step::Rearm)
        );
    }

    #[test]
    fn stray_events_change_nothing() {
        assert_eq!(
            run(&[E::Unlock, E::QueryRemoveFailed, E::Mount]),
            (S::Open, vec![])
        );
    }

    /// The key of the remembered drives isn't there before the first is mapped: then the one it
    /// appears in is watched, without the whole of the user's registry below it.
    #[test]
    fn the_watch_starts_at_the_remembered_drives() {
        assert_eq!(
            remembered_drive_keys(),
            [("Network".to_owned(), true), (String::new(), false)]
        );
    }

    #[test]
    fn unit_masks_name_drive_letters() {
        assert_eq!(letters(0b1_0001).collect::<String>(), "AE");
        assert_eq!(letters(1 << 25).collect::<String>(), "Z");
        assert_eq!(letters(0).count(), 0);
    }
}
