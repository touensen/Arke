// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Per-item cloud sync state from the Cloud Files API (OneDrive, Dropbox, iCloud and any other
//! provider built on it).
//!
//! - Sync root: `CfGetSyncRootInfoByPath` on the folder, which also finds roots that aren't listed
//!   in the sidebar (a provider that didn't register with `StorageProviderSyncRootManager`).
//! - In sync or not: `CfGetPlaceholderInfo` on a handle opened for attributes only, with
//!   `FILE_FLAG_OPEN_REPARSE_POINT`, so the cloud filter never hydrates anything. Only local
//!   placeholders are opened; online-only items are left alone.
//!
//! One `CreateFileW` and one call per item: a 10,000-item OneDrive folder takes a fraction of a
//! second on a background thread, and the explorer caches the result per folder.

use std::path::Path;
use std::sync::Arc;

use arke_core::entry::CloudSync;
use windows::Win32::Foundation::ERROR_MORE_DATA;
use windows::Win32::Storage::CloudFilters::{
    CF_IN_SYNC_STATE_NOT_IN_SYNC, CF_PLACEHOLDER_BASIC_INFO, CF_PLACEHOLDER_INFO_BASIC,
    CF_SYNC_ROOT_BASIC_INFO, CF_SYNC_ROOT_INFO_BASIC, CF_SYNC_ROOT_INFO_STANDARD,
    CF_SYNC_ROOT_STANDARD_INFO, CfGetPlaceholderInfo, CfGetSyncRootInfoByPath,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::core::{HSTRING, Owned, PCWSTR};

use crate::types::CloudScan;
use crate::windows::dll::system_dll;
use crate::windows::long_path::shell_form;

/// The Cloud Files API. A Windows without it (a stripped install) has no cloud status: every
/// function here answers as if nothing were in the cloud, before anything calls into the DLL.
const CLDAPI: &str = "cldapi.dll";

/// Whether the Cloud Files API is there to call.
pub fn available() -> bool {
    system_dll(CLDAPI)
}

/// Most items read per folder; past that the rest show their attribute state only.
const MAX_ITEMS: usize = 20_000;

/// Whether `dir` is inside a Cloud Files sync root.
pub(crate) fn in_sync_root(dir: &Path) -> bool {
    if !available() {
        return false;
    }
    let wide = HSTRING::from(shell_form(dir).as_os_str());
    let mut info = CF_SYNC_ROOT_BASIC_INFO::default();
    let size = size_of::<CF_SYNC_ROOT_BASIC_INFO>() as u32;
    // SAFETY: `info` is a valid buffer of `size` bytes for the duration of the call.
    let result = unsafe {
        CfGetSyncRootInfoByPath(
            &wide,
            CF_SYNC_ROOT_INFO_BASIC,
            std::ptr::from_mut(&mut info).cast(),
            size,
            None,
        )
    };
    result.is_ok() || result.is_err_and(|e| e.code() == ERROR_MORE_DATA.to_hresult())
}

/// The name of the sync client whose root `dir` is in and the root's population policy
/// (`CF_POPULATION_POLICY_PRIMARY`: 2 the cloud filter asks the client when a folder is listed, 3
/// it never does), for the log. Reads the registration only.
pub(crate) fn sync_root_provider(dir: &Path) -> Option<(String, u16)> {
    if !available() {
        return None;
    }
    let wide = HSTRING::from(shell_form(dir).as_os_str());
    // Room for the fixed part and the largest sync root identity (64 KB).
    let mut buffer = vec![0_u64; (size_of::<CF_SYNC_ROOT_STANDARD_INFO>() + 65_536) / 8 + 1];
    let len = u32::try_from(std::mem::size_of_val(buffer.as_slice())).ok()?;
    // SAFETY: `buffer` is u64-aligned (enough for CF_SYNC_ROOT_STANDARD_INFO) and `len` bytes long.
    unsafe {
        CfGetSyncRootInfoByPath(
            &wide,
            CF_SYNC_ROOT_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            len,
            None,
        )
    }
    .ok()?;
    // SAFETY: the call succeeded, so the buffer starts with a CF_SYNC_ROOT_STANDARD_INFO.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_SYNC_ROOT_STANDARD_INFO>() };
    let name = &info.ProviderName;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some((
        String::from_utf16_lossy(&name[..end]),
        info.PopulationPolicy.Primary.0,
    ))
}

/// Whether the placeholder at `path` is marked not in sync. `None` if it can't be opened or isn't
/// a placeholder.
fn not_in_sync(path: &Path, buffer: &mut [u64]) -> Option<bool> {
    if !available() {
        return None;
    }
    let wide = HSTRING::from(arke_core::path::verbatim(path).as_os_str());
    // SAFETY: plain CreateFileW with a NUL-terminated path.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .ok()?;
    // SAFETY: CreateFileW returned a new handle that only this function holds.
    let handle = unsafe { Owned::new(handle) };
    let len = std::mem::size_of_val(buffer) as u32;
    // SAFETY: `buffer` is u64-aligned (enough for CF_PLACEHOLDER_BASIC_INFO) and `len` bytes long.
    let result = unsafe {
        CfGetPlaceholderInfo(
            *handle,
            CF_PLACEHOLDER_INFO_BASIC,
            buffer.as_mut_ptr().cast(),
            len,
            None,
        )
    };
    drop(handle);
    // The fixed part is filled even when the file identity didn't fit.
    if result.is_err_and(|e| e.code() != ERROR_MORE_DATA.to_hresult()) {
        return None;
    }
    // SAFETY: the call succeeded, so the buffer starts with a CF_PLACEHOLDER_BASIC_INFO.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_BASIC_INFO>() };
    Some(info.InSyncState == CF_IN_SYNC_STATE_NOT_IN_SYNC)
}

/// See the app's `Shell::cloud_scan`.
pub fn scan(dir: &Path, items: &[Arc<str>]) -> CloudScan {
    if !available() || !in_sync_root(dir) {
        return CloudScan::default();
    }
    log_placeholder_mode();
    // Room for the fixed part and the largest file identity (4 KB).
    let mut buffer = vec![0_u64; 4096 / 8 + 8];
    let syncing = items
        .iter()
        .take(MAX_ITEMS)
        .filter(|name| not_in_sync(&dir.join(&***name), &mut buffer) == Some(true))
        .cloned()
        .collect();
    CloudScan {
        sync_root: true,
        syncing,
        not_synced: Vec::new(),
    }
}

/// See the app's `Shell::cloud_verify`: asks each item itself whether it is a placeholder
/// (`CfGetPlaceholderInfo` on a handle opened for attributes only, nothing is downloaded), since
/// the attributes a listing gave can say it isn't when it is (#319).
pub fn verify(dir: &Path, plain: Vec<Arc<str>>) -> (Vec<Arc<str>>, Vec<Arc<str>>) {
    if !available() {
        return (plain, Vec::new());
    }
    let mut buffer = vec![0_u64; 4096 / 8 + 8];
    let (mut not_synced, mut syncing) = (Vec::new(), Vec::new());
    for (i, name) in plain.into_iter().enumerate() {
        // Past the limit, as before: the attributes have it.
        let state = if i < MAX_ITEMS {
            not_in_sync(&dir.join(&*name), &mut buffer)
        } else {
            None
        };
        match state {
            // Not a placeholder (or it can't be asked): not synced, as the attributes said.
            None => not_synced.push(name),
            Some(true) => syncing.push(name),
            // A placeholder in sync: nothing to show but its cloud state.
            Some(false) => {}
        }
    }
    (not_synced, syncing)
}

/// What a `System.StorageProviderState` value says of an item beyond its attributes: what File
/// Explorer draws its mark from. Windows doesn't document the values; these were measured on a
/// real OneDrive (Windows 11, December 2026):
///
/// | value | file | folder |
/// |---|---|---|
/// | 1 | online-only | holds something online-only, however much else is here |
/// | 2 | on this PC | all of it is |
/// | 3 | always kept here | so is the folder |
/// | 4 | waiting to upload, or uploading | new, not uploaded yet |
/// | 6 | downloading | (1 meanwhile) |
/// | 9 | left out of the sync (`.tmp`, `~$` names) | left out of the sync (Synology Drive, #2834) |
/// | 10 | | holds something uploading |
///
/// A value not listed, or a failed read, changes nothing (#619).
const fn provider_sync(state: u32, folder: bool) -> Option<CloudSync> {
    match (state, folder) {
        // A file says by its attributes that it is online-only.
        (1, true) => Some(CloudSync::OnlineOnly),
        (4, _) | (6, false) | (10, true) => Some(CloudSync::Syncing),
        (9, _) => Some(CloudSync::Excluded),
        _ => None,
    }
}

/// `System.StorageProviderState` of the item at `path`, through the shell's property store. COM
/// must be initialized on this thread.
fn provider_state(path: &Path) -> Option<u32> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_StorageProviderState;
    use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};

    let wide = HSTRING::from(shell_form(path).as_os_str());
    // SAFETY: `wide` is a NUL-terminated string that outlives the call; COM is initialized here.
    let item: IShellItem2 =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.ok()?;
    // SAFETY: a COM call on an interface just obtained on this thread; the key outlives it.
    unsafe { item.GetUInt32(&PKEY_StorageProviderState) }.ok()
}

