// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Ejects removable drives, same as "Safely Remove Hardware" in the taskbar.
//!
//! Drive letter -> disk device (matched by `IOCTL_STORAGE_GET_DEVICE_NUMBER` against the
//! devices SetupAPI lists) -> its parent (the USB mass storage device) ->
//! `CM_Request_Device_EjectW`. If a program still has files open, Windows vetoes and names
//! it; Arke reports that and never forces the eject.
//!
//! Optical drives (`DRIVE_CDROM`) with a disc are different, as in File Explorer: Eject opens the
//! tray (lock, dismount, allow removal, eject the media), it doesn't remove the device. Asking
//! Plug and Play to remove a virtual drive's SCSI adapter is vetoed (#637). When the media can't
//! be ejected that way, the shell's own `eject` verb runs on the drive, as in File Explorer; it
//! runs in the menu host (`eject_with_shell_verb`), since the drive's context menu loads
//! third-party extensions. Only when the host isn't there does it fall back to the device request.
//!
//! A file mounted as a disk reports `BusTypeFileBackedVirtual`: a VHD or VHDX as a fixed drive, an
//! ISO as an optical one. It has no device to remove, so Eject runs the same shell verb at once,
//! which detaches it (#1326). The media steps must not run on an ISO: they all report success, yet
//! the image stays attached, and opening the same file again fails (#1622).
//!
//! Nor may they run on a disc that programs write files to: File Explorer closes its session
//! before the tray opens, which is part of the shell verb, not of ejecting the media (#1678).

use crate::error::EjectError;
use std::path::Path;

use arke_core::wide;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Parent, CM_Request_Device_EjectW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    PNP_VETO_TYPE, PNP_VetoTypeUnknown, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{GENERIC_READ, HANDLE, HWND};
use windows::Win32::Storage::FileSystem::{
    BusType1394, BusTypeFileBackedVirtual, BusTypeMmc, BusTypeSd, BusTypeUsb, CreateFileW,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetVolumeInformationW, OPEN_EXISTING, STORAGE_BUS_TYPE,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GUID_DEVINTERFACE_CDROM, GUID_DEVINTERFACE_DISK,
    IOCTL_STORAGE_EJECT_MEDIA, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_MEDIA_REMOVAL,
    IOCTL_STORAGE_QUERY_PROPERTY, PREVENT_MEDIA_REMOVAL, PropertyStandardQuery,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY,
    StorageDeviceProperty,
};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Shell::{
    CMF_DEFAULTONLY, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, SEE_MASK_INVOKEIDLIST,
    SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GET_MENU_DEFAULT_ITEM_FLAGS, GetMenuDefaultItem, SW_SHOWNORMAL,
};
use windows::core::{Owned, PCSTR, PCWSTR};

use crate::error::PlatformError;
use crate::windows::shell_drop::{pump_forever, ui_object_of};

/// `FILE_READ_ONLY_VOLUME`, of a volume's flags.
const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;
/// `STORAGE_DEVICE_NUMBER::DeviceType` for optical drives.
const FILE_DEVICE_CD_ROM: u32 = 2;

/// Query-only handle, closed on drop. Without read/write access it needs no admin rights and
/// doesn't block the eject.
pub(crate) struct Handle(pub(crate) Owned<HANDLE>);

pub(crate) fn open(path: &str) -> Option<Handle> {
    let name = wide(path);
    // SAFETY: name is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()?;
    // SAFETY: CreateFileW returned a new handle that only the returned Handle holds.
    Some(Handle(unsafe { Owned::new(handle) }))
}

/// `E:\` → `E`
pub(crate) fn letter(root: &Path) -> Option<char> {
    let s = root.to_str()?;
    let mut chars = s.chars();
    let c = chars.next()?.to_ascii_uppercase();
    (c.is_ascii_uppercase() && matches!(chars.as_str(), ":" | ":\\")).then_some(c)
}

fn device_number(handle: &Handle) -> Option<STORAGE_DEVICE_NUMBER> {
    let mut number = STORAGE_DEVICE_NUMBER::default();
    let mut returned = 0u32;
    // SAFETY: the output is a correctly sized STORAGE_DEVICE_NUMBER; synchronous call.
    unsafe {
        DeviceIoControl(
            *handle.0,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some((&raw mut number).cast()),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&raw mut returned),
            None,
        )
    }
    .ok()?;
    Some(number)
}

