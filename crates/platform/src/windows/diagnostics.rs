// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a problem report says about the system (Settings > About > Report a problem), so a
//! reporter isn't asked the same questions again: the antivirus products, the file system filter
//! drivers that load where antivirus filters do, and the drive letters.
//!
//! - Read only, and only while a report is prepared (the user opened or refreshed it): never in
//!   the background or on a timer. Nothing is written or changed.
//! - Antivirus products come from the security center's public list (`IWSCProductList`, the one
//!   Windows Security shows): name and whether it is on. No product's own settings or exclusions
//!   are read, and nothing Arke does depends on which product it is.
//! - Filter drivers are the services under `HKLM\SYSTEM\CurrentControlSet\Services` whose load
//!   order group is "FSFilter Anti-Virus" or whose altitude is in that group's range
//!   (320000-329999): only their service names.
//! - Drives: no network drive or disc is touched (a server that doesn't answer would hold up the
//!   report, a disc would spin up); a network drive's provider comes from the connections Windows
//!   keeps. A removable drive without a medium shows no "insert a disk" prompt.

use std::path::Path;

use arke_core::wide;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BusTypeFileBackedVirtual, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::core::{Owned, PCWSTR};

use crate::types::{
    DriveKind, DriveReport, FilterDriver, ProductState, SecurityProduct, SecurityReport,
};

/// `GetDriveTypeW` results (WinBase.h).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// Where the services are.
const SERVICES: &str = r"SYSTEM\CurrentControlSet\Services";
/// The load order group of antivirus file system filters.
const ANTIVIRUS_GROUP: &str = "FSFilter Anti-Virus";
/// The altitudes Microsoft gives that group's filters.
const ANTIVIRUS_ALTITUDES: std::ops::RangeInclusive<u32> = 320_000..=329_999;
/// A service's `Start` value for "disabled".
const SERVICE_DISABLED: u32 = 4;
/// A service's `Type` values for a kernel driver and a file system driver (filter drivers are
/// one of these).
const DRIVER_TYPES: [u32; 2] = [1, 2];

/// The antivirus products and the filter drivers in the antivirus range. Background thread.
pub fn security() -> SecurityReport {
    SecurityReport {
        antivirus: antivirus_products(),
        filters: antivirus_filters(),
    }
}

/// The antivirus products the security center lists; `None` when it can't be asked (a server
/// edition has no security center, or its service isn't running).
fn antivirus_products() -> Option<Vec<SecurityProduct>> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::System::SecurityCenter::{
        IWSCProductList, WSC_SECURITY_PROVIDER_ANTIVIRUS, WSCProductList,
    };
    let _com = crate::windows::fileops::Com::init().ok()?;
    // SAFETY: COM is initialized on this thread until `_com` drops. The class is Windows' own
    // (wscapi.dll), not a third party's.
    let list: IWSCProductList =
        unsafe { CoCreateInstance(&WSCProductList, None, CLSCTX_INPROC_SERVER) }.ok()?;
    // SAFETY: as above; asks for the antivirus products only.
    unsafe { list.Initialize(WSC_SECURITY_PROVIDER_ANTIVIRUS) }.ok()?;
    // SAFETY: as above, after Initialize.
    let count = unsafe { list.Count() }.ok()?;
    let mut products = Vec::new();
    for index in 0..u32::try_from(count).unwrap_or(0) {
        // SAFETY: as above; index is below the count the list gave.
        let Ok(product) = (unsafe { list.get_Item(index) }) else {
            continue;
        };
        // SAFETY: as above; a product the list just gave.
        let name = unsafe { product.ProductName() }
            .map_or_else(|_| String::new(), |name| name.to_string().trim().to_owned());
        // SAFETY: as above.
        let state = unsafe { product.ProductState() }
            .map_or(ProductState::Unknown, |state| product_state(state.0));
        if !name.is_empty() {
            products.push(SecurityProduct { name, state });
        }
    }
    Some(products)
}

/// A `WSC_SECURITY_PRODUCT_STATE` value as a [`ProductState`].
fn product_state(value: i32) -> ProductState {
    match value {
        0 => ProductState::On,
        1 => ProductState::Off,
        2 => ProductState::Snoozed,
        3 => ProductState::Expired,
        _ => ProductState::Unknown,
    }
}

/// The driver services in the antivirus filters' group or altitude range, sorted by name.
fn antivirus_filters() -> Vec<FilterDriver> {
    let mut filters: Vec<FilterDriver> = super::reg_subkeys(HKEY_LOCAL_MACHINE, SERVICES)
        .into_iter()
        .filter_map(|name| {
            let key = format!(r"{SERVICES}\{name}");
            let kind = super::read_reg_dword(HKEY_LOCAL_MACHINE, &key, "Type")?;
            if !DRIVER_TYPES.contains(&kind) {
                return None;
            }
            let in_group = super::read_reg_string(HKEY_LOCAL_MACHINE, &key, "Group")
                .is_some_and(|group| group.trim().eq_ignore_ascii_case(ANTIVIRUS_GROUP));
            if !in_group && !altitudes(&key).iter().any(|a| in_antivirus_range(a)) {
                return None;
            }
            let disabled =
                super::read_reg_dword(HKEY_LOCAL_MACHINE, &key, "Start") == Some(SERVICE_DISABLED);
            Some(FilterDriver { name, disabled })
        })
        .collect();
    filters.sort_by_key(|f| f.name.to_lowercase());
    filters
}

