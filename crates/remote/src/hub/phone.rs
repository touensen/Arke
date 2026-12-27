// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Changes on phones and other portable devices (#737), on top of the single steps of
//! [`crate::mtp::Portable`]:
//!
//! - What the device allows ([`Access`]) is asked before anything is begun, and what it doesn't
//!   is refused then, never halfway. The answers are kept by storage ([`AccessBook`]), so the
//!   menus and drops can go by them without asking the device.
//! - A write that fails after the file was begun has what it left removed; when that can't be
//!   done (the cable was pulled), the error names the file ([`RemoteError::LeftBehind`]).
//! - A write counts as done once the device holds the whole size: only then may a moved
//!   original go.
//! - A move between the device's folders is the device's own where it has one; otherwise the
//!   caller copies by way of the PC ([`Remotes::moves_on_device`]), as it does for every copy.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::remote::RemoteUrl;

use super::{Remotes, TransferSink};
use crate::error::{RemoteError, RemoteResult};
use crate::mtp::{
    Access, AccessBook, NewFile, Object, WriteFailure, child_path, parent_and_name, storage_of,
};

impl Remotes {
    /// What the devices said they allow, for the checks that have no hub at hand (a drop).
    pub fn phone_access_book(&self) -> Arc<AccessBook> {
        Arc::clone(&self.phones)
    }

    /// What the device of `url` allows in the storage `url` is in, as it said when last asked;
    /// `None` when it wasn't asked yet. Memory only: for the UI thread.
    pub fn phone_access(&self, url: &RemoteUrl) -> Option<Access> {
        self.phones.get(&url.host, &url.path)
    }

    /// Asks the device what it allows in the storage `url` is in, now, and keeps the answer.
    pub fn ask_phone_access(&self, url: &RemoteUrl) -> RemoteResult<Access> {
        let access = self.portable.access(&url.host, &url.path);
        if matches!(access, Err(RemoteError::DeviceGone)) {
            self.phones.forget(&url.host);
        }
        let access = access?;
        if let Some(storage) = storage_of(&url.path) {
            self.phones.set(&url.host, storage, access);
        }
        Ok(access)
    }

    /// Whether the device of `url` has left a request unanswered for a while: Windows is reading
    /// everything on it again ([`crate::mtp::Portable::stalled`]). Memory only: for the UI thread.
    pub fn phone_stalled(&self, url: &RemoteUrl) -> bool {
        url.scheme.is_mtp() && self.portable.stalled(&url.host)
    }

    /// The user left a folder of the device of `url` while it was stalled: what only looked at it
    /// is withdrawn from Windows' driver where it can be. Returns at once.
    pub fn give_up_on_phone(&self, url: &RemoteUrl) {
        if url.scheme.is_mtp() {
            self.portable.give_up(&url.host);
        }
    }

    /// As kept, or asked when it wasn't.
    fn phone_access_now(&self, url: &RemoteUrl) -> RemoteResult<Access> {
        match self.phone_access(url) {
            Some(access) => Ok(access),
            None => self.ask_phone_access(url),
        }
    }

    /// After a listing of `url`: what the storages listed allow (at the device's top), or the
    /// storage of the folder listed, where that isn't known yet. One question per storage the
    /// first time; nothing after, until the device goes away. A failure is only logged: the
    /// listing stands.
    pub(super) fn learn_access(&self, url: &RemoteUrl, objects: &[Object]) {
        let storages: Vec<RemoteUrl> = if storage_of(&url.path).is_none() {
            objects
                .iter()
                .filter(|o| o.is_folder)
                .map(|o| url.with_path(&child_path("/", &o.name)))
                .collect()
        } else {
            vec![url.clone()]
        };
        for storage in storages {
            if self.phone_access(&storage).is_some() {
                continue;
            }
            if let Err(err) = self.ask_phone_access(&storage) {
                log::info!("portable device: what it allows isn't known: {err}");
            }
        }
    }

    /// Whether items move between the folders of `url`'s device on the device itself; else a
    /// move goes by way of the PC. Always for servers.
    pub fn moves_on_device(&self, url: &RemoteUrl) -> RemoteResult<bool> {
        if !url.scheme.is_mtp() {
            return Ok(true);
        }
        Ok(self.phone_access_now(url)?.moves)
    }

    /// Free bytes where `url` is, as the device says now; `None` for servers and devices that
    /// don't say.
    pub fn free_space(&self, url: &RemoteUrl) -> RemoteResult<Option<u64>> {
        if !url.scheme.is_mtp() {
            return Ok(None);
        }
        Ok(self.ask_phone_access(url)?.free)
    }

    pub(super) fn phone_mkdir(&self, url: &RemoteUrl) -> RemoteResult<()> {
        if !self.phone_access_now(url)?.create {
            return Err(RemoteError::ReadOnly);
        }
        self.portable.create_folder(&url.host, &url.path)
    }

