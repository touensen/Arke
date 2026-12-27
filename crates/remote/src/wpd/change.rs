// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Changes on a device over WPD (#737), the way Microsoft documents them: a file is an object
//! created with its properties, then given its bytes through a stream that is committed at the
//! end; a folder is an object with properties only; a rename sets the object's original file
//! name; a delete or a move is the content's own call on a list of object ids. What the
//! device can do comes from its supported commands and its storages' access capability.
//!
//! The ids learnt by listing ([`Open::children`]) are kept up to date as things change, and a
//! folder whose items are all known ([`Open::listed`]) isn't listed again to learn that a name is
//! free: copying a thousand photos into one folder doesn't list it a thousand times.

use std::collections::HashSet;
use std::io::Read;
use std::mem::ManuallyDrop;

use arke_core::wide;
use windows::Win32::Devices::PortableDevices::{
    IPortableDeviceDataStream, IPortableDeviceKeyCollection, IPortableDevicePropVariantCollection,
    IPortableDeviceValues, PORTABLE_DEVICE_DELETE_NO_RECURSION, PortableDeviceKeyCollection,
    PortableDevicePropVariantCollection, PortableDeviceValues,
    WPD_COMMAND_OBJECT_MANAGEMENT_CREATE_OBJECT_WITH_PROPERTIES_AND_DATA,
    WPD_COMMAND_OBJECT_MANAGEMENT_CREATE_OBJECT_WITH_PROPERTIES_ONLY,
    WPD_COMMAND_OBJECT_MANAGEMENT_DELETE_OBJECTS, WPD_COMMAND_OBJECT_MANAGEMENT_MOVE_OBJECTS,
    WPD_COMMAND_OBJECT_PROPERTIES_SET, WPD_CONTENT_TYPE_FOLDER, WPD_CONTENT_TYPE_GENERIC_FILE,
    WPD_OBJECT_CAN_DELETE, WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_DATE_CREATED,
    WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_FORMAT, WPD_OBJECT_FORMAT_PROPERTIES_ONLY,
    WPD_OBJECT_FORMAT_UNSPECIFIED, WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME,
    WPD_OBJECT_PARENT_ID, WPD_OBJECT_SIZE, WPD_STORAGE_ACCESS_CAPABILITY,
    WPD_STORAGE_FREE_SPACE_IN_BYTES,
};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IStream, STGC_DEFAULT,
};
use windows::Win32::System::Variant::{VT_DATE, VT_ERROR, VT_LPWSTR};
use windows::core::{GUID, HRESULT, Interface as _, PCWSTR, PWSTR};

use super::{CHUNK_TIMEOUT, Open, Pulse, wpd_error};
use crate::error::{RemoteError, RemoteResult};
use crate::mtp::{
    Access, Commands, NewFile, StorageAccess, WriteFailure, child_path, parent_and_name, segments,
};

/// One piece of a file on its way to the device.
pub(super) enum Piece {
    Bytes(Vec<u8>),
    /// That was all of it.
    End,
}

/// What the WPD thread tells the thread handing it a file.
pub(super) enum Said {
    /// The file is begun; it takes pieces of this many bytes.
    Ready(usize),
    /// It ended so.
    Done(Result<u64, WriteFailure>),
}