/// The bus the volume's disk sits on, from the storage device descriptor
/// (`BusTypeFileBackedVirtual` for a mounted VHD or ISO). One query on the open volume, no admin
/// rights; `None` when the device doesn't say. Also read for the report's disks
/// (`diagnostics.rs`).
pub(crate) fn bus_type(handle: &Handle) -> Option<STORAGE_BUS_TYPE> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..STORAGE_PROPERTY_QUERY::default()
    };
    // Vendor strings follow the descriptor, so the buffer is oversized; only the fixed
    // header is read.
    let mut buf = [0u64; 128];
    let mut returned = 0u32;
    // SAFETY: input and output buffers are valid for the call with correct sizes; synchronous.
    let ok = unsafe {
        DeviceIoControl(
            *handle.0,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buf.as_mut_ptr().cast()),
            size_of_val(&buf) as u32,
            Some(&raw mut returned),
            None,
        )
    }
    .is_ok();
    if !ok || (returned as usize) < size_of::<STORAGE_DEVICE_DESCRIPTOR>() - 1 {
        return None;
    }
    // SAFETY: the buffer is 8-aligned and holds a full STORAGE_DEVICE_DESCRIPTOR (length
    // checked above).
    let desc = unsafe { &*buf.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
    Some(desc.BusType)
}

/// External bus (USB, 1394, SD/MMC). Explorer offers Eject for fixed disks on these too.
pub(crate) fn is_external_bus(bus: STORAGE_BUS_TYPE) -> bool {
    [BusTypeUsb, BusType1394, BusTypeSd, BusTypeMmc].contains(&bus)
}

/// The bus a mounted VHD, VHDX or ISO reports. File Explorer offers Eject on it (it detaches the
/// disk), though a VHD's volume is a fixed drive.
fn is_virtual_disk_bus(bus: STORAGE_BUS_TYPE) -> bool {
    bus == BusTypeFileBackedVirtual
}

/// Whether a fixed drive on `bus` can be ejected: a disk on an external bus or a mounted VHD.
fn fixed_disk_ejectable(bus: STORAGE_BUS_TYPE) -> bool {
    is_external_bus(bus) || is_virtual_disk_bus(bus)
}

/// Whether the drive can be ejected: removable, optical, or a disk on an external bus or a
/// mounted VHD/VHDX. Cheap enough to call while opening a menu: one descriptor query, and only
/// for a fixed drive.
pub fn is_ejectable(root: &Path) -> bool {
    let Some(c) = letter(root) else {
        return false;
    };
    let path = wide(format!("{c}:\\"));
    // SAFETY: path is NUL-terminated; only queries the drive type.
    match unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) } {
        DRIVE_REMOVABLE | DRIVE_CDROM => true,
        DRIVE_FIXED => open(&format!(r"\\.\{c}:"))
            .and_then(|h| bus_type(&h))
            .is_some_and(fixed_disk_ejectable),
        _ => false,
    }
}

/// Which physical device holds the drive letter (`disk2`, `cdrom0`), so jobs on two partitions of
/// one disk count as the same drive. `None` when Windows doesn't say (spanned or virtual volumes).
/// Query-only, no admin rights; background thread.
pub fn physical_device(letter: char) -> Option<String> {
    let number =
        open(&format!(r"\\.\{}:", letter.to_ascii_uppercase())).and_then(|h| device_number(&h))?;
    let kind = if number.DeviceType == FILE_DEVICE_CD_ROM {
        "cdrom"
    } else {
        "disk"
    };
    Some(format!("{kind}{}", number.DeviceNumber))
}

