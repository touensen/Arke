// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Recycle Bin contents.
//!
//! Read straight from the bins' `$I` records: each holds the item's original path, deletion time
//! and size (a folder's is the sum of its files, written when it was deleted), so a listing is one
//! directory listing per bin plus one small read per item. Nothing walks into a folder, opens an
//! item, or asks a property handler, which is what made the shell's listing slow on a big bin
//! (#660). The items come a batch at a time, so the page shows the first ones at once. The shell
//! (`FOLDERID_RecycleBinFolder`) is the fallback when the user's bin folders can't be named. Read
//! only; restore and purge live in `windows/fileops.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{FILETIME, PROPERTYKEY};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_RecycleBinFolder, IEnumShellItems, IShellItem, IShellItem2,
    KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_NORMALDISPLAY,
};
use windows::core::{GUID, Interface};

use crate::types::RecycledItem;
use crate::windows::fileops::{Com, in_recycle_bin};

/// Recycle Bin properties `System.Recycle.DeletedFrom` and `System.Recycle.DateDeleted`.
const RECYCLE: GUID = GUID::from_u128(0x9B17_4B33_40FF_11D2_A27E_00C0_4FC3_0871);
const DELETED_FROM: PROPERTYKEY = PROPERTYKEY {
    fmtid: RECYCLE,
    pid: 2,
};
const DATE_DELETED: PROPERTYKEY = PROPERTYKEY {
    fmtid: RECYCLE,
    pid: 3,
};
/// `System.Size`
const SIZE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xB725_F130_47EF_101A_A5F1_0260_8C9E_EBAC),
    pid: 12,
};

/// Whether items deleted from `path` can go to the Recycle Bin: not on network shares (`\\server`,
/// mapped drives, WSL) nor on removable or optical drives, where Windows deletes permanently.
/// `GetDriveTypeW` reads local mount info only, so this never waits on the network.
pub fn has_recycle_bin(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    // GetDriveTypeW results (WinBase.h).
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;
    let letter = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return false,
            // Device paths and the like: let the copy engine decide.
            _ => return true,
        },
        _ => return true,
    };
    let root = windows::core::HSTRING::from(format!(r"{}:\", char::from(letter)));
    // SAFETY: root is a NUL-terminated wide string that outlives the call.
    let kind = unsafe { GetDriveTypeW(&root) };
    if matches!(
        kind,
        DRIVE_REMOTE | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
    ) {
        return false;
    }
    // A subst drive reports the type of the drive under it, but Windows keeps no bin for it.
    // Nor does a drive where the user (or a policy) turned the Recycle Bin off.
    let subst = crate::windows::dos_device(char::from(letter)).is_some_and(|d| is_subst_target(&d));
    !subst && !crate::windows::fast_recycle::recycling_off(Path::new(&root.to_os_string()))
}

/// A `subst` drive's device is `\??\` plus its folder, where a real volume's is
/// `\Device\HarddiskVolume3`.
fn is_subst_target(device: &str) -> bool {
    device.starts_with(r"\??\")
}

/// Items handed to the caller at a time while listing.
const CHUNK: usize = 64;

/// Lists the Recycle Bin across all drives. Call from a background thread.
pub fn list() -> Result<Vec<RecycledItem>, crate::error::PlatformError> {
    let mut all = Vec::new();
    list_each(&mut |items| {
        all.extend(items);
        true
    })?;
    Ok(all)
}

/// Lists the Recycle Bin across all drives, handing `found` the items a few at a time as they are
/// read; `found` returns `false` to stop there. Returns how many records couldn't be read. Call
/// from a background thread.
pub fn list_each(
    found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
) -> Result<usize, crate::error::PlatformError> {
    let Some(sid) = crate::windows::fast_recycle::user_sid() else {
        log::warn!("recycle bin: the user's SID is unknown, listing through the shell");
        return shell_list(found).map(|()| 0);
    };
    let mut unreadable = 0;
    for root in bin_drives() {
        let bin = root.join("$Recycle.Bin");
        // NTFS keeps a folder per user; exFAT and FAT drives keep the items in the bin itself
        // (#330).
        let mine = bin.join(&sid);
        let dir = if mine.is_dir() { mine } else { bin };
        if !list_bin(&dir, &mut unreadable, found) {
            break;
        }
    }
    Ok(unreadable)
}

/// The folders to watch to hear of every change to the Recycle Bin, one per drive whose bin
/// Windows shows, asked again each time the bin is listed: the user's bin folder
/// (`X:\$Recycle.Bin\<SID>`, or the bin itself on FAT) once it exists, else the bin folder, else the
/// drive's root, where the bin folder shows up with the first delete on that drive. The folders
/// are hidden system folders: the watch hears them all the same. Call from a background thread.
pub fn watch_dirs() -> Vec<PathBuf> {
    let sid = crate::windows::fast_recycle::user_sid();
    bin_drives()
        .into_iter()
        .map(|root| {
            let bin = root.join("$Recycle.Bin");
            if let Some(mine) = sid.as_ref().map(|sid| bin.join(sid))
                && mine.is_dir()
            {
                mine
            } else if bin.is_dir() {
                bin
            } else {
                root
            }
        })
        .collect()
}

/// Whether the Recycle Bin has an item on any drive. Call from a background thread.
pub fn holds_any() -> bool {
    watch_dirs().iter().any(|dir| holds_item(dir))
}

/// Whether the bin folder `dir` has an item: a `$I` record with its `$R` item, as [`list_bin`]
/// lists. Reads the folder only up to the first. A drive's root, which stands for a bin that isn't
/// there yet, has none.
fn holds_item(dir: &Path) -> bool {
    if dir.parent().is_none() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("$I"))
            .is_some_and(|tag| {
                std::fs::symlink_metadata(arke_core::path::verbatim(&dir.join(format!("$R{tag}"))))
                    .is_ok()
            })
    })
}

