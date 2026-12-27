// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Get access permanently" for a folder the user has no permission to open (#1069, #1085), as
//! File Explorer's Continue does.
//!
//! What File Explorer does, per Microsoft's "Continue dialog box for folder access in Windows
//! Explorer when user only has access with elevated token" (KB 950934,
//! <https://learn.microsoft.com/troubleshoot/windows-server/windows-security/dont-have-permission-access-folder>):
//! with UAC on, opening a folder the user can't read that isn't both Hidden and System asks
//! "You don't currently have permission to access this folder. Click Continue to permanently get
//! access to this folder." Continue asks for administrator approval, and a background process then
//! changes the permissions of the folder and of all its subfolders and files to grant the user's
//! account access: Read and Execute on Windows Vista and Server 2008, Full Control on every later
//! version.
//!
//! [`grant`] does the same: one explicit allow entry for the user's SID with `FILE_ALL_ACCESS`
//! (Full control), inherited by subfolders and files (`CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE`),
//! merged into the folder's own entries. `SetNamedSecurityInfoW` passes it on to everything inside
//! that inherits from the folder; an item below that doesn't inherit keeps its own permissions, as
//! it does after File Explorer's Continue. It runs in an elevated copy of Arke (the app's
//! `folder_continue.rs`), never in Arke itself.
//!
//! Some folders are Windows' own, and Arke offers nothing there ([`protection`]):
//!
//! - Hidden and System both set (`System Volume Information`, `$Recycle.Bin` and the bins of other
//!   accounts inside it, `Config.Msi`, `Recovery`, compatibility junctions such as `Documents and
//!   Settings`): File Explorer doesn't offer Continue for these either (the article above).
//! - Owned by TrustedInstaller (`C:\Program Files\WindowsApps`, much of `C:\Windows`): Windows'
//!   servicing keeps them, and administrators may not change their permissions; File Explorer's
//!   Continue ends in "You have been denied permission" there.
//! - A place Windows keeps for itself at a drive's root (`System Volume Information`,
//!   `$Recycle.Bin`, `WindowsApps`, also under `Program Files`): known by path for when the owner
//!   can't be read.
//!
//! The rest of the Windows folder isn't among them (#1718): what refuses the user there, such as
//! `C:\Windows\Prefetch`, `Temp` or `System32\config`, belongs to the system or the administrators,
//! who may change its permissions, and File Explorer offers Continue there too.
//!
//! The checks only run once a folder failed to list (the error path), on a background thread.

use std::ffi::{OsStr, c_void};
use std::path::{Component, Path};

use arke_core::wide;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW,
    NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
    TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ALL_ACCESS, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, SYNCHRONIZE,
};
use windows::core::{PCWSTR, PWSTR};

/// `NT SERVICE\TrustedInstaller`, the account Windows' servicing (Windows Modules Installer)
/// owns its files as.
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// The refusal, when `folder`'s permissions keep the user from making files (`files`) or folders
/// (`folders`) in it: it is opened for those rights alone, which writes nothing. `None` when they
/// don't, and when it can't be told (the folder is gone).
pub fn refuses_new(folder: &Path, files: bool, folders: bool) -> Option<std::io::Error> {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut rights = 0;
    if files {
        rights |= FILE_ADD_FILE.0;
    }
    if folders {
        rights |= FILE_ADD_SUBDIRECTORY.0;
    }
    std::fs::OpenOptions::new()
        .access_mode(rights)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(folder)
        .err()
        .filter(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

/// How a local folder that couldn't be listed stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Its permissions don't refuse listing it (it failed for another reason, it is gone, or it
    /// lists now): nothing to offer.
    NotDenied,
    /// Its permissions refuse the user, and it isn't one of Windows' own: an administrator can add
    /// the user to them, as File Explorer's Continue does.
    Grantable,
    /// Its permissions refuse the user, and it is Windows' own: File Explorer can't open it
    /// either.
    Protected(Why),
}

/// Why a folder is Windows' own (see the module's notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Hidden and System are both set: File Explorer doesn't offer Continue.
    HiddenSystem,
    /// TrustedInstaller owns it.
    TrustedInstaller,
    /// A place Windows keeps for itself at a drive's root (`System Volume Information`,
    /// `$Recycle.Bin`, `WindowsApps`).
    SystemPlace,
}