/// Finds the disk device with the same device number and returns its devinst.
fn disk_devinst(number: &STORAGE_DEVICE_NUMBER) -> Option<u32> {
    let class = if number.DeviceType == FILE_DEVICE_CD_ROM {
        GUID_DEVINTERFACE_CDROM
    } else {
        GUID_DEVINTERFACE_DISK
    };
    // SAFETY: class outlives the call.
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(&raw const class),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }
    .ok()?;
    // SAFETY: a new device information set that only this function holds; destroyed on drop.
    let set = unsafe { Owned::new(set) };
    let mut found = None;
    for index in 0.. {
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..SP_DEVICE_INTERFACE_DATA::default()
        };
        // SAFETY: set is valid; iface.cbSize is set.
        if unsafe {
            SetupDiEnumDeviceInterfaces(*set, None, &raw const class, index, &raw mut iface)
        }
        .is_err()
        {
            break;
        }
        // Detail data: a 4-byte cbSize (always the struct size) followed by the UTF-16
        // device path.
        let mut buf = [0u64; 256];
        let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        // SAFETY: buf is large enough and aligned; the API requires cbSize to be the struct size.
        unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
        let mut info = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..SP_DEVINFO_DATA::default()
        };
        // SAFETY: all pointers are valid for the call; the buffer size is accurate.
        let ok = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                *set,
                &raw const iface,
                Some(detail),
                size_of_val(&buf) as u32,
                None,
                Some(&raw mut info),
            )
        }
        .is_ok();
        if !ok {
            continue;
        }
        // SAFETY: detail points into buf; only the field's address is taken.
        let start = unsafe { &raw const (*detail).DevicePath }.cast::<u16>();
        let max = (size_of_val(&buf) - 4) / 2;
        // SAFETY: on success DevicePath is a NUL-terminated string entirely inside buf, and the
        // `max` units from `start` are the rest of buf.
        let units = unsafe { std::slice::from_raw_parts(start, max) };
        let end = units.iter().position(|&u| u == 0).unwrap_or(max);
        let path = String::from_utf16_lossy(&units[..end]);
        let same = open(&path)
            .and_then(|h| device_number(&h))
            .is_some_and(|n| n.DeviceNumber == number.DeviceNumber);
        if same {
            found = Some(info.DevInst);
            break;
        }
    }
    found
}

/// How a drive of this `GetDriveType` kind is ejected.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum EjectPlan {
    /// Optical with a disc: eject the media, as Explorer does; the device stays.
    Media,
    /// A mounted VHD, VHDX or ISO: the shell's `eject` verb detaches it, as in File Explorer. It
    /// has no device to remove (#1326), and ejecting an ISO's media leaves the image attached
    /// (#1622). The verb returns once started, and it may first ask for administrator rights (a
    /// disk an administrator attached), so the drive is only ejected once its letter is gone
    /// ([`wait_gone`]).
    Shell,
    /// A disc formatted "like a USB flash drive", which programs write files to: the shell's
    /// `eject` verb too. File Explorer closes the disc's session first, which makes what was
    /// written readable elsewhere, and only then opens the tray; ejecting the media alone leaves
    /// the disc unfinished (#1678). That can take minutes, so the drive is only ejected once the
    /// disc is out.
    WritableDisc,
    /// Everything else: ask Plug and Play to remove the device.
    Device,
}

/// Whether the disc in drive `c` can be written to as files are: it has a file system that isn't
/// read-only. A blank disc has none, and a finished one, or a film, is read-only.
fn is_writable(c: char) -> bool {
    let root = wide(format!("{c}:\\"));
    let mut flags = 0;
    // SAFETY: root is NUL-terminated and flags writable for the call.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            None,
            None,
            None,
            Some(&raw mut flags),
            None,
        )
    }
    .is_ok_and(|()| flags & FILE_READ_ONLY_VOLUME == 0)
}

/// Whether drive `c` holds a disc with a file system.
fn holds_disc(c: char) -> bool {
    let root = wide(format!("{c}:\\"));
    // SAFETY: root is NUL-terminated.
    unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, None) }.is_ok()
}

/// `virtual_disk`: the drive is a file mounted as a disk ([`is_virtual_disk`]). `writable_disc`:
/// asked of an optical drive alone, whether its disc can be written to ([`is_writable`]).
fn eject_plan(
    drive_type: u32,
    virtual_disk: bool,
    writable_disc: impl FnOnce() -> bool,
) -> EjectPlan {
    if virtual_disk && matches!(drive_type, DRIVE_FIXED | DRIVE_CDROM) {
        EjectPlan::Shell
    } else if drive_type == DRIVE_CDROM && writable_disc() {
        EjectPlan::WritableDisc
    } else if drive_type == DRIVE_CDROM {
        EjectPlan::Media
    } else {
        EjectPlan::Device
    }
}

/// Whether a drive of this `GetDriveType` kind is a file mounted as a disk. `bus` reads its bus,
/// and is asked only where it matters.
fn is_virtual_disk(drive_type: u32, bus: impl FnOnce() -> Option<STORAGE_BUS_TYPE>) -> bool {
    // A mounted VHD is a fixed drive and a mounted ISO an optical one; no other kind can be either.
    matches!(drive_type, DRIVE_FIXED | DRIVE_CDROM) && bus().is_some_and(is_virtual_disk_bus)
}