/// The roots of the drives whose bins Windows shows: local fixed drives, but not `subst` ones
/// (one on a drive's root would show that drive's bin twice). Network, removable and optical
/// drives keep no bin.
fn bin_drives() -> Vec<PathBuf> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    // GetDriveTypeW result (WinBase.h).
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: only reads which drive letters exist.
    let mask = unsafe { GetLogicalDrives() };
    crate::windows::devnotify::letters(mask)
        .filter(|&letter| {
            let root = windows::core::HSTRING::from(format!(r"{letter}:\"));
            // SAFETY: root is a NUL-terminated wide string that outlives the call, which reads
            // local mount info only (never waits on a network).
            let fixed = unsafe { GetDriveTypeW(&root) } == DRIVE_FIXED;
            fixed && !crate::windows::dos_device(letter).is_some_and(|d| is_subst_target(&d))
        })
        .map(|letter| PathBuf::from(format!(r"{letter}:\")))
        .collect()
}

/// Lists one bin folder (`X:\$Recycle.Bin\<SID>`, or `X:\$Recycle.Bin` on FAT) into `found`;
/// `false` once `found` asked to stop. A folder that can't be listed has nothing to show.
///
/// One directory listing gives every `$I` record and whether each `$R` item is a folder; then
/// each record is read (a few hundred bytes). A record without its `$R` item (half written or
/// half deleted) is left out, as Windows leaves it out. One that has its item but can't be read is
/// added to `unreadable`.
pub(crate) fn list_bin(
    dir: &Path,
    unreadable: &mut usize,
    found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    // `$R` items by the part of the name they share with their `$I` record, and whether each is
    // a folder: the listing has the kind, so nothing is looked up per item. A deleted link is not
    // a folder, as before.
    let mut data: HashMap<String, bool> = HashMap::new();
    let mut records: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let (Ok(name), Ok(kind)) = (entry.file_name().into_string(), entry.file_type()) else {
            continue;
        };
        if let Some(tag) = name.strip_prefix("$R") {
            data.insert(tag.to_owned(), kind.is_dir());
        } else if name.starts_with("$I") && kind.is_file() {
            records.push(name);
        }
    }
    let mut batch = Vec::with_capacity(CHUNK.min(records.len()));
    let mut bad = 0usize;
    for record in &records {
        let tag = &record[2..];
        let Some(&is_dir) = data.get(tag) else {
            continue;
        };
        // `\\?\`, so a name with a trailing period or space is found too.
        let read = std::fs::read(arke_core::path::verbatim(&dir.join(record)));
        // Gone since the folder was listed (restored or emptied meanwhile): no longer in the bin.
        if matches!(&read, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        let now = dir.join(format!("$R{tag}")).to_string_lossy().into_owned();
        let Some(item) = read
            .ok()
            .and_then(|bytes| item_from_record(&bytes, now, is_dir))
        else {
            bad += 1;
            continue;
        };
        batch.push(item);
        if batch.len() >= CHUNK && !found(std::mem::take(&mut batch)) {
            return false;
        }
    }
    if bad > 0 {
        *unreadable += bad;
        log::warn!("recycle bin: {bad} of {} records unreadable", records.len());
    }
    batch.is_empty() || found(batch)
}

/// The item a `$I` record describes, `now` being its `$R` item. `None` if the record isn't one
/// of the versions Windows writes (1: Vista to 8.1, the path in a fixed `MAX_PATH` field; 2:
/// Windows 10 and later, the path's length and then the path) or is cut short.
pub(crate) fn item_from_record(bytes: &[u8], now: String, is_dir: bool) -> Option<RecycledItem> {
    use crate::windows::fast_recycle::{HEAD_LEN, head};
    // Version 1's path field: MAX_PATH UTF-16 units.
    const V1_PATH_BYTES: usize = 520;
    let head = head(bytes)?;
    let path = match head.version {
        1 => bytes.get(HEAD_LEN..bytes.len().min(HEAD_LEN + V1_PATH_BYTES))?,
        2 => {
            let len = u32::from_le_bytes(bytes.get(HEAD_LEN..HEAD_LEN + 4)?.try_into().ok()?);
            let start = HEAD_LEN + 4;
            bytes.get(start..bytes.len().min(start + 2 * len as usize))?
        }
        _ => return None,
    };
    let units: Vec<u16> = path
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&unit| unit != 0)
        .collect();
    // A name that isn't valid Unicode couldn't be put back under it: left out, as the shell's
    // listing left it out.
    let original = PathBuf::from(String::from_utf16(&units).ok()?);
    let name = original.file_name()?.to_str()?.to_owned();
    let from = original.parent()?.to_path_buf();
    Some(RecycledItem {
        now,
        name,
        from,
        deleted: u64::try_from(head.deleted).ok().and_then(time_from_ticks),
        size: head.size,
        is_dir,
    })
}

/// Through the shell, for when the bin folders can't be named. Slower: the shell reads each item's
/// properties.
fn shell_list(
    found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
) -> Result<(), crate::error::PlatformError> {
    let _com = Com::init()?;
    // Every call below runs on this thread, where COM is initialized, on interfaces freshly
    // obtained here.
    // SAFETY: as above.
    let bin: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None) }?;
    // An empty bin may fail to bind an enumerator rather than return an empty one.
    // SAFETY: as above.
    let Ok(items) = (unsafe { bin.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) })
    else {
        return Ok(());
    };
    let mut batch = Vec::with_capacity(CHUNK);
    loop {
        let mut slot = [None];
        let mut fetched = 0u32;
        // SAFETY: as above; slot has room for the one item asked for.
        let next = unsafe { items.Next(&mut slot, Some(&raw mut fetched)) };
        if next.is_err() || fetched == 0 {
            break;
        }
        let Some(item) = slot[0].take() else {
            break;
        };
        // SAFETY: as above; `item` was obtained on this thread.
        if let Some(entry) = unsafe { describe(&item) } {
            batch.push(entry);
        }
        if batch.len() >= CHUNK && !found(std::mem::take(&mut batch)) {
            return Ok(());
        }
    }
    if !batch.is_empty() {
        found(batch);
    }
    Ok(())
}

