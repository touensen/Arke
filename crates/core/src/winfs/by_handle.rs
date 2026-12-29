// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folder listings read through a handle to the folder (`GetFileInformationByHandleEx`), for
//! folders on this PC's drives.
//!
//! The file system is asked the same as `FindFirstFileExW` asks it, with a buffer of the same size;
//! what falls away is what `FindNextFileW` does for every item on top (a call, a lock, the record
//! copied out), and in a big folder other threads convert what was read while the next is read.
//!
//! Everything else stays with `FindFirstFileExW` ([`super::read_dir`]): file servers, which it
//! asks in fewer round trips, and whatever this can't open or read.

use std::collections::VecDeque;
use std::io;
use std::path::{Component, Path, Prefix};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::ERROR_NO_MORE_FILES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileFullDirectoryInfo,
    FileFullDirectoryRestartInfo, GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
    OPEN_EXISTING,
};
use windows::core::PCWSTR;

use super::{FindFailure, Handle, Listed, find_failure, is_network, u32_at, u64_at, win32_code};
use crate::entry::Entry;

/// What one read asks for: about 500 items with names of usual length. As much as
/// `FindFirstFileExW` asks for with large fetches, so nothing sees requests it didn't before.
const BUFFER_BYTES: usize = 64 * 1024;

/// From this read on, buffers are converted on threads of their own ([`Converters`]): about 2,000
/// items in, so a folder of usual size starts none.
const CONVERTERS_FROM: usize = 4;
/// How many threads: two, so that converting keeps up with the reads.
const CONVERTERS: usize = 2;
/// Most buffers on their way through the converters at once (half a megabyte).
const AHEAD: usize = 8;
/// `FILE_SUPPORTS_SPARSE_FILES`: the file system can store less for a file than its size.
const FILE_SUPPORTS_SPARSE_FILES: u32 = 0x40;
/// A read this long came from the disk, not from memory.
const SLOW_READ: Duration = Duration::from_millis(5);

/// Offsets in a `FILE_FULL_DIR_INFO` record (NextEntryOffset at 0, FileIndex, CreationTime,
/// LastAccessTime, LastWriteTime, ChangeTime, EndOfFile, AllocationSize, FileAttributes,
/// FileNameLength, EaSize, FileName).
mod full {
    pub(super) const NEXT: usize = 0;
    pub(super) const CREATED: usize = 8;
    pub(super) const MODIFIED: usize = 24;
    pub(super) const CHANGED: usize = 32;
    pub(super) const SIZE: usize = 40;
    /// What is stored for the file, in whole clusters. 0 for a file Windows compressed itself:
    /// its data is in a stream of its own.
    pub(super) const STORED: usize = 48;
    pub(super) const ATTRIBUTES: usize = 56;
    pub(super) const NAME_LENGTH: usize = 60;
    /// The size of the extended attributes, or the reparse tag of a reparse point.
    pub(super) const REPARSE_TAG: usize = 64;
    pub(super) const NAME: usize = 68;
}