    /// Refuses a delete the device doesn't allow, before anything goes. A storage, or the device
    /// itself, is never deleted.
    pub(super) fn phone_may_delete(&self, url: &RemoteUrl) -> RemoteResult<()> {
        if parent_and_name(&url.path).is_none_or(|(folder, _)| folder == "/") {
            return Err(RemoteError::ReadOnly);
        }
        if self.phone_access_now(url)?.delete {
            Ok(())
        } else {
            Err(RemoteError::ReadOnly)
        }
    }

    /// Writes a new file; done only once the device holds all of it.
    pub(super) fn phone_upload(
        &self,
        url: &RemoteUrl,
        reader: &mut dyn Read,
        file: NewFile,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        if !self.phone_access_now(url)?.create {
            return Err(RemoteError::ReadOnly);
        }
        let len = file.len;
        match self
            .portable
            .write(&url.host, &url.path, reader, file, sink)
        {
            Ok(size) if size == len => Ok(()),
            Ok(size) => {
                log::warn!("portable device: {len} bytes written, the device holds {size}");
                Err(self.discard(url, RemoteError::Incomplete))
            }
            Err(WriteFailure {
                error,
                begun: false,
            }) => Err(error),
            Err(WriteFailure { error, begun: true }) => Err(self.discard(url, error)),
        }
    }

    /// Removes what a failed write left at `url`. What is said: why it failed (`error`), or that
    /// part of the file stayed.
    fn discard(&self, url: &RemoteUrl, error: RemoteError) -> RemoteError {
        match self.portable.delete(&url.host, &url.path) {
            Ok(()) | Err(RemoteError::NotFound) => error,
            Err(left) => {
                log::warn!("portable device: an incomplete file stayed ({error}; {left})");
                RemoteError::LeftBehind(url.name().unwrap_or_default().to_owned())
            }
        }
    }

    /// Whether something is at `path` on the device.
    fn on_device(&self, device: &str, path: &str) -> RemoteResult<bool> {
        match self.portable.stat(device, path) {
            Ok(_) => Ok(true),
            Err(RemoteError::NotFound) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// A rename in a folder of the device, or a move between two of its folders on the device
    /// itself; never over an existing item, and never of a storage.
    pub(super) fn phone_rename(&self, from: &RemoteUrl, to: &RemoteUrl) -> RemoteResult<()> {
        let (Some((from_folder, from_name)), Some((to_folder, to_name))) =
            (parent_and_name(&from.path), parent_and_name(&to.path))
        else {
            return Err(RemoteError::ReadOnly);
        };
        if from_folder == "/" || to_folder == "/" {
            return Err(RemoteError::ReadOnly);
        }
        if !from.same_origin(to) {
            return Err(RemoteError::Unsupported);
        }
        let access = self.phone_access_now(from)?;
        let renames = from_name != to_name;
        if renames && !access.rename {
            return Err(RemoteError::ReadOnly);
        }
        if from_folder == to_folder {
            return if renames {
                self.portable.rename(&from.host, &from.path, to_name)
            } else {
                Ok(())
            };
        }
        if !access.moves {
            return Err(RemoteError::Unsupported);
        }
        if !self.phone_access_now(to)?.create {
            return Err(RemoteError::ReadOnly);
        }
        let device = from.host.as_str();
        if self.on_device(device, &to.path)? {
            return Err(RemoteError::Exists);
        }
        let landing = child_path(&to_folder, from_name);
        if !renames || !self.on_device(device, &landing)? {
            self.portable.move_into(device, &from.path, &to_folder)?;
            if renames && let Err(err) = self.portable.rename(device, &landing, to_name) {
                // Back where it was: nothing moved.
                let _ = self.portable.move_into(device, &landing, &from_folder);
                return Err(err);
            }
            return Ok(());
        }
        // Something has the old name where it goes: it gets a name of its own for the way.
        let temp = self.passing_name(device, &from_folder, &to_folder)?;
        self.portable.rename(device, &from.path, &temp)?;
        let leaving = child_path(&from_folder, &temp);
        if let Err(err) = self.portable.move_into(device, &leaving, &to_folder) {
            let _ = self.portable.rename(device, &leaving, from_name);
            return Err(err);
        }
        let arrived = child_path(&to_folder, &temp);
        if let Err(err) = self.portable.rename(device, &arrived, to_name) {
            let _ = self.portable.move_into(device, &arrived, &from_folder);
            let _ = self.portable.rename(device, &leaving, from_name);
            return Err(err);
        }
        Ok(())
    }

    /// A name nothing has in either folder, for an item on its way from one to the other.
    fn passing_name(&self, device: &str, a: &str, b: &str) -> RemoteResult<String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("arke-move-{}-{n}.tmp", std::process::id());
            if !self.on_device(device, &child_path(a, &name))?
                && !self.on_device(device, &child_path(b, &name))?
            {
                return Ok(name);
            }
        }
    }
}