/// What is known of a folder, for [`Facts::why`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Facts {
    /// Hidden and System are both set.
    hidden_system: bool,
    /// TrustedInstaller owns it (`false` when the owner couldn't be read).
    trusted_installer: bool,
    /// Where it is, when that alone makes it Windows' own.
    place: Option<Why>,
}

impl Facts {
    /// Why the folder is Windows' own, if it is.
    const fn why(self) -> Option<Why> {
        if self.hidden_system {
            Some(Why::HiddenSystem)
        } else if self.trusted_installer {
            Some(Why::TrustedInstaller)
        } else {
            self.place
        }
    }
}

/// How `path`, a local folder that failed to list, stands: whether its permissions refuse listing
/// it and, if so, whether it is Windows' own. Opens it once to list it, and only when that is
/// refused reads its attributes and owner. Background thread.
pub fn check(path: &Path) -> Access {
    let long = arke_core::path::verbatim(path);
    if !super::purge::access::refused(&long, (FILE_LIST_DIRECTORY | SYNCHRONIZE).0) {
        return Access::NotDenied;
    }
    protection(path).map_or(Access::Grantable, Access::Protected)
}

/// Why `path` is Windows' own folder, which Arke never changes the permissions of; `None` for any
/// other. Reads its attributes and owner (an owner that can't be read counts as not
/// TrustedInstaller; the path still decides). The elevated run asks this again before it changes
/// anything.
pub fn protection(path: &Path) -> Option<Why> {
    let long = arke_core::path::verbatim(path);
    Facts {
        hidden_system: hidden_and_system(&long),
        trusted_installer: owned_by_trusted_installer(&long),
        place: system_place(path),
    }
    .why()
}

/// Whether `path` has both the Hidden and the System attribute. Read from the folder above's
/// permission to list it when the folder's own refuses; `false` when they can't be read.
fn hidden_and_system(path: &Path) -> bool {
    let name = wide(path.as_os_str());
    // SAFETY: a NUL-terminated path that outlives the call.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(name.as_ptr())) };
    let both = (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM).0;
    attrs != INVALID_FILE_ATTRIBUTES && attrs & both == both
}

/// Memory a system call allocated with `LocalAlloc`, freed once when dropped.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by the call that handed it over, and freed only here.
            let _ = unsafe { LocalFree(Some(HLOCAL(self.0))) };
        }
    }
}

/// Whether TrustedInstaller owns `path`; `false` when its owner can't be read (no permission to
/// read its permissions).
fn owned_by_trusted_installer(path: &Path) -> bool {
    let name = wide(path.as_os_str());
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: a NUL-terminated path; the owner and descriptor are valid out pointers.
    let read = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&raw mut owner),
            None,
            None,
            None,
            &raw mut descriptor,
        )
    };
    if read.is_err() {
        return false;
    }
    // The owner points into the descriptor, which lives until the end of this function.
    let _descriptor = Local(descriptor.0);
    !owner.is_invalid()
        && super::elevation::sid_text(owner).is_some_and(|sid| sid == TRUSTED_INSTALLER)
}

/// Whether `path` is at a place Windows keeps for itself at a drive's root: `System Volume
/// Information`, `$Recycle.Bin`, `WindowsApps` (also under `Program Files` and `Program Files
/// (x86)`). Names only; letter case aside.
fn system_place(path: &Path) -> Option<Why> {
    fn is(name: &OsStr, text: &str) -> bool {
        name.eq_ignore_ascii_case(text)
    }
    let names: Vec<&OsStr> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let kept = match names.as_slice() {
        [programs, apps, ..]
            if (is(programs, "Program Files") || is(programs, "Program Files (x86)"))
                && is(apps, "WindowsApps") =>
        {
            true
        }
        [first, ..] => {
            is(first, "System Volume Information")
                || is(first, "$Recycle.Bin")
                || is(first, "WindowsApps")
        }
        [] => false,
    };
    kept.then_some(Why::SystemPlace)
}