/// Opens the folder whose items `pattern` (`dir\*`, NUL-terminated) names, and reads the first of
/// them. `None` where [`super::find_dir`] has to list it; its errors are the ones reported, but for
/// a network that is down, which would only be waited for twice.
pub(super) fn open(dir: &Path, pattern: &[u16]) -> Option<io::Result<HandleEntries>> {
    if !on_a_drive(dir) {
        return None;
    }
    // `C:\docs\`, with the separator: so the path means what it does in the pattern, where dots
    // and spaces at the end of the folder's name are not at the end of the path.
    let [folder @ .., _, _] = pattern else {
        return None;
    };
    let folder: Vec<u16> = folder.iter().copied().chain([0]).collect();
    // SAFETY: `folder` is NUL-terminated and outlives the call.
    let opened = unsafe {
        CreateFileW(
            PCWSTR(folder.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let handle = match opened {
        // SAFETY: CreateFileW returned a new handle that only this function holds.
        Ok(handle) => unsafe { Handle::new(handle) },
        Err(err) => {
            // Not found, access denied and no folder are `find_dir`'s to tell: it needs fewer
            // rights than CreateFileW asks for.
            let code = win32_code(&err);
            let down = find_failure(code) == FindFailure::Error && !matches!(code, 3 | 5 | 267);
            return down.then(|| Err(err.into()));
        }
    };
    let mut buffer = Buffer::new();
    match buffer.fill(&handle, FileFullDirectoryRestartInfo) {
        Ok(true) => {}
        Ok(false) => return None,
        Err(err) => {
            log::debug!("cannot read {} by its handle: {err}", dir.display());
            return None;
        }
    }
    let mut text = Vec::new();
    let batch = buffer.entries(&mut text)?.into_iter();
    Some(Ok(HandleEntries {
        dir: Some(handle),
        stores_less: None,
        spare: vec![buffer],
        batch,
        text,
        reads: 0,
        slow: false,
        converters: None,
        waiting: VecDeque::new(),
        failed: None,
    }))
}

/// Whether `dir` is a whole path on a drive of this PC (`C:\docs`, `\\?\C:\docs`). Not `C:` or
/// `C:docs`, which mean another folder each time, nor devices and servers.
fn on_a_drive(dir: &Path) -> bool {
    let mut parts = dir.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        && parts.next() == Some(Component::RootDir)
        && !is_network(dir)
}

/// The entries of one listing, read a buffer at a time as they're asked for. Always in the order
/// read, whichever thread converts them.
pub(super) struct HandleEntries {
    /// `None` once everything is read (or a read failed).
    dir: Option<Handle>,
    /// What [`Self::stores_less`] found.
    stores_less: Option<bool>,
    /// Buffers not in use.
    spare: Vec<Buffer>,
    /// Converted, not handed out yet.
    batch: std::vec::IntoIter<Entry>,
    /// Where names are converted ([`Listed::entry`]).
    text: Vec<u8>,
    /// Buffers read after the first.
    reads: usize,
    /// The last read took long ([`SLOW_READ`]), and so may the next.
    slow: bool,
    converters: Option<Converters>,
    /// What the converters have been given and not handed out yet, in the order read.
    waiting: VecDeque<flume::Receiver<Converted>>,
    /// Why reading ended, for after what was read before.
    failed: Option<io::Error>,
}

impl HandleEntries {
    /// The next converted entries; `None` at the end. While the converters work on what was read,
    /// the next buffers are read, so a big folder takes little more than its reads.
    fn next_batch(&mut self) -> Option<io::Result<Vec<Entry>>> {
        loop {
            if let Some(first) = self.waiting.front() {
                // Nothing is held back over a slow read: a folder on such a disk is shown as far
                // as it is read (`service::SNAPSHOT_INTERVAL`).
                let wait = self.dir.is_none() || self.slow || self.waiting.len() >= AHEAD;
                let converted = if wait {
                    first.recv().ok()
                } else {
                    first.try_recv().ok()
                };
                if let Some(Converted { entries, buffer }) = converted {
                    self.waiting.pop_front();
                    self.spare.push(buffer);
                    return Some(entries.ok_or_else(|| self.give_up()));
                }
                if wait {
                    // Its converter is gone, which only a panic does.
                    return Some(Err(self.give_up()));
                }
            }
            let Some(dir) = &self.dir else {
                return self.failed.take().map(Err);
            };
            let mut buffer = self.spare.pop().unwrap_or_else(Buffer::new);
            let started = Instant::now();
            match buffer.fill(dir, FileFullDirectoryInfo) {
                Ok(true) => {}
                Ok(false) => {
                    self.finish();
                    continue;
                }
                Err(err) => {
                    self.finish();
                    self.failed = Some(err.into());
                    continue;
                }
            }
            self.slow = started.elapsed() > SLOW_READ;
            self.reads += 1;
            if self.reads == CONVERTERS_FROM {
                self.converters = Converters::start();
            }
            if let Some(converters) = &self.converters {
                self.waiting.push_back(converters.convert(buffer));
            } else {
                let entries = buffer.entries(&mut self.text);
                self.spare.push(buffer);
                return Some(entries.ok_or_else(|| self.give_up()));
            }
        }
    }

    /// Whether this folder's file system can store less for a file than its size. The driver of a
    /// virtual drive that can't may say nothing is stored for any file. Asked at the first file
    /// it matters for, so most folders never ask.
    fn stores_less(&mut self) -> bool {
        let dir = self.dir.as_ref();
        *self.stores_less.get_or_insert_with(|| {
            let mut flags = 0u32;
            // SAFETY: `dir` is an open folder; `flags` is valid for the call.
            dir.is_some_and(|dir| unsafe {
                GetVolumeInformationByHandleW(*dir.0, None, None, None, Some(&raw mut flags), None)
                    .is_ok()
            }) && flags & FILE_SUPPORTS_SPARSE_FILES != 0
        })
    }

    /// Closes the folder: there is no more to read in it. What the converters still have may need
    /// [`Self::stores_less`], which can't be asked after this.
    fn finish(&mut self) {
        if !self.waiting.is_empty() {
            self.stores_less();
        }
        self.dir = None;
    }

    /// Ends the listing: the file system answered with something that isn't a list of records.
    fn give_up(&mut self) -> io::Error {
        self.dir = None;
        self.waiting.clear();
        self.failed = None;
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the folder's records are unreadable",
        )
    }
}

/// Threads that turn the buffers of one big folder into entries. They end with the listing.
struct Converters(flume::Sender<Job>);

/// A buffer to convert, and where to send the result.
struct Job {
    buffer: Buffer,
    done: flume::Sender<Converted>,
}

/// A buffer's entries ([`Buffer::entries`]), and the buffer to use again.
struct Converted {
    entries: Option<Vec<Entry>>,
    buffer: Buffer,
}

impl Converters {
    /// `None` where there are no cores to spare for them, or no threads to be had: the buffers
    /// are then converted as they're read.
    fn start() -> Option<Self> {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        if cores < CONVERTERS + 2 {
            return None;
        }
        let (jobs, queue) = flume::unbounded::<Job>();
        for _ in 0..CONVERTERS {
            let queue = queue.clone();
            let started = std::thread::Builder::new()
                .name("list-convert".into())
                .spawn(move || {
                    let mut text = Vec::new();
                    for Job { buffer, done } in queue {
                        let entries = buffer.entries(&mut text);
                        // Ignored: the listing was given up.
                        let _ = done.send(Converted { entries, buffer });
                    }
                });
            if let Err(err) = started {
                log::warn!("no thread to help with a big folder: {err}");
                return None;
            }
        }
        Some(Self(jobs))
    }

    /// Has `buffer` converted; the result arrives on what is returned.
    fn convert(&self, buffer: Buffer) -> flume::Receiver<Converted> {
        let (done, converted) = flume::bounded(1);
        // Ignored: with the converters gone nobody answers, which the listing sees.
        let _ = self.0.send(Job { buffer, done });
        converted
    }
}

impl Iterator for HandleEntries {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(mut entry) = self.batch.next() {
                entry.packed = entry.packed && self.stores_less();
                return Some(Ok(entry));
            }
            match self.next_batch()? {
                Ok(batch) => self.batch = batch.into_iter(),
                Err(err) => return Some(Err(err)),
            }
        }
    }
}