/// The steps of ejecting media from a volume, in the order Windows documents ("Ejecting
/// Removable Media"). Each returns whether it worked.
trait MediaVolume {
    fn lock(&mut self) -> bool;
    fn dismount(&mut self) -> bool;
    fn allow_removal(&mut self) -> bool;
    fn eject(&mut self) -> bool;
}

/// Runs the steps and stops at the first that fails. A failed lock means a program has files
/// open on the drive.
fn eject_media_steps(volume: &mut impl MediaVolume) -> bool {
    volume.lock() && volume.dismount() && volume.allow_removal() && volume.eject()
}

/// An open optical volume; the lock ends when the handle closes.
struct OpenVolume(Handle);

impl OpenVolume {
    fn control<T>(&self, code: u32, input: Option<&T>) -> bool {
        let mut returned = 0u32;
        // SAFETY: the input, if any, is valid for its size for the call; no output; synchronous.
        unsafe {
            DeviceIoControl(
                *self.0.0,
                code,
                input.map(|i| std::ptr::from_ref(i).cast()),
                if input.is_some() {
                    size_of::<T>() as u32
                } else {
                    0
                },
                None,
                0,
                Some(&raw mut returned),
                None,
            )
        }
        .is_ok()
    }
}

impl MediaVolume for OpenVolume {
    fn lock(&mut self) -> bool {
        // Files closed a moment ago may not be released yet; only the failing case waits.
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            if self.control::<()>(FSCTL_LOCK_VOLUME, None) {
                return true;
            }
        }
        false
    }
    fn dismount(&mut self) -> bool {
        self.control::<()>(FSCTL_DISMOUNT_VOLUME, None)
    }
    fn allow_removal(&mut self) -> bool {
        self.control(
            IOCTL_STORAGE_MEDIA_REMOVAL,
            Some(&PREVENT_MEDIA_REMOVAL {
                PreventMediaRemoval: false,
            }),
        )
    }
    fn eject(&mut self) -> bool {
        self.control::<()>(IOCTL_STORAGE_EJECT_MEDIA, None)
    }
}

/// Ejects the disc in optical drive `c`; not for a mounted image ([`EjectPlan::Shell`]). Read
/// access is enough on an optical volume.
fn eject_media(c: char) -> bool {
    let name = wide(format!(r"\\.\{c}:"));
    // SAFETY: name is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };
    let Ok(handle) = handle else {
        return false;
    };
    // SAFETY: CreateFileW returned a new handle that only the volume holds.
    let mut volume = OpenVolume(Handle(unsafe { Owned::new(handle) }));
    eject_media_steps(&mut volume)
}

/// What ejecting a drive does next, after the plan and the media attempt.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The drive is ejected.
    Done,
    /// The shell's eject verb failed, with its reason.
    Failed(String),
    /// Ask Plug and Play to remove the device.
    Device,
}

/// Decides how a drive of `plan` is ejected. Optical: the media first, then the shell's `eject`
/// verb (`None`: no menu host to run it, so the device request); a mounted image: the verb alone;
/// the rest: the device, with neither tried.
fn decide(
    plan: EjectPlan,
    media: impl FnOnce() -> bool,
    verb: impl FnOnce() -> Option<Result<(), String>>,
) -> Step {
    if plan == EjectPlan::Device {
        return Step::Device;
    }
    if plan == EjectPlan::Media && media() {
        return Step::Done;
    }
    match verb() {
        Some(Ok(())) => Step::Done,
        Some(Err(reason)) => Step::Failed(reason),
        None => Step::Device,
    }
}

/// How long a mounted image may take to go after the shell's verb started: long enough to answer
/// an administrator prompt.
const VERB_WAIT: std::time::Duration = std::time::Duration::from_mins(1);
/// How long closing a writable disc's session may take after that.
const SESSION_WAIT: std::time::Duration = std::time::Duration::from_mins(10);
/// How often the drive letters are read meanwhile.
const VERB_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether drive `c` still has its letter.
fn drive_letter_present(c: char) -> bool {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let index = u32::from(c.to_ascii_uppercase()) - u32::from('A');
    // SAFETY: no arguments; returns a bit mask of the drive letters in use.
    let mask = unsafe { GetLogicalDrives() };
    index < 26 && mask & (1 << index) != 0
}