/// Adds an allow entry for the account `sid` (string form) to `path`'s permissions, as File
/// Explorer's Continue does (see the module's notes): Full control, inherited by its subfolders
/// and files. Merged with what is there (an entry for the account already there gains the
/// rights); whether the folder inherits from the one above stays as it was. Needs permission to
/// change the folder's permissions: the elevated run's, or the owner's. Returns the Win32 error
/// code of what failed.
pub fn grant(path: &Path, sid: &str) -> Result<(), u32> {
    let long = arke_core::path::verbatim(path);
    let name = wide(long.as_os_str());
    let sid_text = wide(sid);
    let mut user = PSID::default();
    // SAFETY: a NUL-terminated string; `user` is a valid out pointer.
    unsafe { ConvertStringSidToSidW(PCWSTR(sid_text.as_ptr()), &raw mut user) }
        .map_err(|e| win32_code(&e))?;
    let _user = Local(user.0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: a NUL-terminated path; the list and descriptor are valid out pointers.
    let read = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&raw mut dacl),
            None,
            &raw mut descriptor,
        )
    };
    if read.is_err() {
        return Err(read.0);
    }
    // The list points into the descriptor, which lives until the end of this function.
    let _descriptor = Local(descriptor.0);
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: the descriptor the call above returned; both out pointers are valid.
    unsafe { GetSecurityDescriptorControl(descriptor, &raw mut control, &raw mut revision) }
        .map_err(|e| win32_code(&e))?;
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_ALL_ACCESS.0,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            // With TRUSTEE_IS_SID the name is the SID.
            ptstrName: PWSTR(user.0.cast()),
        },
    };
    let mut merged: *mut ACL = std::ptr::null_mut();
    // SAFETY: one entry whose SID lives until the end of this function; the old list (or null)
    // is the descriptor's; `merged` is a valid out pointer.
    let built = unsafe {
        SetEntriesInAclW(
            Some(std::slice::from_ref(&entry)),
            Some(dacl.cast_const()),
            &raw mut merged,
        )
    };
    if built.is_err() {
        return Err(built.0);
    }
    let _merged = Local(merged.cast());
    // Say whether it inherits from the folder above, as it did.
    let keep = if control & SE_DACL_PROTECTED.0 != 0 {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    // SAFETY: a NUL-terminated path and the list built above, alive for the call.
    let written = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | keep,
            None,
            None,
            Some(merged.cast_const()),
            None,
        )
    };
    if written.is_err() {
        return Err(written.0);
    }
    Ok(())
}