/// Name, original location, deletion time and size of one item. Items without an original
/// location (not actually recycled) are skipped.
///
/// # Safety
/// COM must be initialized on this thread and `item` obtained on it.
unsafe fn describe(item: &IShellItem) -> Option<RecycledItem> {
    // SAFETY: guaranteed by the caller, see `# Safety`.
    let now = unsafe { name(item, SIGDN_DESKTOPABSOLUTEPARSING) }?;
    if !in_recycle_bin(Path::new(&now)) {
        return None;
    }
    // SAFETY: as above.
    let display = unsafe { name(item, SIGDN_NORMALDISPLAY) }?;
    let details: IShellItem2 = item.cast().ok()?;
    // SAFETY: a COM call on `item`'s IShellItem2, on the caller's thread.
    let from = unsafe { details.GetString(&DELETED_FROM) }
        .ok()
        .and_then(|p| {
            // SAFETY: a NUL-terminated string the call allocated.
            let text = unsafe { p.to_string() }.ok();
            // SAFETY: allocated with CoTaskMemAlloc for this caller, not used after this.
            unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
            text
        })?;
    // SAFETY: as above.
    let deleted = unsafe { details.GetFileTime(&DATE_DELETED) }
        .ok()
        .and_then(system_time);
    // SAFETY: as above.
    let size = unsafe { details.GetUInt64(&SIZE) }.unwrap_or(0);
    // Stat only the item itself, never walk into it. `\\?\`, so a name with a trailing
    // period or space is found too.
    let is_dir = std::fs::symlink_metadata(arke_core::path::verbatim(Path::new(&now)))
        .is_ok_and(|m| m.is_dir());
    // In the bin the display name is the full original path; keep the last component.
    let display = Path::new(&display)
        .file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| display.clone(), str::to_owned);
    Some(RecycledItem {
        name: full_name(display, Path::new(&now), is_dir),
        now,
        from: PathBuf::from(from),
        deleted,
        size,
        is_dir,
    })
}