/// Reads until `buf` is full or `reader` ends; the bytes read.
pub(super) fn fill(reader: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match reader.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// A string the device allocated, freed.
fn take_text(raw: PWSTR) -> RemoteResult<String> {
    // SAFETY: a NUL-terminated string the call allocated.
    let text = unsafe { raw.to_string() };
    // SAFETY: the string was allocated with CoTaskMemAlloc for this caller and is not used after
    // this.
    unsafe { CoTaskMemFree(Some(raw.0.cast_const().cast())) };
    text.map_err(|e| RemoteError::Server(e.to_string()))
}

/// A collection of these property keys.
fn keys(list: &[PROPERTYKEY]) -> RemoteResult<IPortableDeviceKeyCollection> {
    // SAFETY: plain COM activation on the WPD thread.
    let keys: IPortableDeviceKeyCollection =
        unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
            .map_err(wpd_error)?;
    for key in list {
        // SAFETY: a COM call on the WPD thread; key outlives it.
        unsafe { keys.Add(key) }.map_err(wpd_error)?;
    }
    Ok(keys)
}

/// The object `id` alone, as delete and move take objects.
fn one_id(id: &str) -> RemoteResult<IPortableDevicePropVariantCollection> {
    // SAFETY: plain COM activation on the WPD thread.
    let ids: IPortableDevicePropVariantCollection = unsafe {
        CoCreateInstance(
            &PortableDevicePropVariantCollection,
            None,
            CLSCTX_INPROC_SERVER,
        )
    }
    .map_err(wpd_error)?;
    let mut text = wide(id);
    // Never dropped: that would free the string, which is `text`'s.
    let mut value = ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: the tagged part of a zeroed PROPVARIANT, filled in below.
    let tagged = unsafe { &mut value.Anonymous.Anonymous };
    tagged.vt = VT_LPWSTR;
    tagged.Anonymous.pwszVal = PWSTR(text.as_mut_ptr());
    // SAFETY: a COM call on the WPD thread. The collection copies the value with its string, so
    // the string stays ours.
    unsafe { ids.Add(&raw const *value) }.map_err(wpd_error)?;
    Ok(ids)
}

/// What a delete or move of [`one_id`] came to: `called` is what the call said, `results` how
/// the object fared. The call says it went well (`S_FALSE`) also when the object was refused.
fn outcome(
    called: windows::core::Result<()>,
    results: Option<&IPortableDevicePropVariantCollection>,
) -> RemoteResult<()> {
    called.map_err(wpd_error)?;
    let Some(results) = results else {
        return Ok(());
    };
    let mut count = 0u32;
    // SAFETY: a COM call on the thread that got the results; the out pointer is valid.
    unsafe { results.GetCount(&raw mut count) }.map_err(wpd_error)?;
    for at in 0..count {
        let mut value = PROPVARIANT::default();
        // SAFETY: as above; `at` is below the count.
        unsafe { results.GetAt(at, &raw mut value) }.map_err(wpd_error)?;
        // SAFETY: every PROPVARIANT the call returns is the tagged variant.
        let tagged = unsafe { &value.Anonymous.Anonymous };
        if tagged.vt != VT_ERROR {
            continue;
        }
        // SAFETY: a VT_ERROR value holds a code.
        let code = HRESULT(unsafe { tagged.Anonymous.scode });
        if code.is_err() {
            log::info!("portable device: an item was refused: {code:?}");
            return Err(wpd_error(windows::core::Error::from(code)));
        }
    }
    Ok(())
}

/// The properties of a new object named `name` in the folder `parent` (an id), last changed at
/// `modified` (a copy keeps its original's), or now.
fn new_object(
    parent: &str,
    name: &str,
    kind: &GUID,
    format: &GUID,
    modified: Option<std::time::SystemTime>,
) -> RemoteResult<IPortableDeviceValues> {
    // SAFETY: plain COM activation on the WPD thread.
    let values: IPortableDeviceValues =
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
            .map_err(wpd_error)?;
    let (parent, name) = (wide(parent), wide(name));
    // SAFETY: a COM call on the WPD thread; the key is static and the string outlives the call.
    unsafe { values.SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(parent.as_ptr())) }
        .map_err(wpd_error)?;
    // SAFETY: as above.
    unsafe { values.SetStringValue(&WPD_OBJECT_NAME, PCWSTR(name.as_ptr())) }.map_err(wpd_error)?;
    // SAFETY: as above.
    unsafe { values.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(name.as_ptr())) }
        .map_err(wpd_error)?;
    // SAFETY: a COM call on the WPD thread; the key and the GUID outlive it.
    unsafe { values.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, kind) }.map_err(wpd_error)?;
    // SAFETY: as above.
    unsafe { values.SetGuidValue(&WPD_OBJECT_FORMAT, format) }.map_err(wpd_error)?;
    // Dated as File Explorer dates what it makes. Without dates, Windows' MTP driver can't tell
    // the object apart once it is deleted and reads every object on the phone again, for minutes,
    // before it answers anything else. The copy is made now; it was last changed when its
    // original was.
    let now = std::time::SystemTime::now();
    for (key, when) in [
        (&WPD_OBJECT_DATE_CREATED, now),
        (&WPD_OBJECT_DATE_MODIFIED, modified.unwrap_or(now)),
    ] {
        // A date the device can't be given still leaves the object dated: now.
        let Some(when) = super::to_ole_date(when).or_else(|| super::to_ole_date(now)) else {
            continue;
        };
        let mut date = PROPVARIANT::default();
        // SAFETY: the tagged part of a zeroed PROPVARIANT; a date holds no pointer.
        let tagged = unsafe { &mut date.Anonymous.Anonymous };
        tagged.vt = VT_DATE;
        tagged.Anonymous.date = when;
        // SAFETY: a COM call on the WPD thread; the collection copies the value.
        unsafe { values.SetValue(key, &raw const date) }.map_err(wpd_error)?;
    }
    Ok(values)
}