/// What one read brings. `u64`s, since the records start on multiples of 8.
struct Buffer(Vec<u64>);

impl Buffer {
    fn new() -> Self {
        Self(vec![0; BUFFER_BYTES / 8])
    }

    /// Reads the next records of `dir` (its first ones with [`FileFullDirectoryRestartInfo`]).
    /// Returns whether there were any.
    fn fill(
        &mut self,
        dir: &Handle,
        class: FILE_INFO_BY_HANDLE_CLASS,
    ) -> windows::core::Result<bool> {
        // How much was written isn't told. A file system that says yes and writes nothing would
        // leave the last read's records to be listed again: without a name they are none.
        self.0[full::NAME_LENGTH / 8] = 0;
        // SAFETY: `dir` is an open folder, and the buffer is of the size passed.
        let read = unsafe {
            GetFileInformationByHandleEx(
                *dir.0,
                class,
                self.0.as_mut_ptr().cast(),
                BUFFER_BYTES as u32,
            )
        };
        match read {
            Ok(()) => Ok(u32_at(self.bytes(), full::NAME_LENGTH) != Some(0)),
            Err(err) if err.code() == ERROR_NO_MORE_FILES.to_hresult() => Ok(false),
            Err(err) => Err(err),
        }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the same initialized memory, as bytes.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 8) }
    }

    fn units(&self) -> &[u16] {
        // SAFETY: the same initialized memory, as UTF-16 units; a `u64` is aligned for them.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 4) }
    }

    /// The entries of the records read, in order. `None` if they don't read as such (offsets that
    /// don't fit); nothing is ever read past the buffer.
    fn entries(&self, text: &mut Vec<u8>) -> Option<Vec<Entry>> {
        let (raw, units) = (self.bytes(), self.units());
        let mut entries = Vec::with_capacity(count(raw)?);
        let mut at = 0usize;
        loop {
            let head: &[u8] = raw.get(at..)?.first_chunk::<{ full::NAME }>()?;
            // In units: records and the name in them start at even bytes.
            let start = at / 2 + full::NAME / 2;
            let len = u32_at(head, full::NAME_LENGTH)? as usize / 2;
            let size = u64_at(head, full::SIZE)?;
            let listed = Listed {
                name: units.get(start..start + len)?,
                attributes: u32_at(head, full::ATTRIBUTES)?,
                reparse_tag: u32_at(head, full::REPARSE_TAG)?,
                size,
                packed: u64_at(head, full::STORED)? < size,
                modified: u64_at(head, full::MODIFIED)?,
                created: u64_at(head, full::CREATED)?,
                changed: u64_at(head, full::CHANGED)?,
            };
            entries.extend(listed.entry(text));
            let next = u32_at(head, full::NEXT)? as usize;
            if next == 0 {
                return Some(entries);
            }
            at += next;
        }
    }
}