/// The altitudes of a filter service's instances (`<key>\Instances\<instance>\Altitude`); empty
/// for a service that isn't a minifilter.
fn altitudes(key: &str) -> Vec<String> {
    let instances = format!(r"{key}\Instances");
    super::reg_subkeys(HKEY_LOCAL_MACHINE, &instances)
        .into_iter()
        .filter_map(|instance| {
            super::read_reg_string(
                HKEY_LOCAL_MACHINE,
                &format!(r"{instances}\{instance}"),
                "Altitude",
            )
        })
        .collect()
}

/// Whether an altitude as the registry holds it (`"328010"`, or with a fraction, `"321410.5"`)
/// is in the antivirus filters' range.
fn in_antivirus_range(altitude: &str) -> bool {
    altitude
        .trim()
        .split('.')
        .next()
        .and_then(|whole| whole.parse::<u32>().ok())
        .is_some_and(|whole| ANTIVIRUS_ALTITUDES.contains(&whole))
}

/// Every drive letter, A: to Z:, with what can be read without touching the network or a disc.
/// Background thread: a removable drive may take a moment to answer.
pub fn drives() -> Vec<DriveReport> {
    // SAFETY: no arguments; reads the current drive letter bitmask.
    let mask = unsafe { GetLogicalDrives() };
    let providers = super::net::drive_providers();
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let letter = char::from(b'A' + i);
            let provider = providers
                .iter()
                .find(|(l, _)| *l == letter)
                .map(|(_, p)| p.clone());
            drive(letter, provider)
        })
        .collect()
}

/// What `GetDriveTypeW` says of drive `letter` (`DRIVE_FIXED` is 3, `DRIVE_REMOTE` 4...). Only what
/// Windows has recorded, no network or disc is touched: also for the UI thread.
pub fn drive_type_of(letter: char) -> u32 {
    let root = wide(format!("{letter}:\\"));
    // SAFETY: root is a NUL-terminated "X:\" wide string; reads the recorded drive type only.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }
}

/// What the report says about drive `letter`.
fn drive(letter: char, provider: Option<String>) -> DriveReport {
    let root_text = format!("{letter}:\\");
    let root = wide(&root_text);
    // SAFETY: root is a NUL-terminated "X:\" wide string; reads the recorded drive type only.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    let mut report = DriveReport {
        letter,
        kind: DriveKind::Unknown,
        file_system: None,
        label: String::new(),
        dev_drive: false,
        locked: false,
        space: None,
        provider: None,
    };
    match drive_type {
        DRIVE_REMOTE => {
            report.kind = DriveKind::Network;
            report.provider = provider;
            return report;
        }
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK => {}
        // A disc drive, or a letter the system can't say what it is: not touched.
        _ => {
            report.kind = drive_kind(drive_type, false);
            return report;
        }
    }
    let virtual_disk = drive_type == DRIVE_FIXED
        && super::eject::open(&format!(r"\\.\{letter}:"))
            .and_then(|handle| super::eject::bus_type(&handle))
            .is_some_and(|bus| bus == BusTypeFileBackedVirtual);
    report.kind = drive_kind(drive_type, virtual_disk);
    report.locked = super::bitlocker::is_locked(Path::new(&root_text));
    if report.locked {
        return report;
    }
    without_disk_prompt(|| {
        if let Some((label, file_system)) = volume_names(&root) {
            report.dev_drive = file_system.eq_ignore_ascii_case("ReFS") && is_dev_drive(&root);
            report.label = label;
            report.file_system = Some(file_system);
            report.space = space(&root);
        }
    });
    report
}

/// The kind of a drive from its `GetDriveTypeW` type, and for a fixed one whether it is a
/// mounted virtual disk.
fn drive_kind(drive_type: u32, virtual_disk: bool) -> DriveKind {
    match drive_type {
        DRIVE_FIXED if virtual_disk => DriveKind::VirtualDisk,
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Network,
        DRIVE_CDROM => DriveKind::Optical,
        DRIVE_RAMDISK => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    }
}

/// Runs `f` with this thread's "insert a disk" prompts off, then puts the mode back.
fn without_disk_prompt(f: impl FnOnce()) {
    use windows::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SetThreadErrorMode, THREAD_ERROR_MODE,
    };
    let mut previous = THREAD_ERROR_MODE(0);
    // SAFETY: changes only this thread's error mode; previous is a valid out pointer.
    let changed =
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&raw mut previous)) }.is_ok();
    f();
    if changed {
        // Ignored: putting back the mode just read can't reasonably fail, and there is nothing
        // else to restore if it did.
        // SAFETY: restores the previous mode.
        let _ = unsafe { SetThreadErrorMode(previous, None) };
    }
}