/// Writes all of `bytes` to `stream`.
fn write_all(stream: &IStream, mut bytes: &[u8]) -> RemoteResult<()> {
    while !bytes.is_empty() {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let mut done = 0u32;
        // SAFETY: a COM call on the WPD thread from a buffer of at least `len` bytes; the out
        // pointer is valid.
        unsafe { stream.Write(bytes.as_ptr().cast(), len, Some(&raw mut done)) }
            .ok()
            .map_err(wpd_error)?;
        if done == 0 {
            return Err(RemoteError::Server("the device took no bytes".into()));
        }
        bytes = &bytes[(done as usize).min(bytes.len())..];
    }
    Ok(())
}

/// Writes the pieces as they come until the end, which must be after `len` bytes. Waiting for a
/// piece is waiting for the caller, not the driver ([`Pulse::pause`]).
fn pour(
    stream: &IStream,
    len: u64,
    pieces: &flume::Receiver<Piece>,
    pulse: &Pulse,
) -> RemoteResult<()> {
    let mut written = 0u64;
    loop {
        pulse.pause();
        let piece = pieces.recv_timeout(CHUNK_TIMEOUT);
        pulse.beat();
        match piece {
            Ok(Piece::Bytes(bytes)) => {
                write_all(stream, &bytes)?;
                pulse.beat();
                written += bytes.len() as u64;
            }
            Ok(Piece::End) => break,
            // The sender let go: cancelled, or the file couldn't be read.
            Err(flume::RecvTimeoutError::Disconnected) => return Err(RemoteError::Cancelled),
            Err(flume::RecvTimeoutError::Timeout) => return Err(RemoteError::DeviceSilent),
        }
    }
    if written == len {
        Ok(())
    } else {
        Err(RemoteError::Incomplete)
    }
}

impl Open {
    /// The commands the device has for changes, asked once.
    pub(super) fn commands(&mut self) -> RemoteResult<Commands> {
        if let Some(commands) = self.commands {
            return Ok(commands);
        }
        // SAFETY: a COM call on the WPD thread.
        let capabilities = unsafe { self.device.Capabilities() }.map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread.
        let supported = unsafe { capabilities.GetSupportedCommands() }.map_err(wpd_error)?;
        let mut count = 0u32;
        // SAFETY: a COM call on the WPD thread; the out pointer is valid.
        unsafe { supported.GetCount(&raw mut count) }.map_err(wpd_error)?;
        let mut commands = Commands::default();
        for at in 0..count {
            let mut key = PROPERTYKEY::default();
            // SAFETY: a COM call on the WPD thread; `at` is below the count and the out pointer
            // is valid.
            unsafe { supported.GetAt(at, &raw mut key) }.map_err(wpd_error)?;
            if key == WPD_COMMAND_OBJECT_MANAGEMENT_CREATE_OBJECT_WITH_PROPERTIES_AND_DATA {
                commands.create_files = true;
            } else if key == WPD_COMMAND_OBJECT_MANAGEMENT_CREATE_OBJECT_WITH_PROPERTIES_ONLY {
                commands.create_folders = true;
            } else if key == WPD_COMMAND_OBJECT_MANAGEMENT_DELETE_OBJECTS {
                commands.delete = true;
            } else if key == WPD_COMMAND_OBJECT_PROPERTIES_SET {
                commands.set_properties = true;
            } else if key == WPD_COMMAND_OBJECT_MANAGEMENT_MOVE_OBJECTS {
                commands.moves = true;
            }
        }
        log::info!("portable device commands: {commands:?}");
        self.commands = Some(commands);
        Ok(commands)
    }

