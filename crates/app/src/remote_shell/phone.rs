// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What file operations do on phones, e-book readers, cameras and other portable devices (#737),
//! beyond what they do on a server. Each device says what it allows in each of its storages
//! ([`Access`]): what it doesn't is refused at once, before a question is asked or anything is
//! written ([`refused`]), and so is what doesn't fit ([`check_space`]). The menus and the drop
//! policy go by the same answers, kept as the devices gave them, without asking again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use arke_core::remote::RemoteUrl;
use arke_remote::mtp::{Access, AccessBook, storage_of};
use arke_remote::{RemoteError, Remotes};

use super::remote;
use crate::shell::{FileOp, ShellError};

/// What the devices said they allow, for the drop policy, which has no hub at hand. Set once, by
/// [`keep_book`] as the app's hub starts.
static PHONE_ACCESS: OnceLock<Arc<AccessBook>> = OnceLock::new();

/// Has [`phone_access`] go by what `remotes` learns.
pub(super) fn keep_book(remotes: &Remotes) {
    let _ = PHONE_ACCESS.set(remotes.phone_access_book());
}

/// The device `path` is on, when it is on one.
fn on_device(path: &Path) -> Option<RemoteUrl> {
    remote(path).filter(|url| url.scheme.is_mtp())
}

/// What the device of `path` said it allows there, as last asked: `None` when `path` isn't on a
/// device, or the device wasn't asked yet. Memory only, for the UI thread: the drop policy.
pub(crate) fn phone_access(path: &Path) -> Option<Access> {
    let url = on_device(path)?;
    PHONE_ACCESS.get()?.get(&url.host, &url.path)
}

/// [`phone_access`] from the hub `remotes`: the menus and buttons of a pane, which has one.
pub(crate) fn device_allows(remotes: &Remotes, path: &Path) -> Option<Access> {
    remotes.phone_access(&on_device(path)?)
}

/// What the device of `path` allows there, asked when it wasn't yet; `None` off devices.
fn allows(remotes: &Remotes, path: &Path) -> Result<Option<Access>, RemoteError> {
    let Some(url) = on_device(path) else {
        return Ok(None);
    };
    match remotes.phone_access(&url) {
        Some(access) => Ok(Some(access)),
        None => remotes.ask_phone_access(&url).map(Some),
    }
}

/// Whether a move from `source` into `folder` stays on one device that moves items itself, as
/// far as it said: it needs no room and leaves nothing to delete.
pub(super) fn moves_within(remotes: &Remotes, source: &Path, folder: &Path) -> bool {
    let (Some(from), Some(to)) = (on_device(source), on_device(folder)) else {
        return false;
    };
    from.same_origin(&to)
        && remotes
            .phone_access(&from)
            .is_some_and(|access| access.moves)
}

/// Why `op` can't be done on the devices it touches: one doesn't allow it, or doesn't answer.
/// `None` when it can, and for an operation that touches no device. Asks the devices not asked
/// yet: a background thread's.
pub(super) fn refused(remotes: &Remotes, op: &FileOp) -> Option<ShellError> {
    check(remotes, op).err().map(ShellError::from)
}

fn check(remotes: &Remotes, op: &FileOp) -> Result<(), RemoteError> {
    let need = |path: &Path, wanted: fn(Access) -> bool| -> Result<(), RemoteError> {
        match allows(remotes, path)? {
            Some(access) if !wanted(access) => Err(RemoteError::ReadOnly),
            _ => Ok(()),
        }
    };
    match op {
        FileOp::Copy { dest, .. } => need(dest, |a| a.create),
        FileOp::Move { sources, dest } => {
            need(dest, |a| a.create)?;
            // What leaves a device is deleted there, unless the device moves it itself.
            for source in sources {
                if !moves_within(remotes, source, dest) {
                    need(source, |a| a.delete)?;
                }
            }
            Ok(())
        }
        FileOp::Delete { paths, .. } => paths.iter().try_for_each(|p| need(p, |a| a.delete)),
        FileOp::Rename { path, .. } => need(path, |a| a.rename),
        FileOp::RenameMany { items } => items.iter().try_for_each(|(p, _)| need(p, |a| a.rename)),
        FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => {
            need(parent, |a| a.create)
        }
    }
}

/// Refuses what won't fit, before anything is written: what goes to each storage of a device
/// (`going`: the folder and the bytes), added up, against what it has free now. Devices that
/// don't say, and servers, take what comes; a device that fills up anyway says so then.
pub(super) fn check_space(remotes: &Remotes, going: &[(PathBuf, u64)]) -> Result<(), RemoteError> {
    let mut by_storage: HashMap<(String, String), (RemoteUrl, u64)> = HashMap::new();
    for (folder, size) in going {
        let Some(url) = on_device(folder) else {
            continue;
        };
        let Some(storage) = storage_of(&url.path).map(str::to_owned) else {
            continue;
        };
        let key = (url.host.clone(), storage);
        by_storage.entry(key).or_insert((url, 0)).1 += size;
    }
    for (url, total) in by_storage.values() {
        if let Some(free) = remotes.free_space(url)?
            && free < *total
        {
            log::info!("portable device: {total} bytes to write, {free} free");
            return Err(RemoteError::NoSpace);
        }
    }
    Ok(())
}