/// See the app's `Shell::cloud_item_states`. Only `items` whose state their attributes don't tell
/// are returned; one that can't be read is left out, so a failed read never changes what is shown.
pub fn item_states(dir: &Path, items: &[(Arc<str>, bool)]) -> Vec<(Arc<str>, CloudSync)> {
    if items.is_empty() || !available() || !in_sync_root(dir) {
        return Vec::new();
    }
    let Ok(_com) = crate::windows::fileops::Com::init() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|(name, folder)| {
            let state = provider_state(&dir.join(&**name))?;
            Some((Arc::clone(name), provider_sync(state, *folder)?))
        })
        .collect()
}

/// Logs this process's placeholder compatibility mode once (0 the application default, 1
/// placeholders disguised as plain files, 2 exposed), the first time a sync root is scanned: a
/// disguised placeholder lists without its reparse point attribute (#319).
fn log_placeholder_mode() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        // SAFETY: ntdll is always loaded; the name is a NUL-terminated literal.
        let ntdll = unsafe { GetModuleHandleW(windows::core::w!("ntdll.dll")) }.ok();
        let query = ntdll.and_then(|ntdll| {
            // SAFETY: ntdll is loaded; the name is a NUL-terminated literal.
            unsafe {
                GetProcAddress(
                    ntdll,
                    windows::core::s!("RtlQueryProcessPlaceholderCompatibilityMode"),
                )
            }
        });
        let mode = query.map(|query| {
            // SAFETY: the function takes nothing and returns a CHAR.
            let query = unsafe {
                std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn() -> i8,
                >(query)
            };
            // SAFETY: only called when this Windows has it (1803 and later); no arguments.
            unsafe { query() }
        });
        log::info!("placeholder compatibility mode of this process: {mode:?}");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain file in a plain folder is no placeholder: it stays not synced.
    #[test]
    fn plain_files_stay_not_synced_when_verified() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        let (not_synced, syncing) = verify(&dir, vec![Arc::from("a.txt"), Arc::from("gone.txt")]);
        assert_eq!(
            not_synced,
            [Arc::<str>::from("a.txt"), Arc::from("gone.txt")]
        );
        assert!(syncing.is_empty());
    }

    /// The measured values: arrows while something moves, a cloud on a folder that holds something
    /// online-only; what the attributes tell already, and anything unknown, changes nothing.
    #[test]
    fn only_the_measured_provider_states_count() {
        use CloudSync::{Excluded, OnlineOnly, Syncing};
        assert_eq!(provider_sync(1, true), Some(OnlineOnly));
        assert_eq!(provider_sync(4, false), Some(Syncing));
        assert_eq!(provider_sync(4, true), Some(Syncing));
        assert_eq!(provider_sync(6, false), Some(Syncing));
        assert_eq!(provider_sync(10, true), Some(Syncing));
        assert_eq!(provider_sync(10, false), None, "a file isn't a folder");
        assert_eq!(provider_sync(9, false), Some(Excluded));
        assert_eq!(provider_sync(9, true), Some(Excluded));
        for other in [0, 2, 3, 5, 11, u32::MAX] {
            assert_eq!(provider_sync(other, false), None, "{other}");
            assert_eq!(provider_sync(other, true), None, "{other}");
        }
    }

    /// A plain folder is no sync root: nothing is read, nothing is pending.
    #[test]
    fn plain_folders_are_never_pending() {
        let tmp_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp_dir.path().join("sub")).unwrap();
        assert!(item_states(tmp_dir.path(), &[(Arc::from("sub"), true)]).is_empty());
    }

    /// A plain temp folder is no sync root and nothing in it is read as syncing.
    #[test]
    fn temp_folders_are_not_cloud() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        assert!(!in_sync_root(&dir));
        assert_eq!(sync_root_provider(&dir), None);
        let mut buffer = vec![0_u64; 520];
        assert_eq!(not_in_sync(&dir.join("a.txt"), &mut buffer), None);
        assert_eq!(scan(&dir, &[Arc::from("a.txt")]), CloudScan::default());
    }

    /// Without `cldapi.dll` nothing reaches the Cloud Files API: no sync root, no status, and the
    /// scan is empty.
    #[test]
    fn a_missing_cloud_api_means_no_cloud_status() {
        crate::windows::dll::assert_not_loaded(&[CLDAPI], "before the test");
        let _missing = crate::windows::dll::pretend_missing(&[CLDAPI]);
        let dir = std::env::temp_dir();
        assert!(!available());
        assert!(!in_sync_root(&dir));
        assert_eq!(sync_root_provider(&dir), None);
        let mut buffer = vec![0_u64; 520];
        assert_eq!(not_in_sync(&dir.join("a.txt"), &mut buffer), None);
        assert_eq!(scan(&dir, &[Arc::from("a.txt")]), CloudScan::default());
        crate::windows::dll::assert_not_loaded(&[CLDAPI], "after the gated calls");
    }
}