/// Whether `gone` turns true within `wait`, asked every `poll`.
fn wait_gone(
    mut gone: impl FnMut() -> bool,
    wait: std::time::Duration,
    poll: std::time::Duration,
) -> bool {
    let start = std::time::Instant::now();
    loop {
        if gone() {
            return true;
        }
        if start.elapsed() >= wait {
            return false;
        }
        std::thread::sleep(poll);
    }
}

/// Runs the shell's canonical `eject` verb on drive root `root`, as File Explorer's context menu
/// does: it releases a mounted image for a standard user, who can't open its volume. Loads the
/// drive's context menu extensions, so run it in the menu host, not in Arke. Runs on a thread of
/// its own that keeps pumping messages afterwards, as `drop_on_folder` does.
pub fn eject_with_shell_verb(root: std::path::PathBuf) -> Result<(), PlatformError> {
    run_shell_verb(root, "eject".to_owned())
}

/// Runs the shell's canonical verb `verb` (`eject`, `unlock-bde`) on drive root `root`, as File
/// Explorer's context menu does (see [`eject_with_shell_verb`], which it generalizes): the same
/// host-only rules, and it returns once the verb has been started, not once what it opens is
/// closed.
pub fn run_shell_verb(root: std::path::PathBuf, verb: String) -> Result<(), PlatformError> {
    // The verb goes to the shell as an ANSI string; a NUL in it can't be one.
    let verb = std::ffi::CString::new(verb).map_err(|_nul| PlatformError::Unsupported)?;
    on_verb_thread(move || invoke_verb(&root, &verb))
}

/// What a double-click on the disc drive at `root` does in File Explorer, when that isn't opening
/// it (#2316): the drive's default command, run when it is another than browsing the disc (the
/// AutoRun program an `autorun.inf` names). `false` when the default is to open the drive, which
/// the caller then does itself. Under the same host-only rules as [`eject_with_shell_verb`].
pub fn run_drive_default(root: std::path::PathBuf) -> Result<bool, PlatformError> {
    on_verb_thread(move || invoke_default_unless_open(&root))
}

/// Runs `work` on a thread of its own, initialized for OLE and pumping messages afterwards for
/// whatever the shell started on it, and returns its result.
fn on_verb_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, PlatformError> + Send + 'static,
) -> Result<T, PlatformError> {
    let (done, result) = flume::bounded(1);
    std::thread::Builder::new()
        .name("shell-verb".into())
        .spawn(move || {
            // SAFETY: first OLE call on this new thread; it is never uninitialized, since the
            // thread pumps messages until the process exits.
            if let Err(err) = unsafe { OleInitialize(None) } {
                let _ = done.send(Err(err.into()));
                return;
            }
            let _ = done.send(work());
            pump_forever();
        })?;
    result
        .recv()
        .map_err(|_hung_up| PlatformError::MenuThreadNoReply)?
}

/// The canonical verbs of a drive's commands that browse it: a default among them is left to
/// Arke, which opens the drive itself.
const BROWSE_VERBS: [&str; 5] = ["open", "explore", "opennewwindow", "opennewtab", "find"];

fn invoke_default_unless_open(root: &Path) -> Result<bool, PlatformError> {
    let menu = ui_object_of::<IContextMenu>(root, HWND::default())?;
    // SAFETY: creates an empty popup menu; destroyed below.
    let hmenu = unsafe { CreatePopupMenu() }?;
    let result = (|| {
        // SAFETY: hmenu is valid; command IDs range over 1..=0x7FFF.
        unsafe { menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_DEFAULTONLY) }.ok()?;
        // SAFETY: hmenu is valid. The command's ID, not its position; -1 when there is none.
        let id = unsafe { GetMenuDefaultItem(hmenu, 0, GET_MENU_DEFAULT_ITEM_FLAGS(0)) };
        if id == u32::MAX || id == 0 {
            return Ok(false);
        }
        let verb = crate::windows::menu::item_verb(&menu, id).unwrap_or_default();
        if BROWSE_VERBS.iter().any(|b| verb.eq_ignore_ascii_case(b)) {
            return Ok(false);
        }
        log::info!("disc drive's default command run: {verb:?}");
        // MAKEINTRESOURCE: the offset of the command (IDs start at 1 in QueryContextMenu).
        let offset = (id - 1) as usize;
        let info = CMINVOKECOMMANDINFO {
            cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
            lpVerb: PCSTR(offset as *const u8),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: info is fully initialized with its cbSize; the verb is an offset, not a pointer.
        unsafe { menu.InvokeCommand(&raw const info) }?;
        Ok(true)
    })();
    // Ignored: it fails only for a menu that is already gone.
    // SAFETY: hmenu was created above and not yet destroyed.
    let _ = unsafe { DestroyMenu(hmenu) };
    result
}