/// The Win32 error code inside `err`'s HRESULT (`0x8007xxxx`), or the HRESULT's bits.
fn win32_code(err: &windows::core::Error) -> u32 {
    let bits = err.code().0.cast_unsigned();
    if bits & 0xFFFF_0000 == 0x8007_0000 {
        bits & 0xFFFF
    } else {
        bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows::Win32::Security::{ACL_REVISION, InitializeAcl};

    /// On this Windows: its component store is TrustedInstaller's, the folder for temporary files
    /// isn't.
    #[test]
    fn trusted_installer_is_known_as_the_owner() {
        let windows = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        assert_eq!(
            protection(&windows.join("WinSxS")),
            Some(Why::TrustedInstaller)
        );
        assert!(!owned_by_trusted_installer(&std::env::temp_dir()));
    }

    /// The folder for temporary files takes anything new. (What an administrator's own test run is
    /// refused can't be told here.)
    #[test]
    fn a_folder_of_the_users_own_refuses_nothing_new() {
        let temp = std::env::temp_dir();
        assert!(refuses_new(&temp, true, true).is_none());
        assert!(refuses_new(&temp.join("arke-not-there"), true, true).is_none());
    }

    /// Hidden and System decide first, then the owner, then the place.
    #[test]
    fn windows_own_folders_are_told_by_attributes_owner_then_place() {
        let any = Facts::default();
        assert_eq!(any.why(), None);
        let hidden = Facts {
            hidden_system: true,
            trusted_installer: true,
            place: Some(Why::SystemPlace),
        };
        assert_eq!(hidden.why(), Some(Why::HiddenSystem));
        let servicing = Facts {
            trusted_installer: true,
            place: Some(Why::SystemPlace),
            ..any
        };
        assert_eq!(servicing.why(), Some(Why::TrustedInstaller));
        let place = Facts {
            place: Some(Why::SystemPlace),
            ..any
        };
        assert_eq!(place.why(), Some(Why::SystemPlace));
    }

    #[test]
    fn the_places_windows_keeps_are_known_by_path() {
        let place = |path: &str| system_place(Path::new(path));
        for path in [
            r"C:\System Volume Information",
            r"D:\System Volume Information\x",
            r"C:\$Recycle.Bin\S-1-5-18",
            r"E:\$RECYCLE.BIN\S-1-5-21-1-2-3-1001",
            r"C:\Program Files\WindowsApps",
            r"C:\Program Files (x86)\WindowsApps\Some.App_1.0_x64",
            r"D:\WindowsApps",
            r"\\?\C:\Program Files\WindowsApps",
        ] {
            assert_eq!(place(path), Some(Why::SystemPlace), "{path}");
        }
        for path in [
            r"C:\Users\other",
            r"C:\Program Files\App",
            // File Explorer offers Continue in the Windows folder too (#1718).
            r"C:\Windows\Prefetch",
            r"c:\windows\system32\config",
            r"C:\Data\WindowsApps",
            r"C:\Data\System Volume Information",
            r"D:\Projects",
        ] {
            assert_eq!(place(path), None, "{path}");
        }
    }

    #[test]
    fn a_win32_error_is_read_out_of_its_hresult() {
        let code = windows::core::HRESULT(0x8007_0005_u32.cast_signed());
        assert_eq!(win32_code(&windows::core::Error::from_hresult(code)), 5);
    }

    /// A folder made here, with permissions that grant nobody anything; its owner (this test)
    /// can still change them. Removed again, with its permissions, however the test ends.
    struct Locked(PathBuf);

    impl Locked {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("arke-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("inside.txt"), "x").unwrap();
            // An empty list that doesn't inherit: nobody is granted anything.
            let mut empty = [0u64; 2];
            // SAFETY: the buffer holds an ACL header (8 bytes) and the size passed is its own.
            unsafe {
                InitializeAcl(
                    empty.as_mut_ptr().cast(),
                    size_of_val(&empty) as u32,
                    ACL_REVISION,
                )
            }
            .unwrap();
            let name = wide(dir.as_os_str());
            // SAFETY: a NUL-terminated path and the list above, alive for the call.
            let set = unsafe {
                SetNamedSecurityInfoW(
                    PCWSTR(name.as_ptr()),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(empty.as_ptr().cast::<ACL>()),
                    None,
                )
            };
            assert!(set.is_ok(), "{set:?}");
            Self(dir)
        }
    }

    impl Drop for Locked {
        fn drop(&mut self) {
            if let Some(sid) = super::super::elevation::user_sid() {
                let _ = grant(&self.0, &sid);
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A folder whose permissions refuse the user, in a temporary folder of its own, can be granted
    /// (it is no folder of Windows'); granting the user lists it and what is inside, and no
    /// administrator is needed, as the user owns it. Nothing outside it is touched.
    #[test]
    fn a_refused_folder_is_granted_and_lists() {
        let locked = Locked::new("folder-access");
        assert!(std::fs::read_dir(&locked.0).is_err(), "refused before");
        assert_eq!(check(&locked.0), Access::Grantable);
        let sid = super::super::elevation::user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert_eq!(grant(&locked.0, &sid), Ok(()));
        assert_eq!(check(&locked.0), Access::NotDenied);
        let names: Vec<_> = std::fs::read_dir(&locked.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["inside.txt"]);
        // Inherited by what is inside.
        assert_eq!(std::fs::read(locked.0.join("inside.txt")).unwrap(), b"x");
    }

    /// A folder that lists, or isn't there, isn't refused.
    #[test]
    fn what_lists_or_is_gone_is_not_denied() {
        let dir = std::env::temp_dir().join(format!("arke-folder-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(check(&dir), Access::NotDenied);
        assert_eq!(check(&dir.join("not there")), Access::NotDenied);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A string that isn't a SID is refused before anything changes.
    #[test]
    fn a_bad_sid_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("arke-folder-sid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(grant(&dir, "not a sid").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