    /// What can be done in the storage `path` is in.
    pub(super) fn access(&mut self, path: &str) -> RemoteResult<Access> {
        let Some(storage) = segments(path).first().map(|name| child_path("/", name)) else {
            return Ok(Access::default());
        };
        let commands = self.commands()?;
        let id = wide(&self.resolve(&storage)?);
        let keys = keys(&[
            WPD_STORAGE_ACCESS_CAPABILITY,
            WPD_STORAGE_FREE_SPACE_IN_BYTES,
        ])?;
        // SAFETY: a COM call on the WPD thread; id is NUL-terminated and outlives it.
        let values =
            unsafe { self.properties.GetValues(PCWSTR(id.as_ptr()), &keys) }.map_err(wpd_error)?;
        // SAFETY: a COM call on the thread that got the values.
        let code = unsafe { values.GetUnsignedIntegerValue(&WPD_STORAGE_ACCESS_CAPABILITY) }.ok();
        // SAFETY: as above.
        let free =
            unsafe { values.GetUnsignedLargeIntegerValue(&WPD_STORAGE_FREE_SPACE_IN_BYTES) }.ok();
        let access = Access::of(StorageAccess::from_code(code), commands, free);
        log::info!("portable device storage: access {code:?}, so {access:?}");
        Ok(access)
    }

