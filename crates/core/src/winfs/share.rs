// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Which network folders may be asked for extended change records: only those on a share that
//! Windows' own file sharing (SMB) connects to.
//!
//! The request for them is a kind of its own that came with Windows 10 1709. A driver of another
//! network client may not know it, and one took it for another request and stopped Windows with a
//! blue screen (#2517): trying it and going by the error, as elsewhere, can't be done there. So the
//! folder's watch reads plain records until the share is known to be Windows', which is asked once
//! per share, on a thread of its own, without a request to the share's driver.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use windows::Wdk::Storage::FileSystem::{FileFsDeviceInformation, NtQueryVolumeInformationFile};
use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::core::PCWSTR;

use super::{Handle, volume_of};
use crate::wide;

/// Tells whether the share `\\server\share` or the drive `Z:` is connected to by Windows' own
/// file sharing. May wait on the network.
pub(crate) type WindowsShareCheck = fn(&Path) -> bool;

/// What is known of the shares met, by [`key_of`]: `None` while it is being asked.
type Answers = Arc<Mutex<HashMap<String, Option<bool>>>>;

static CHECK: OnceLock<WindowsShareCheck> = OnceLock::new();

/// Sets how shares are told apart. Until then none is taken for Windows'.
pub(crate) fn set_check(check: WindowsShareCheck) {
    // Set again only by tests, to the same.
    let _ = CHECK.set(check);
}

/// Whether the network folder `path` is known to be on one of Windows' own shares. Never waits: a
/// share not met before isn't, and is asked about for the next time.
pub(super) fn is_windows_share(path: &Path) -> bool {
    static ANSWERS: OnceLock<Answers> = OnceLock::new();
    let Some(&check) = CHECK.get() else {
        return false;
    };
    let path = crate::path::unverbatim(path);
    let Some(root) = path.components().next() else {
        return false;
    };
    let root = PathBuf::from(root.as_os_str());
    known(ANSWERS.get_or_init(Default::default), key_of(&root), {
        move || check(&root)
    })
}

/// What a share is remembered by: `\\server\share`, or what the drive letter stands for now, which
/// may be mapped to another share later.
fn key_of(root: &Path) -> String {
    let volume = volume_of(root);
    if !volume.ends_with(':') {
        return volume;
    }
    let name = wide(root);
    let mut target = [0u16; 1024];
    // SAFETY: `name` is NUL-terminated and `target` a buffer of the length passed with it.
    let len = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut target)) } as usize;
    // Several strings, each with a NUL after it: the first is the one in use.
    let end = target[..len.min(target.len())]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(0);
    volume + &String::from_utf16_lossy(&target[..end])
}

/// The answer for `key`, or false with `check` started on a thread of its own to find it.
fn known(answers: &Answers, key: String, check: impl FnOnce() -> bool + Send + 'static) -> bool {
    if let Some(answer) = answers.lock().get(&key) {
        return answer.unwrap_or(false);
    }
    answers.lock().insert(key.clone(), None);
    let found = Arc::clone(answers);
    let asked = key.clone();
    let started = std::thread::Builder::new()
        .name("share-kind".into())
        .spawn(move || {
            let answer = check();
            found.lock().insert(asked, Some(answer));
        });
    if let Err(err) = started {
        log::debug!("could not ask about a share: {err}");
        answers.lock().remove(&key);
    }
    false
}

/// Whether the open folder `dir` is on another computer, whatever its path says: a link on a local
/// drive can lead to a share. Windows answers it itself, without the drive's driver.
pub(super) fn leads_elsewhere(dir: &Handle) -> bool {
    /// `FILE_FS_DEVICE_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct Device {
        kind: u32,
        characteristics: u32,
    }
    /// `FILE_REMOTE_DEVICE`.
    const REMOTE: u32 = 0x10;
    let mut device = Device::default();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: `dir` is an open handle; the out pointers are valid for the call and of the size
    // passed.
    let read = unsafe {
        NtQueryVolumeInformationFile(
            *dir.0,
            &raw mut status,
            (&raw mut device).cast(),
            size_of::<Device>() as u32,
            FileFsDeviceInformation,
        )
    };
    // Unknown counts as remote: the folder only gets plain records for it.
    read.is_err() || device.characteristics & REMOTE != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Until a share is known to be Windows' it isn't taken for one, it is asked about once, and
    /// the answer holds for that share only.
    #[test]
    fn a_share_is_asked_about_once() {
        let answers = Answers::default();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let ask = |key: &str, check: Box<dyn FnOnce() -> bool + Send>| {
            known(&answers, key.to_owned(), check)
        };
        assert!(!ask(
            r"\\nas\docs",
            Box::new(move || {
                let _ = wait.recv();
                true
            })
        ));
        assert!(!ask(r"\\nas\docs", Box::new(|| panic!("asked twice"))));
        go.send(()).unwrap();
        let until = |key: &str| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while answers.lock().get(key).copied().flatten().is_none() {
                assert!(Instant::now() < deadline, "{key} is answered");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        until(r"\\nas\docs");
        assert!(ask(r"\\nas\docs", Box::new(|| panic!("asked twice"))));
        assert!(!ask(r"\\other\vol", Box::new(|| false)));
        until(r"\\other\vol");
        assert!(!ask(r"\\other\vol", Box::new(|| panic!("asked twice"))));
    }

    /// A folder on this PC is told as such, and its drive is remembered by what it stands for.
    #[test]
    fn a_local_folder_leads_nowhere_else() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!leads_elsewhere(
            &super::super::open_dir(dir.path()).unwrap()
        ));
        let key = key_of(Path::new("C:"));
        assert!(key.starts_with(r"c:\Device\"), "{key}");
        assert_eq!(key_of(Path::new(r"\\NAS\Docs")), r"\\nas\docs");
    }
}