/// How many records `raw` holds. `None` if one starts before the end of the one before it, at an
/// odd place or past the end.
fn count(raw: &[u8]) -> Option<usize> {
    let (mut at, mut count) = (0usize, 1usize);
    loop {
        let next = u32_at(raw, at)? as usize;
        if next == 0 {
            return Some(count);
        }
        if next < full::NAME || !next.is_multiple_of(2) {
            return None;
        }
        at += next;
        count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use crate::wide;

    /// A `FILE_FULL_DIR_INFO` record: name, size, attributes, reparse tag.
    type Record<'a> = (&'a str, u64, u32, u32);

    /// 2025-11-29 02:00:00 UTC, an hour later and two, as FILETIMEs.
    const CREATED: u64 = 134_088_552_000_000_000;
    const MODIFIED: u64 = CREATED + 36_000_000_000;
    const CHANGED: u64 = MODIFIED + 36_000_000_000;

    /// A buffer as the kernel fills it: records on multiples of 8, what was there before after
    /// the last one.
    fn filled(records: &[Record]) -> Buffer {
        let mut raw = vec![0xAAu8; BUFFER_BYTES];
        let mut at = 0;
        for (ix, (name, size, attributes, tag)) in records.iter().enumerate() {
            let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let len = (full::NAME + name.len()).next_multiple_of(8);
            let next = if ix + 1 == records.len() { 0 } else { len };
            let mut put = |offset: usize, bytes: &[u8]| {
                raw[at + offset..at + offset + bytes.len()].copy_from_slice(bytes);
            };
            put(full::NEXT, &(next as u32).to_le_bytes());
            put(full::CREATED, &CREATED.to_le_bytes());
            put(full::MODIFIED, &MODIFIED.to_le_bytes());
            put(full::CHANGED, &CHANGED.to_le_bytes());
            put(full::SIZE, &size.to_le_bytes());
            put(full::STORED, &size.to_le_bytes());
            put(full::ATTRIBUTES, &attributes.to_le_bytes());
            put(full::NAME_LENGTH, &(name.len() as u32).to_le_bytes());
            put(full::REPARSE_TAG, &tag.to_le_bytes());
            put(full::NAME, &name);
            at += len;
        }
        from_bytes(&raw)
    }

    fn from_bytes(raw: &[u8]) -> Buffer {
        let words = raw.as_chunks::<8>().0;
        Buffer(words.iter().map(|word| u64::from_ne_bytes(*word)).collect())
    }

    fn set(buffer: &mut Buffer, at: usize, value: u32) {
        let mut raw = buffer.bytes().to_vec();
        raw[at..at + 4].copy_from_slice(&value.to_le_bytes());
        *buffer = from_bytes(&raw);
    }

    /// The offsets used to read the records are the SDK's.
    #[test]
    fn record_offsets_match_the_sdk() {
        use std::mem::offset_of;
        use windows::Win32::Storage::FileSystem::FILE_FULL_DIR_INFO as Info;
        assert_eq!(offset_of!(Info, NextEntryOffset), full::NEXT);
        assert_eq!(offset_of!(Info, CreationTime), full::CREATED);
        assert_eq!(offset_of!(Info, LastWriteTime), full::MODIFIED);
        assert_eq!(offset_of!(Info, ChangeTime), full::CHANGED);
        assert_eq!(offset_of!(Info, EndOfFile), full::SIZE);
        assert_eq!(offset_of!(Info, AllocationSize), full::STORED);
        assert_eq!(offset_of!(Info, FileAttributes), full::ATTRIBUTES);
        assert_eq!(offset_of!(Info, FileNameLength), full::NAME_LENGTH);
        assert_eq!(offset_of!(Info, EaSize), full::REPARSE_TAG);
        assert_eq!(offset_of!(Info, FileName), full::NAME);
    }

    /// Records become entries in their order, without `.` and `..`: folders and links have no
    /// size, and only a name surrogate (a junction, not a cloud placeholder) is a link.
    #[test]
    fn records_become_entries() {
        const ARCHIVE: u32 = 0x20;
        const DIRECTORY: u32 = 0x10;
        const REPARSE: u32 = 0x400;
        let buffer = filled(&[
            (".", 0, DIRECTORY, 0),
            ("..", 0, DIRECTORY, 0),
            ("報告 2026.docx", 5_000_000_000, ARCHIVE, 0),
            ("Sub", 4096, DIRECTORY, 0),
            ("junction", 0, DIRECTORY | REPARSE, 0xA000_0003),
            ("cloud.txt", 7, ARCHIVE | REPARSE, 0x9000_001A),
            ("with attributes.txt", 8, ARCHIVE, 0xA000_0003),
        ]);
        let entries = buffer.entries(&mut Vec::new()).unwrap();
        let found: Vec<(&str, EntryKind, u64)> =
            entries.iter().map(|e| (&*e.name, e.kind, e.size)).collect();
        assert_eq!(
            found,
            [
                ("報告 2026.docx", EntryKind::File, 5_000_000_000),
                ("Sub", EntryKind::Dir, 0),
                ("junction", EntryKind::Link { is_dir: true }, 0),
                ("cloud.txt", EntryKind::File, 7),
                ("with attributes.txt", EntryKind::File, 8),
            ]
        );
        let time = crate::time::system_time_from_filetime;
        assert_eq!(entries[0].modified, time(MODIFIED));
        assert_eq!(entries[0].created, time(CREATED));
        assert_eq!(entries[0].changed, time(CHANGED));
        assert_eq!(entries[3].attributes, ARCHIVE | REPARSE);
    }

    /// A file whose dates are all set back, as a copy or a program that keeps old dates leaves
    /// it, still says when it came.
    #[test]
    fn a_file_with_old_dates_says_when_it_came() {
        use std::os::windows::fs::FileTimesExt as _;
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path();
        let file = std::fs::File::create(dir.join("old.txt")).unwrap();
        let old = crate::time::system_time_from_filetime(CREATED).unwrap();
        let dates = std::fs::FileTimes::new().set_modified(old).set_created(old);
        file.set_times(dates).unwrap();
        drop(file);
        let mut listing = open(dir, &wide(dir.join("*"))).unwrap().unwrap();
        let entry = listing.next().unwrap().unwrap();
        assert_eq!((entry.modified, entry.created), (Some(old), Some(old)));
        assert!(entry.last_changed() > Some(old));
    }

    /// A buffer that doesn't read as records is refused, and never read past its end.
    #[test]
    fn unreadable_records_are_refused() {
        let good = || filled(&[("a.txt", 1, 0x20, 0), ("b.txt", 2, 0x20, 0)]);
        assert_eq!(good().entries(&mut Vec::new()).unwrap().len(), 2);
        let end = BUFFER_BYTES as u32;
        for (at, value, why) in [
            (full::NEXT, 8, "the next record inside this one"),
            (full::NEXT, 81, "the next record at an odd place"),
            (full::NEXT, end, "the next record past the end"),
            (full::NEXT, end - 8, "the next record cut off"),
            (full::NEXT, u32::MAX - 1, "the next record far away"),
            (full::NAME_LENGTH, end, "a name past the end"),
            (full::NAME_LENGTH, u32::MAX, "a name of 4 GB"),
        ] {
            let mut bad = good();
            set(&mut bad, at, value);
            assert!(bad.entries(&mut Vec::new()).is_none(), "{why}");
        }
    }

    /// A big folder is converted on threads where there are cores for them, in order, with a
    /// handful of buffers used over and over, and its handle is closed at the end.
    #[test]
    fn a_big_folder_is_converted_on_threads_in_order() {
        const ITEMS: usize = 1200;
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path();
        crate::winfs::tests::fill(dir, ITEMS);
        let mut listing = open(dir, &wide(dir.join("*"))).unwrap().unwrap();
        let names: Vec<String> = listing
            .by_ref()
            .map(|e| e.unwrap().name.to_string())
            .collect();
        assert_eq!(names.len(), ITEMS);
        assert!(names.is_sorted());
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        assert_eq!(listing.converters.is_some(), cores >= CONVERTERS + 2);
        assert!(listing.dir.is_none());
        assert!(listing.waiting.is_empty());
        assert!(listing.spare.len() <= AHEAD + 1);
    }

    /// What the converters were given and lost ends the list with an error, rather than leaving a
    /// gap in it or waiting forever; a failed read is told after what was read before it.
    #[test]
    fn a_listing_that_breaks_off_says_so() {
        let broken = |waiting: VecDeque<flume::Receiver<Converted>>| HandleEntries {
            dir: None,
            stores_less: None,
            spare: Vec::new(),
            batch: Vec::new().into_iter(),
            text: Vec::new(),
            reads: 0,
            slow: false,
            converters: None,
            waiting,
            failed: Some(io::ErrorKind::NotFound.into()),
        };
        let converted = |name: &str| {
            let buffer = filled(&[(name, 1, 0x20, 0)]);
            let (done, converted) = flume::bounded(1);
            let entries = buffer.entries(&mut Vec::new());
            assert!(done.send(Converted { entries, buffer }).is_ok());
            converted
        };
        let told = |listing: HandleEntries| -> Vec<Result<String, io::ErrorKind>> {
            listing
                .map(|e| e.map(|e| e.name.to_string()).map_err(|e| e.kind()))
                .collect()
        };
        let (_, lost) = flume::bounded(1);
        assert_eq!(
            told(broken([converted("a"), lost, converted("c")].into())),
            [Ok("a".to_owned()), Err(io::ErrorKind::InvalidData)]
        );
        assert_eq!(
            told(broken([converted("a"), converted("b")].into())),
            [
                Ok("a".to_owned()),
                Ok("b".to_owned()),
                Err(io::ErrorKind::NotFound)
            ]
        );
    }

    /// Folders on this PC's drives are read by handle. The others, and what isn't a folder, are
    /// left to `FindFirstFileExW`.
    #[test]
    fn only_folders_on_drives_are_read_by_handle() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        let open = |dir: &Path| open(dir, &wide(dir.join("*")));
        let listed = |dir: &Path| open(dir).map(|entries| entries.unwrap().count());
        assert_eq!(listed(dir), Some(1));
        assert_eq!(listed(&crate::path::verbatim(dir)), Some(1));
        assert_eq!(listed(&dir.join("a.txt")), None, "a file");
        assert_eq!(listed(&dir.join("missing")), None);
        for elsewhere in ["C:", "C:docs", "docs", r"\\.\pipe\", r"\\nas-014\share"] {
            assert!(!on_a_drive(Path::new(elsewhere)), "{elsewhere}");
        }
        assert!(on_a_drive(Path::new(r"C:\")) || is_network(Path::new(r"C:\")));
    }
}