    /// Whether something is at `path`: known, or not among a folder's items that are all known,
    /// or else listed.
    fn exists(&mut self, path: &str) -> RemoteResult<bool> {
        if self.ids.contains_key(path) {
            return Ok(true);
        }
        let Some((folder, _)) = parent_and_name(path) else {
            return Ok(true);
        };
        if self.listed.contains(&folder) {
            return Ok(false);
        }
        match self.resolve(path) {
            Ok(_) => Ok(true),
            Err(RemoteError::NotFound) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Forgets the ids of `path` and of what is in it.
    fn forget(&mut self, path: &str) {
        let below = format!("{}/", path.trim_end_matches('/'));
        self.ids
            .retain(|known, _| known != path && !known.starts_with(&below));
        self.listed
            .retain(|known| known != path && !known.starts_with(&below));
    }

    /// Forgets what was in `folder` and isn't among the items just listed (`seen`), with what was
    /// in those.
    pub(super) fn forget_gone(&mut self, folder: &str, seen: &HashSet<String>) {
        let inside = child_path(folder, "");
        let gone: Vec<String> = self
            .ids
            .keys()
            .filter(|known| {
                let name = known.strip_prefix(&inside);
                name.is_some_and(|name| !name.is_empty() && !name.contains('/'))
            })
            .filter(|known| !seen.contains(*known))
            .cloned()
            .collect();
        for path in gone {
            self.forget(&path);
        }
    }

    /// Creates the folder `path`.
    pub(super) fn create_folder(&mut self, path: &str) -> RemoteResult<()> {
        let (folder, name) = parent_and_name(path).ok_or(RemoteError::ReadOnly)?;
        if folder == "/" {
            // A storage isn't made.
            return Err(RemoteError::ReadOnly);
        }
        let parent = self.resolve(&folder)?;
        if self.exists(path)? {
            return Err(RemoteError::Exists);
        }
        let values = new_object(
            &parent,
            name,
            &WPD_CONTENT_TYPE_FOLDER,
            &WPD_OBJECT_FORMAT_PROPERTIES_ONLY,
            None,
        )?;
        let mut id = PWSTR::null();
        // SAFETY: a COM call on the WPD thread; the out pointer is valid.
        unsafe {
            self.content
                .CreateObjectWithPropertiesOnly(&values, &raw mut id)
        }
        .map_err(wpd_error)?;
        let id = take_text(id)?;
        self.ids.insert(path.to_owned(), id);
        // Made just now: nothing is in it.
        self.listed.insert(path.to_owned());
        Ok(())
    }

    /// Writes the new file `path` of `len` bytes from `pieces`, saying on `said` when it is
    /// begun; the size the device has for it then.
    pub(super) fn write(
        &mut self,
        path: &str,
        file: NewFile,
        said: &flume::Sender<Said>,
        pieces: &flume::Receiver<Piece>,
    ) -> Result<u64, WriteFailure> {
        let len = file.len;
        let before = WriteFailure::before;
        let Some((folder, name)) = parent_and_name(path) else {
            return Err(before(RemoteError::ReadOnly));
        };
        if folder == "/" {
            return Err(before(RemoteError::ReadOnly));
        }
        let parent = self.resolve(&folder).map_err(before)?;
        if self.exists(path).map_err(before)? {
            return Err(before(RemoteError::Exists));
        }
        let values = new_object(
            &parent,
            name,
            &WPD_CONTENT_TYPE_GENERIC_FILE,
            &WPD_OBJECT_FORMAT_UNSPECIFIED,
            file.modified,
        )
        .map_err(before)?;
        // SAFETY: a COM call on the WPD thread; the key is static.
        unsafe { values.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, len) }
            .map_err(|e| before(wpd_error(e)))?;
        let mut stream: Option<IStream> = None;
        let mut optimal = 0u32;
        // SAFETY: a COM call on the WPD thread; the out pointers are valid, and no cookie is
        // asked for.
        unsafe {
            self.content.CreateObjectWithPropertiesAndData(
                &values,
                &raw mut stream,
                &raw mut optimal,
                std::ptr::null_mut(),
            )
        }
        .map_err(|e| before(wpd_error(e)))?;
        let Some(stream) = stream else {
            return Err(before(RemoteError::Server("no stream to write".into())));
        };
        let chunk = (optimal as usize).clamp(64 * 1024, 1024 * 1024);
        let _ = said.send(Said::Ready(chunk));
        self.pulse.beat();
        let ended = pour(&stream, len, pieces, &self.pulse).and_then(|()| {
            // SAFETY: a COM call on the WPD thread.
            unsafe { stream.Commit(STGC_DEFAULT) }.map_err(wpd_error)?;
            let data: IPortableDeviceDataStream = stream.cast().map_err(wpd_error)?;
            // SAFETY: a COM call on the WPD thread.
            take_text(unsafe { data.GetObjectID() }.map_err(wpd_error)?)
        });
        match ended {
            Ok(id) => {
                let size = self.size_of(&id);
                self.ids.insert(path.to_owned(), id);
                Ok(size.unwrap_or_else(|| {
                    log::info!("portable device: no size for a file written; taken as whole");
                    len
                }))
            }
            Err(err) => {
                if let Ok(data) = stream.cast::<IPortableDeviceDataStream>() {
                    // Ignored: the file is given up either way.
                    // SAFETY: a COM call on the WPD thread.
                    let _ = unsafe { data.Cancel() };
                }
                // Part of it may be there, under an id not known: the folder is listed again
                // to find it.
                self.listed.remove(&folder);
                Err(WriteFailure::after(err))
            }
        }
    }

    /// Deletes one file, or a folder with nothing in it.
    pub(super) fn delete(&mut self, path: &str) -> RemoteResult<()> {
        if segments(path).len() < 2 {
            // A storage, or the device itself.
            return Err(RemoteError::ReadOnly);
        }
        let id = self.resolve(path)?;
        if self.can_delete(&id) == Some(false) {
            return Err(RemoteError::Denied);
        }
        let ids = one_id(&id)?;
        let options = PORTABLE_DEVICE_DELETE_NO_RECURSION.0.cast_unsigned();
        let mut results = None;
        // SAFETY: a COM call on the WPD thread; the out pointer is valid.
        let called = unsafe { self.content.Delete(options, &ids, &raw mut results) };
        outcome(called, results.as_ref())?;
        self.forget(path);
        Ok(())
    }

    /// Gives `path` the name `name`, by setting its original file name.
    pub(super) fn rename(&mut self, path: &str, name: &str) -> RemoteResult<()> {
        let Some((folder, _)) = parent_and_name(path) else {
            return Err(RemoteError::ReadOnly);
        };
        if folder == "/" {
            return Err(RemoteError::ReadOnly);
        }
        let target = child_path(&folder, name);
        if target != path && self.exists(&target)? {
            return Err(RemoteError::Exists);
        }
        let id = self.resolve(path)?;
        // SAFETY: plain COM activation on the WPD thread.
        let values: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        let text = wide(name);
        // SAFETY: a COM call on the WPD thread; the key is static and the string outlives it.
        unsafe { values.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(text.as_ptr())) }
            .map_err(wpd_error)?;
        let id_w = wide(&id);
        // SAFETY: a COM call on the WPD thread; id_w is NUL-terminated and outlives it.
        let results = unsafe { self.properties.SetValues(PCWSTR(id_w.as_ptr()), &values) }
            .map_err(wpd_error)?;
        // The call can succeed with a property refused: each one has its own answer.
        // SAFETY: a COM call on the thread that got the results.
        let answer = unsafe { results.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) };
        if let Ok(code) = answer
            && code.is_err()
        {
            return Err(wpd_error(windows::core::Error::from(code)));
        }
        self.forget(path);
        self.ids.insert(target, id);
        Ok(())
    }

    /// Moves `path` into `folder`, under its name, with the device's own command.
    pub(super) fn move_into(&mut self, path: &str, folder: &str) -> RemoteResult<()> {
        if !self.commands()?.moves {
            return Err(RemoteError::Unsupported);
        }
        let Some((_, name)) = parent_and_name(path) else {
            return Err(RemoteError::ReadOnly);
        };
        if self.exists(&child_path(folder, name))? {
            return Err(RemoteError::Exists);
        }
        let id = self.resolve(path)?;
        let dest = wide(&self.resolve(folder)?);
        let ids = one_id(&id)?;
        let mut results = None;
        // SAFETY: a COM call on the WPD thread; dest is NUL-terminated and outlives it, and the out
        // pointer is valid.
        let called = unsafe {
            self.content
                .Move(&ids, PCWSTR(dest.as_ptr()), &raw mut results)
        };
        outcome(called, results.as_ref())?;
        self.forget(path);
        // The new object's id comes with the folder's next listing.
        self.listed.remove(folder);
        Ok(())
    }

    /// The size the device has for the object `id`.
    fn size_of(&self, id: &str) -> Option<u64> {
        let keys = keys(&[WPD_OBJECT_SIZE]).ok()?;
        let id = wide(id);
        // SAFETY: a COM call on the WPD thread; id is NUL-terminated and outlives it.
        let values = unsafe { self.properties.GetValues(PCWSTR(id.as_ptr()), &keys) }.ok()?;
        // SAFETY: a COM call on the thread that got the values.
        unsafe { values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) }.ok()
    }

    /// Whether the device lets the object `id` be deleted, when it says.
    fn can_delete(&self, id: &str) -> Option<bool> {
        let keys = keys(&[WPD_OBJECT_CAN_DELETE]).ok()?;
        let id = wide(id);
        // SAFETY: a COM call on the WPD thread; id is NUL-terminated and outlives it.
        let values = unsafe { self.properties.GetValues(PCWSTR(id.as_ptr()), &keys) }.ok()?;
        // SAFETY: a COM call on the thread that got the values.
        let can = unsafe { values.GetBoolValue(&WPD_OBJECT_CAN_DELETE) }.ok()?;
        Some(can.as_bool())
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    use super::*;

    /// The list of one object that delete and move hand to the device frees nothing it
    /// doesn't own: it once freed its string twice, and Arke closed on the first delete. No
    /// phone is needed. (A freed string ends the test's process.)
    #[test]
    fn an_object_list_keeps_its_id() {
        // SAFETY: joins this test's own thread to the MTA; left when the thread ends.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        for n in 0..200 {
            let id = format!("o{n:X}-{}", "x".repeat(n));
            let Ok(ids) = one_id(&id) else {
                // This Windows has no portable device support.
                return;
            };
            let mut value = PROPVARIANT::default();
            // SAFETY: a COM call on the thread that made the list; the out pointer is valid.
            unsafe { ids.GetAt(0, &raw mut value) }.unwrap();
            // SAFETY: every PROPVARIANT the call returns is the tagged variant.
            let tagged = unsafe { &value.Anonymous.Anonymous };
            // SAFETY: the list holds a string, put in above.
            let text = unsafe { tagged.Anonymous.pwszVal };
            // SAFETY: a NUL-terminated string, which `value` frees once it goes.
            assert_eq!(unsafe { text.to_string() }.unwrap(), id);
        }
    }
}