/// # Safety
/// Same as [`describe`].
unsafe fn name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: guaranteed by the caller, see `# Safety`.
    let p = unsafe { item.GetDisplayName(kind) }.ok()?;
    // SAFETY: a NUL-terminated string the call allocated.
    let text = unsafe { p.to_string() }.ok();
    // SAFETY: allocated with CoTaskMemAlloc for this caller; copied above and not used after
    // this.
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    text
}

/// With "Hide extensions" on, the display name lacks the extension. The `$R` file still has
/// it, so restore it to get the original file name.
fn full_name(display: String, now: &Path, is_dir: bool) -> String {
    if is_dir {
        return display;
    }
    let Some(ext) = now.extension().and_then(|e| e.to_str()) else {
        return display;
    };
    let suffix = format!(".{}", ext.to_lowercase());
    if display.to_lowercase().ends_with(&suffix) {
        display
    } else {
        format!("{display}.{ext}")
    }
}

/// FILETIME (100 ns ticks since 1601, UTC) to `SystemTime`.
fn system_time(ft: FILETIME) -> Option<SystemTime> {
    time_from_ticks((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime))
}

/// 100 ns ticks since 1601 (UTC) to `SystemTime`; before 1970 counts as unknown.
fn time_from_ticks(ticks: u64) -> Option<SystemTime> {
    arke_core::time::system_time_from_filetime(ticks).filter(|t| *t >= UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_subst_drive_is_told_from_a_volume() {
        assert!(is_subst_target(r"\??\C:\Users\me\Projects"));
        assert!(!is_subst_target(r"\Device\HarddiskVolume3"));
        assert!(!is_subst_target(
            r"\Device\LanmanRedirector\;Z:0000\server\share"
        ));
    }

    #[test]
    fn network_paths_have_no_recycle_bin() {
        assert!(!has_recycle_bin(Path::new(r"\\localhost\C$\Users")));
        assert!(!has_recycle_bin(Path::new(r"\\wsl.localhost\Ubuntu\home")));
        assert!(!has_recycle_bin(Path::new(r"\\?\UNC\server\share\x")));
        // The system drive is a fixed disk.
        let temp = crate::windows::long_temp_dir();
        assert!(has_recycle_bin(&temp), "{}", temp.display());
        assert!(has_recycle_bin(&arke_core::path::verbatim(&temp)));
        // Relative paths: the copy engine decides.
        assert!(has_recycle_bin(Path::new("relative.txt")));
    }

    #[test]
    fn hidden_extensions_are_put_back() {
        let now = Path::new("C:/$Recycle.Bin/S-1-5-21/$RAB12CD.txt");
        assert_eq!(full_name("notes".into(), now, false), "notes.txt");
        assert_eq!(full_name("notes.TXT".into(), now, false), "notes.TXT");
        // A dot in a folder name is not an extension.
        let dir = Path::new("C:/$Recycle.Bin/S-1-5-21/$RAB12CD.d");
        assert_eq!(full_name("conf.d".into(), dir, true), "conf.d");
        let bare = Path::new("C:/$Recycle.Bin/S-1-5-21/$RAB12CD");
        assert_eq!(full_name("Makefile".into(), bare, false), "Makefile");
    }

    /// 2023-11-14 22:13:20 UTC as FILETIME ticks.
    const TICKS: i64 = 116_444_736_000_000_000 + 1_700_000_000 * 10_000_000;

    /// A version 1 record (Vista to 8.1): the path in a fixed field of MAX_PATH units.
    fn v1_record(size: u64, deleted: i64, path: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&1i64.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&deleted.to_le_bytes());
        let mut units: Vec<u16> = path.encode_utf16().collect();
        units.resize(260, 0);
        for unit in units {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn records_of_both_versions_are_read() {
        use crate::windows::fast_recycle::encode;
        let when = Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        let v2 = encode(2, 42, TICKS, Path::new(r"C:\Users\me\Videos\big folder"));
        let item = item_from_record(&v2, r"C:\$Recycle.Bin\S-1-5\$RAB12CD".into(), true);
        assert_eq!(
            item,
            Some(RecycledItem {
                now: r"C:\$Recycle.Bin\S-1-5\$RAB12CD".into(),
                name: "big folder".into(),
                from: PathBuf::from(r"C:\Users\me\Videos"),
                deleted: when,
                size: 42,
                is_dir: true,
            })
        );
        let v1 = v1_record(7, TICKS, r"D:\old\notes.txt");
        let item = item_from_record(&v1, r"D:\$Recycle.Bin\S-1-5\$RXY.txt".into(), false)
            .expect("a version 1 record");
        assert_eq!(
            (
                item.name.as_str(),
                item.from.as_path(),
                item.size,
                item.deleted
            ),
            ("notes.txt", Path::new(r"D:\old"), 7, when)
        );
        // Cut short, another version, or no name: left out.
        assert_eq!(item_from_record(&v2[..20], String::new(), false), None);
        let v9 = encode(9, 1, TICKS, Path::new(r"C:\x.txt"));
        assert_eq!(item_from_record(&v9, String::new(), false), None);
        let root = encode(2, 1, TICKS, Path::new(r"C:\"));
        assert_eq!(item_from_record(&root, String::new(), false), None);
    }

    /// A bin folder made in a temp folder (the real bin is never touched): every record with its
    /// item is listed, a few at a time, with folders told from files by the listing; a record
    /// without its item, or an item without its record, is not. Stopping stops.
    #[test]
    fn a_bin_folder_is_listed_from_its_records_in_batches() {
        use crate::windows::fast_recycle::encode;
        let temp = crate::windows::long_tempdir("arke-test-binlist-");
        let dir = temp.path();
        let total = CHUNK * 2 + 5;
        for ix in 0..total {
            let tag = format!("{ix:06}");
            let original = format!(r"C:\from\item {ix}");
            std::fs::write(
                dir.join(format!("$I{tag}")),
                encode(2, ix as u64, TICKS, Path::new(&original)),
            )
            .unwrap();
            // Every third item is a folder: its size is in the record, nothing walks it.
            if ix % 3 == 0 {
                std::fs::create_dir(dir.join(format!("$R{tag}"))).unwrap();
                std::fs::write(dir.join(format!("$R{tag}")).join("inside.bin"), "x").unwrap();
            } else {
                std::fs::write(dir.join(format!("$R{tag}")), "x").unwrap();
            }
        }
        let orphan = encode(2, 1, TICKS, Path::new(r"C:\from\orphan.txt"));
        std::fs::write(dir.join("$IORPHAN.txt"), orphan).unwrap();
        std::fs::write(dir.join("$RNORECORD.txt"), "x").unwrap();

        let mut batches = Vec::new();
        let mut unreadable = 0;
        assert!(list_bin(dir, &mut unreadable, &mut |items| {
            batches.push(items);
            true
        }));
        assert_eq!(unreadable, 0, "an orphan record is not an unreadable one");
        assert!(batches.iter().all(|b| !b.is_empty() && b.len() <= CHUNK));
        let mut items: Vec<RecycledItem> = batches.into_iter().flatten().collect();
        items.sort_by_key(|item| item.size);
        assert_eq!(
            items.len(),
            total,
            "neither the orphan nor the item without record"
        );
        for (ix, item) in items.iter().enumerate() {
            assert_eq!(item.name, format!("item {ix}"));
            assert_eq!(item.from, Path::new(r"C:\from"));
            assert_eq!(item.is_dir, ix % 3 == 0, "{}", item.name);
            let now = dir.join(format!("$R{ix:06}"));
            assert_eq!(Path::new(&item.now), now);
        }

        assert!(holds_item(dir));
        let odd = crate::windows::long_tempdir("arke-test-binodd-");
        for name in ["$IORPHAN.txt", "$RNORECORD.txt"] {
            assert!(!holds_item(odd.path()), "what isn't listed doesn't count");
            std::fs::copy(dir.join(name), odd.path().join(name)).unwrap();
        }
        assert!(!holds_item(odd.path()));
        assert!(!holds_item(&dir.join("missing")));

        // Asked to stop after the first batch: no more come.
        let mut calls = 0;
        assert!(!list_bin(dir, &mut unreadable, &mut |_| {
            calls += 1;
            false
        }));
        assert_eq!(calls, 1);
        // A folder that isn't there has nothing to list.
        let mut listed = 0;
        assert!(list_bin(
            &dir.join("missing"),
            &mut unreadable,
            &mut |items| {
                listed += items.len();
                true
            }
        ));
        assert_eq!(listed, 0);

        // A record cut short, with its item there, is counted.
        std::fs::write(odd.path().join("$ISHORT.txt"), [2, 0, 0]).unwrap();
        std::fs::write(odd.path().join("$RSHORT.txt"), "x").unwrap();
        assert!(list_bin(odd.path(), &mut unreadable, &mut |items| {
            listed += items.len();
            true
        }));
        assert_eq!((listed, unreadable), (0, 1));
    }

    #[test]
    fn filetime_conversion() {
        // 2023-11-14 22:13:20 UTC
        let ticks = 116_444_736_000_000_000u64 + 1_700_000_000 * 10_000_000;
        let ft = FILETIME {
            dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        assert_eq!(
            system_time(ft),
            Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        // Zero (1601) means no value.
        assert_eq!(system_time(FILETIME::default()), None);
    }
}