/// The volume's label and file system name; `None` when it can't be read (no medium).
fn volume_names(root: &[u16]) -> Option<(String, String)> {
    let mut label = [0u16; 261];
    let mut system = [0u16; 261];
    // SAFETY: root is a NUL-terminated "X:\" wide string; the buffers are passed with their
    // lengths.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            Some(&mut label),
            None,
            None,
            None,
            Some(&mut system),
        )
    }
    .ok()?;
    let text = |buffer: &[u16]| {
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..len])
    };
    Some((text(&label), text(&system)))
}

/// Total and free bytes on the volume (free: what this user may still write).
fn space(root: &[u16]) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: root is a NUL-terminated "X:\" wide string; both out pointers are valid.
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(root.as_ptr()),
            Some(&raw mut free),
            Some(&raw mut total),
            None,
        )
    }
    .ok()?;
    (total > 0).then_some((total, free))
}

/// Whether the volume at `root` is a Dev Drive (`FSCTL_QUERY_PERSISTENT_VOLUME_STATE`, asked on
/// its root folder opened only to read attributes). `false` when it can't be told.
fn is_dev_drive(root: &[u16]) -> bool {
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        FILE_FS_PERSISTENT_VOLUME_INFORMATION, FSCTL_QUERY_PERSISTENT_VOLUME_STATE,
        PERSISTENT_VOLUME_STATE_DEV_VOLUME,
    };
    // SAFETY: root is NUL-terminated and outlives the call; a folder needs backup semantics to
    // be opened, and reading attributes needs no rights beyond listing it.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(root.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let Ok(handle) = handle else {
        return false;
    };
    // SAFETY: CreateFileW returned a new handle that only this function holds.
    let handle: Owned<HANDLE> = unsafe { Owned::new(handle) };
    let query = FILE_FS_PERSISTENT_VOLUME_INFORMATION {
        Version: 1,
        FlagMask: PERSISTENT_VOLUME_STATE_DEV_VOLUME,
        ..Default::default()
    };
    let mut answer = FILE_FS_PERSISTENT_VOLUME_INFORMATION::default();
    let size = u32::try_from(size_of::<FILE_FS_PERSISTENT_VOLUME_INFORMATION>()).unwrap_or(0);
    // SAFETY: the handle is open; the input and output are FILE_FS_PERSISTENT_VOLUME_INFORMATION
    // of the size passed; synchronous call.
    let asked = unsafe {
        DeviceIoControl(
            *handle,
            FSCTL_QUERY_PERSISTENT_VOLUME_STATE,
            Some((&raw const query).cast()),
            size,
            Some((&raw mut answer).cast()),
            size,
            None,
            None,
        )
    };
    asked.is_ok() && answer.VolumeFlags & PERSISTENT_VOLUME_STATE_DEV_VOLUME != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_states_follow_the_security_center() {
        assert_eq!(product_state(0), ProductState::On);
        assert_eq!(product_state(1), ProductState::Off);
        assert_eq!(product_state(2), ProductState::Snoozed);
        assert_eq!(product_state(3), ProductState::Expired);
        assert_eq!(product_state(7), ProductState::Unknown);
    }

    /// The antivirus group's range, whole or with a fraction; nothing next to it.
    #[test]
    fn the_antivirus_range_is_320000_to_329999() {
        assert!(in_antivirus_range("320000"));
        assert!(in_antivirus_range("328010"));
        assert!(in_antivirus_range(" 329999.5 "));
        assert!(!in_antivirus_range("319999"));
        assert!(!in_antivirus_range("330000"));
        assert!(!in_antivirus_range("389998.99"));
        assert!(!in_antivirus_range(""));
        assert!(!in_antivirus_range("high"));
    }

    #[test]
    fn drive_kinds_follow_the_drive_type() {
        assert_eq!(drive_kind(DRIVE_FIXED, false), DriveKind::Fixed);
        assert_eq!(drive_kind(DRIVE_FIXED, true), DriveKind::VirtualDisk);
        assert_eq!(drive_kind(DRIVE_REMOVABLE, false), DriveKind::Removable);
        assert_eq!(drive_kind(DRIVE_REMOTE, false), DriveKind::Network);
        assert_eq!(drive_kind(DRIVE_CDROM, false), DriveKind::Optical);
        assert_eq!(drive_kind(DRIVE_RAMDISK, false), DriveKind::RamDisk);
        assert_eq!(drive_kind(0, false), DriveKind::Unknown);
    }

    /// The system drive is listed as a disk, with its file system and space; only reads.
    #[test]
    fn the_system_drive_is_listed() {
        let Some(letter) = std::env::var("SystemDrive")
            .ok()
            .and_then(|d| d.chars().next())
        else {
            return;
        };
        let drive = drives()
            .into_iter()
            .find(|d| d.letter == letter.to_ascii_uppercase())
            .expect("the system drive");
        assert!(matches!(
            drive.kind,
            DriveKind::Fixed | DriveKind::VirtualDisk
        ));
        assert!(drive.file_system.is_some());
        assert!(drive.space.is_some_and(|(total, free)| total >= free));
    }
}