fn invoke_verb(root: &Path, verb: &std::ffi::CStr) -> Result<(), PlatformError> {
    let Ok(menu) = ui_object_of::<IContextMenu>(root, HWND::default()) else {
        return execute_verb(root, verb).map_err(PlatformError::from);
    };
    // SAFETY: creates an empty popup menu; destroyed below.
    let hmenu = unsafe { CreatePopupMenu() }?;
    // The drive's handlers set themselves up in QueryContextMenu; the verb is only known to
    // them after it.
    // SAFETY: hmenu is valid; command IDs range over 1..=0x7FFF.
    let queried = unsafe { menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL) }.ok();
    let result = queried.and_then(|()| {
        let info = CMINVOKECOMMANDINFO {
            cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
            // The canonical verb as an ANSI string (no CMIC_MASK_UNICODE).
            lpVerb: PCSTR(verb.as_ptr().cast()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: info is fully initialized with its cbSize; the verb string outlives the call.
        unsafe { menu.InvokeCommand(&raw const info) }
    });
    // Ignored: it fails only for a menu that is already gone.
    // SAFETY: hmenu was created above and not yet destroyed.
    let _ = unsafe { DestroyMenu(hmenu) };
    // The item's own menu did not run the verb (it has no such command, or its extensions broke
    // the menu, #1188): the shell is asked for the verb by the path, as `ShellExecuteEx` does for
    // File Explorer's Alt+Enter, with no context menu read at all.
    result
        .or_else(|_menu_failed| execute_verb(root, verb))
        .map_err(PlatformError::from)
}

/// Runs `verb` on `path` through `ShellExecuteExW`, which finds the verb in the item's class
/// without a context menu. Returns once the verb was started.
fn execute_verb(path: &Path, verb: &std::ffi::CStr) -> windows::core::Result<()> {
    let verb = wide(verb.to_string_lossy().as_ref());
    // Past `MAX_PATH`, by a form short enough (#645).
    let file = wide(crate::windows::long_path::shell_form(path).as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: this thread keeps pumping messages, but the caller waits for the start.
        fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call.
    unsafe { ShellExecuteExW(&raw mut info) }
}

/// Asks Windows to eject the device holding `root`. When vetoed, returns the program or
/// device Windows names. `shell_verb` runs the shell's `eject` verb on the drive (in the menu
/// host) for a mounted image and for an optical drive whose media couldn't be ejected directly;
/// `None` when it can't.
/// Call from a background thread: Windows first asks every program that has it open.
pub fn eject_drive(
    root: &Path,
    shell_verb: &dyn Fn(&Path) -> Option<Result<(), String>>,
) -> Result<(), EjectError> {
    let c = letter(root).ok_or(EjectError::NotDrive)?;
    let path = wide(format!("{c}:\\"));
    // SAFETY: path is NUL-terminated; only queries the drive type.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) };
    let virtual_disk = is_virtual_disk(drive_type, || {
        open(&format!(r"\\.\{c}:")).and_then(|h| bus_type(&h))
    });
    let plan = eject_plan(drive_type, virtual_disk, || is_writable(c));
    match decide(
        plan,
        || eject_media(c),
        || shell_verb(Path::new(&format!("{c}:\\"))),
    ) {
        Step::Done if plan == EjectPlan::Shell => {
            return if wait_gone(|| !drive_letter_present(c), VERB_WAIT, VERB_POLL) {
                Ok(())
            } else {
                Err(EjectError::StillThere)
            };
        }
        Step::Done if plan == EjectPlan::WritableDisc => {
            return if wait_gone(|| !holds_disc(c), SESSION_WAIT, VERB_POLL) {
                Ok(())
            } else {
                Err(EjectError::StillThere)
            };
        }
        Step::Done => return Ok(()),
        Step::Failed(reason) => return Err(EjectError::Shell(reason)),
        Step::Device => {}
    }
    let number = open(&format!(r"\\.\{c}:"))
        .and_then(|h| device_number(&h))
        .ok_or(EjectError::NotFound)?;
    let disk = disk_devinst(&number).ok_or(EjectError::NotFound)?;
    // Eject the parent (USB mass storage device); optical drives can eject themselves.
    let mut parent = 0u32;
    // SAFETY: parent is a valid out variable.
    let target = if unsafe { CM_Get_Parent(&raw mut parent, disk, 0) } == CR_SUCCESS {
        parent
    } else {
        disk
    };
    let mut last = String::new();
    // Recently closed file handles may not be released yet; try up to three times.
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        let mut veto = PNP_VETO_TYPE::default();
        let mut name = [0u16; 260];
        // SAFETY: veto and name are valid output buffers.
        let result =
            unsafe { CM_Request_Device_EjectW(target, Some(&raw mut veto), Some(&mut name), 0) };
        if result == CR_SUCCESS && veto == PNP_VetoTypeUnknown {
            return Ok(());
        }
        let end = name.iter().position(|&u| u == 0).unwrap_or(name.len());
        last = String::from_utf16_lossy(&name[..end]);
    }
    Err(if last.is_empty() {
        EjectError::Busy
    } else {
        EjectError::BusyBy { name: last }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Storage::FileSystem::{BusTypeNvme, BusTypeSata};

    #[test]
    fn optical_drives_eject_media_and_the_rest_the_device() {
        let plan = |drive_type| eject_plan(drive_type, false, || false);
        assert_eq!(plan(DRIVE_CDROM), EjectPlan::Media);
        assert_eq!(plan(DRIVE_REMOVABLE), EjectPlan::Device);
        assert_eq!(plan(DRIVE_FIXED), EjectPlan::Device);
        assert_eq!(plan(0), EjectPlan::Device);
    }

    #[test]
    fn a_mounted_vhd_is_ejected_by_the_shell_verb() {
        assert_eq!(eject_plan(DRIVE_FIXED, true, || false), EjectPlan::Shell);
        // Only a fixed or an optical drive can be one.
        assert_eq!(
            eject_plan(DRIVE_REMOVABLE, true, || false),
            EjectPlan::Device
        );
    }

    /// #1678: a disc programs write files to isn't just ejected: the shell's verb finishes it
    /// first. Its media is never ejected past that, even when the verb can't run.
    #[test]
    fn a_writable_disc_is_finished_before_it_comes_out() {
        let disc = eject_plan(DRIVE_CDROM, false, || true);
        assert_eq!(disc, EjectPlan::WritableDisc);
        for verb in [Some(Ok(())), Some(Err("busy".to_owned())), None] {
            let _ = decide(disc, || panic!("its media was ejected unfinished"), || verb);
        }
        // Only an optical drive is asked about its disc, and an image isn't one.
        let asked = || -> bool { panic!("not an optical drive with a disc") };
        assert_eq!(eject_plan(DRIVE_REMOVABLE, false, asked), EjectPlan::Device);
        assert_eq!(eject_plan(DRIVE_CDROM, true, asked), EjectPlan::Shell);
    }

    /// The system drive can be written to; a drive letter nothing has holds no disc.
    #[test]
    fn a_volume_says_whether_it_can_be_written_to() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let c = system.chars().next().unwrap();
        assert!(is_writable(c) && holds_disc(c));
        if let Some(free) = ('D'..='Z').find(|c| !drive_letter_present(*c)) {
            assert!(!is_writable(free) && !holds_disc(free), "{free}");
        }
    }

    /// #1622: ejecting the media of a mounted ISO reports success but leaves the image attached,
    /// and the same file can't be opened again. The shell's verb detaches it. A drive with a real
    /// disc, or an emulated one on another bus, still ejects its media.
    #[test]
    fn a_mounted_iso_is_ejected_by_the_shell_verb() {
        let plan =
            |drive_type, bus| eject_plan(drive_type, is_virtual_disk(drive_type, || bus), || false);
        assert_eq!(
            plan(DRIVE_CDROM, Some(BusTypeFileBackedVirtual)),
            EjectPlan::Shell
        );
        assert_eq!(plan(DRIVE_CDROM, Some(BusTypeSata)), EjectPlan::Media);
        assert_eq!(plan(DRIVE_CDROM, Some(BusTypeUsb)), EjectPlan::Media);
        assert_eq!(plan(DRIVE_CDROM, None), EjectPlan::Media, "bus unknown");
    }

    #[test]
    fn only_the_shell_verb_runs_for_a_vhd() {
        let vhd = EjectPlan::Shell;
        assert_eq!(
            decide(vhd, || panic!("media must not be tried"), || Some(Ok(()))),
            Step::Done
        );
        assert_eq!(
            decide(
                vhd,
                || panic!("media must not be tried"),
                || Some(Err("busy".into()))
            ),
            Step::Failed("busy".into())
        );
        // No menu host: the device request, as for an optical drive.
        assert_eq!(
            decide(vhd, || panic!("media must not be tried"), || None),
            Step::Device
        );
    }

    #[test]
    fn a_vhd_counts_as_ejected_only_once_its_letter_is_gone() {
        use std::time::Duration;
        // Gone on the third look: ejected.
        let mut looks = 0;
        assert!(wait_gone(
            || {
                looks += 1;
                looks == 3
            },
            Duration::from_secs(5),
            Duration::from_millis(1)
        ));
        assert_eq!(looks, 3);
        // Never gone (the administrator prompt was cancelled): not ejected, once the wait is up.
        assert!(!wait_gone(
            || false,
            Duration::from_millis(20),
            Duration::from_millis(5)
        ));
    }

    #[test]
    fn the_system_drive_has_its_letter() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let c = system.chars().next().unwrap();
        assert!(drive_letter_present(c));
        assert!(drive_letter_present(c.to_ascii_lowercase()));
    }

    #[test]
    fn fixed_disks_are_ejectable_on_external_and_file_backed_buses_only() {
        assert!(fixed_disk_ejectable(BusTypeUsb));
        assert!(fixed_disk_ejectable(BusTypeSd));
        assert!(fixed_disk_ejectable(BusTypeFileBackedVirtual));
        assert!(!fixed_disk_ejectable(BusTypeSata));
        assert!(!fixed_disk_ejectable(BusTypeNvme));
        assert!(is_virtual_disk_bus(BusTypeFileBackedVirtual));
        assert!(!is_virtual_disk_bus(BusTypeUsb));
    }

    #[test]
    fn optical_tries_media_then_the_shell_verb_and_the_device_only_without_a_host() {
        let optical = EjectPlan::Media;
        // Media ejected: the verb isn't run.
        assert_eq!(
            decide(optical, || true, || panic!("verb must not run")),
            Step::Done
        );
        // Media refused: the verb decides.
        assert_eq!(decide(optical, || false, || Some(Ok(()))), Step::Done);
        assert_eq!(
            decide(optical, || false, || Some(Err("busy".into()))),
            Step::Failed("busy".into())
        );
        // No menu host: today's device request.
        assert_eq!(decide(optical, || false, || None), Step::Device);
    }

    #[test]
    fn other_drives_go_straight_to_the_device() {
        assert_eq!(
            decide(
                EjectPlan::Device,
                || panic!("media must not be tried"),
                || panic!("verb must not run")
            ),
            Step::Device
        );
    }

    /// Records the steps; fails at `fail_at` (1-based) when set.
    struct Fake {
        steps: Vec<&'static str>,
        fail_at: Option<usize>,
    }

    impl Fake {
        fn step(&mut self, name: &'static str) -> bool {
            self.steps.push(name);
            self.fail_at != Some(self.steps.len())
        }
    }

    impl MediaVolume for Fake {
        fn lock(&mut self) -> bool {
            self.step("lock")
        }
        fn dismount(&mut self) -> bool {
            self.step("dismount")
        }
        fn allow_removal(&mut self) -> bool {
            self.step("allow")
        }
        fn eject(&mut self) -> bool {
            self.step("eject")
        }
    }

    #[test]
    fn media_is_ejected_in_the_documented_order() {
        let mut fake = Fake {
            steps: vec![],
            fail_at: None,
        };
        assert!(eject_media_steps(&mut fake));
        assert_eq!(fake.steps, ["lock", "dismount", "allow", "eject"]);
    }

    #[test]
    fn a_failed_lock_stops_before_anything_is_dismounted() {
        let mut fake = Fake {
            steps: vec![],
            fail_at: Some(1),
        };
        assert!(!eject_media_steps(&mut fake));
        assert_eq!(fake.steps, ["lock"]);
    }

    #[test]
    fn only_drive_roots_and_never_the_system_drive() {
        assert_eq!(letter(Path::new(r"E:\")), Some('E'));
        assert_eq!(letter(Path::new("e:")), Some('E'));
        assert_eq!(letter(Path::new(r"E:\folder")), None);
        assert_eq!(letter(Path::new(r"\\server\share")), None);
        // The system drive is internal.
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(!is_ejectable(Path::new(&format!("{system}\\"))));
        assert!(!is_ejectable(Path::new(r"\\server\share")));
    }
}
