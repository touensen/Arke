// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows' own libarchive, `System32\archiveint.dll`, loaded at run time.
//!
//! Windows 11 23H2 added it for Explorer's RAR / 7z / tar.xz support, and it exports the normal
//! libarchive C API by name. Using it in-process instead of `tar.exe` matters for names:
//! `archive_entry_pathname_w` returns UTF-16, while tar.exe's front end goes through the ANSI code
//! page (a zh-TW system can't extract Simplified Chinese or Korean names with it).
//!
//! Only the reading side is used, and entries are written by the shared code in `archive.rs`, so
//! libarchive never touches the destination. Compression filters are enabled one by one instead
//! of `archive_read_support_filter_all`, which would also allow filters that run external
//! programs (lrzip, lzop, grzip) found on `PATH`.
//!
//! The archive's own files are opened here too ([`Input`]). libarchive opens them so that every
//! process started meanwhile inherits the handle: a menu host started while something was taken
//! out kept the archive in use for as long as it ran (#2889).

use super::contents::{Each, Found, FoundKind};
use super::{
    ArchiveError, ArchiveKind, ArchiveListing, ExtractOptions, ExtractProgress, ExtractSummary,
    Place, Places, SystemReaderError, Verified, Watch, cancelled, dates,
    rar_sums::{self, Stated},
    rar_volumes, shortlist,
    split::SplitFile,
};
use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{PCSTR, w};

/// `struct archive` (opaque).
#[repr(C)]
pub(super) struct RawArchive {
    _opaque: [u8; 0],
}

/// `struct archive_entry` (opaque).
#[repr(C)]
pub(super) struct RawEntry {
    _opaque: [u8; 0],
}

const ARCHIVE_EOF: c_int = 1;
const ARCHIVE_OK: c_int = 0;
const ARCHIVE_WARN: c_int = -20;
/// After this, libarchive aborts the process if anything but `archive_error_string` or
/// `archive_read_free` is called on the handle (its state check calls abort()).
const ARCHIVE_FATAL: c_int = -30;
/// File type bits of `archive_entry_filetype` (an `unsigned short` mode on Windows).
const AE_IFMT: u16 = 0o170_000;
const AE_IFREG: u16 = 0o100_000;
const AE_IFDIR: u16 = 0o040_000;
/// libarchive's read buffer per volume.
const BLOCK_SIZE: usize = 64 * 1024;

/// Declares the functions used, loaded by name from the DLL.
macro_rules! api {
    ($($field:ident: fn($($arg:ty),*) -> $ret:ty = $symbol:literal;)*) => {
        /// The libarchive functions Arke uses, resolved from archiveint.dll.
        pub(super) struct Api {
            $($field: unsafe extern "C" fn($($arg),*) -> $ret,)*
        }

        impl Api {
            fn load() -> Option<Self> {
                // SAFETY: plain DLL load restricted to System32 (no current-directory or PATH
                // search, so no planted copy). The module is never freed: the function pointers
                // below live for the rest of the process.
                let module = unsafe {
                    LoadLibraryExW(w!("archiveint.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                }
                .ok()?;
                Some(Self {
                    $($field: {
                        // SAFETY: the name is a NUL-terminated literal and the module is loaded.
                        let proc = unsafe {
                            GetProcAddress(module, PCSTR(concat!($symbol, "\0").as_ptr()))
                        }?;
                        // SAFETY: the signature is the one in libarchive's public archive.h /
                        // archive_entry.h (3.x, a stable C ABI; x64 and ARM64 each have one C
                        // calling convention, so `extern "C"` matches the DLL on both).
                        unsafe {
                            std::mem::transmute::<
                                unsafe extern "system" fn() -> isize,
                                unsafe extern "C" fn($($arg),*) -> $ret,
                            >(proc)
                        }
                    },)*
                })
            }
        }
    };
}

api! {
    read_new: fn() -> *mut RawArchive = "archive_read_new";
    read_free: fn(*mut RawArchive) -> c_int = "archive_read_free";
    support_format_rar: fn(*mut RawArchive) -> c_int = "archive_read_support_format_rar";
    support_format_rar5: fn(*mut RawArchive) -> c_int = "archive_read_support_format_rar5";
    support_format_tar: fn(*mut RawArchive) -> c_int = "archive_read_support_format_tar";
    support_filter_xz: fn(*mut RawArchive) -> c_int = "archive_read_support_filter_xz";
    support_filter_bzip2: fn(*mut RawArchive) -> c_int = "archive_read_support_filter_bzip2";
    support_filter_zstd: fn(*mut RawArchive) -> c_int = "archive_read_support_filter_zstd";
    set_seek_callback: fn(*mut RawArchive, SeekCallback) -> c_int
        = "archive_read_set_seek_callback";
    open: fn(*mut RawArchive, *mut c_void, *const c_void, ReadCallback, *const c_void) -> c_int
        = "archive_read_open";
    next_header: fn(*mut RawArchive, *mut *mut RawEntry) -> c_int = "archive_read_next_header";
    read_data: fn(*mut RawArchive, *mut c_void, usize) -> isize = "archive_read_data";
    error_string: fn(*mut RawArchive) -> *const c_char = "archive_error_string";
    filter_bytes: fn(*mut RawArchive, c_int) -> i64 = "archive_filter_bytes";
    has_encrypted_entries: fn(*mut RawArchive) -> c_int
        = "archive_read_has_encrypted_entries";
    entry_pathname_w: fn(*mut RawEntry) -> *const u16 = "archive_entry_pathname_w";
    entry_pathname: fn(*mut RawEntry) -> *const c_char = "archive_entry_pathname";
    entry_size: fn(*mut RawEntry) -> i64 = "archive_entry_size";
    entry_filetype: fn(*mut RawEntry) -> u16 = "archive_entry_filetype";
    entry_hardlink: fn(*mut RawEntry) -> *const c_char = "archive_entry_hardlink";
    entry_hardlink_w: fn(*mut RawEntry) -> *const u16 = "archive_entry_hardlink_w";
    entry_is_encrypted: fn(*mut RawEntry) -> c_int = "archive_entry_is_encrypted";
    entry_mtime_is_set: fn(*mut RawEntry) -> c_int = "archive_entry_mtime_is_set";
    entry_mtime: fn(*mut RawEntry) -> i64 = "archive_entry_mtime";
    entry_mtime_nsec: fn(*mut RawEntry) -> c_long = "archive_entry_mtime_nsec";
}

/// `archive_read_callback`: points the last argument at the next bytes; how many there are, 0 at
/// the end, -1 on an error.
type ReadCallback = unsafe extern "C" fn(*mut RawArchive, *mut c_void, *mut *const c_void) -> isize;
/// `archive_seek_callback`: where it is afterwards, or an error code.
type SeekCallback = unsafe extern "C" fn(*mut RawArchive, *mut c_void, i64, c_int) -> i64;

/// The files libarchive reads, one after the other.
struct Input {
    file: SplitFile,
    /// What libarchive was given last; it stays as it is until libarchive asks for more.
    block: Vec<u8>,
    /// Why reading failed, which libarchive isn't told.
    failed: Option<io::Error>,
}

impl Input {
    fn new(volumes: Vec<PathBuf>) -> Result<Self, ArchiveError> {
        Ok(Self {
            file: SplitFile::joined(volumes)?,
            block: vec![0; BLOCK_SIZE],
            failed: None,
        })
    }

    unsafe extern "C" fn read(
        _: *mut RawArchive,
        data: *mut c_void,
        block: *mut *const c_void,
    ) -> isize {
        // SAFETY: `data` is the `Input` the archive was opened with. It outlives the archive, and
        // is used by nothing else while libarchive runs.
        let input = unsafe { &mut *data.cast::<Self>() };
        let read = loop {
            match input.file.read(&mut input.block) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                read => break read,
            }
        };
        match read {
            Ok(n) => {
                // SAFETY: libarchive passes a valid place for the pointer.
                unsafe { block.write(input.block.as_ptr().cast()) };
                isize::try_from(n).unwrap_or(-1)
            }
            Err(e) => {
                input.failed = Some(e);
                -1
            }
        }
    }

    unsafe extern "C" fn seek(
        _: *mut RawArchive,
        data: *mut c_void,
        offset: i64,
        whence: c_int,
    ) -> i64 {
        // SAFETY: as in `read`.
        let input = unsafe { &mut *data.cast::<Self>() };
        let to = match whence {
            1 => SeekFrom::Current(offset),
            2 => SeekFrom::End(offset),
            _ => SeekFrom::Start(u64::try_from(offset).unwrap_or(0)),
        };
        match input.file.seek(to) {
            Ok(at) => i64::try_from(at).unwrap_or_else(|_| i64::from(ARCHIVE_FATAL)),
            Err(e) => {
                input.failed = Some(e);
                i64::from(ARCHIVE_FATAL)
            }
        }
    }
}

/// The DLL's API, loaded once; `None` before Windows 11 23H2 (or if an export is missing).
pub(super) fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref()
}

/// What an entry is, as far as extraction cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryType {
    File,
    Dir,
    /// Symlinks, hard links, devices: skipped.
    Other,
}

/// One entry's header, copied out before the next `next_header` invalidates it.
struct Header {
    /// UTF-8 when libarchive had a Unicode name, otherwise its ANSI bytes.
    name: Vec<u8>,
    size: u64,
    kind: EntryType,
    encrypted: bool,
    modified: Option<std::time::SystemTime>,
}

/// An open `struct archive`, freed on drop.
struct Reader<'a> {
    api: &'static Api,
    raw: *mut RawArchive,
    /// What `raw` reads, from `Box::into_raw`; freed after it.
    input: *mut Input,
    /// Compressed bytes consumed so far, for progress (updated as data is read).
    position: Arc<AtomicU64>,
    /// A header has been read (errors before that mean "not this format").
    started: bool,
    /// A call returned ARCHIVE_FATAL: only error_string and free are allowed from now on.
    fatal: bool,
    decode_legacy: &'a dyn Fn(&[u8]) -> String,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // Its status is ignored: the handle is gone either way, and nothing is left to do.
        // SAFETY: `raw` came from archive_read_new and is freed exactly once, here.
        unsafe { (self.api.read_free)(self.raw) };
        // SAFETY: `input` came from Box::into_raw, and `raw`, the only other user, is gone.
        drop(unsafe { Box::from_raw(self.input) });
    }
}

impl<'a> Reader<'a> {
    fn open(
        api: &'static Api,
        kind: ArchiveKind,
        volumes: &[PathBuf],
        decode_legacy: &'a dyn Fn(&[u8]) -> String,
    ) -> Result<Self, ArchiveError> {
        let input = Box::new(Input::new(volumes.to_vec())?);
        // SAFETY: no preconditions; null is handled below.
        let raw = unsafe { (api.read_new)() };
        if raw.is_null() {
            return Err(ArchiveError::CorruptSystem {
                source: SystemReaderError {
                    code: -30,
                    message: "archive_read_new failed".into(),
                },
            });
        }
        let mut reader = Self {
            api,
            raw,
            input: Box::into_raw(input),
            position: Arc::default(),
            started: false,
            fatal: false,
            decode_legacy,
        };
        let enable: &[unsafe extern "C" fn(*mut RawArchive) -> c_int] = match kind {
            ArchiveKind::Rar => &[api.support_format_rar, api.support_format_rar5],
            ArchiveKind::TarXz => &[api.support_format_tar, api.support_filter_xz],
            ArchiveKind::TarBz2 => &[api.support_format_tar, api.support_filter_bzip2],
            ArchiveKind::TarZst => &[api.support_format_tar, api.support_filter_zstd],
            ArchiveKind::Zip | ArchiveKind::Tar | ArchiveKind::TarGz | ArchiveKind::SevenZip => &[],
        };
        for support in enable {
            // SAFETY: `raw` is a fresh, unopened read handle.
            let status = unsafe { support(raw) };
            // ARCHIVE_WARN means "built without the library, will run an external program
            // instead"; refuse rather than run whatever `xz` is on PATH.
            if status != ARCHIVE_OK {
                return Err(ArchiveError::SystemUnsupported {
                    format: kind.label(),
                    source: reader.error(status),
                });
            }
        }
        // Lets it pass over content instead of reading it.
        // SAFETY: `raw` is an unopened read handle.
        unsafe { (api.set_seek_callback)(raw, Input::seek) };
        // SAFETY: as above. `input` lives until after `raw` is freed; there is nothing to do as it
        // is opened or closed, so those callbacks are null.
        let status = unsafe {
            (api.open)(
                raw,
                reader.input.cast(),
                std::ptr::null(),
                Input::read,
                std::ptr::null(),
            )
        };
        if status != ARCHIVE_OK && status != ARCHIVE_WARN {
            reader.fatal |= status == ARCHIVE_FATAL;
            return Err(reader.classify(kind, status, true));
        }
        Ok(reader)
    }

    /// The current error as reported by libarchive.
    fn error(&self, code: c_int) -> SystemReaderError {
        // SAFETY: `input` is valid, and libarchive, its only other user, isn't running.
        if let Some(failed) = unsafe { &(*self.input).failed } {
            return SystemReaderError {
                code,
                message: failed.to_string(),
            };
        }
        // SAFETY: `raw` is valid; the string (if any) is NUL-terminated and owned by the handle.
        let text = unsafe { (self.api.error_string)(self.raw) };
        let message = if text.is_null() {
            format!("libarchive error {code}")
        } else {
            // SAFETY: non-null and NUL-terminated (see above); copied before the next call.
            let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
            match std::str::from_utf8(bytes) {
                Ok(s) => s.to_owned(),
                Err(_) => (self.decode_legacy)(bytes),
            }
        };
        SystemReaderError { code, message }
    }

    /// Whether the DLL can tell encrypted entries of this format. The one in Windows 10 can't in a
    /// RAR5, and gives their encrypted bytes as the content. Asked after an entry was read.
    fn knows_encryption(&self) -> bool {
        /// `ARCHIVE_READ_FORMAT_ENCRYPTION_UNSUPPORTED`
        const UNSUPPORTED: c_int = -2;
        // SAFETY: `raw` is valid and not in the fatal state (checked first).
        !self.fatal && unsafe { (self.api.has_encrypted_entries)(self.raw) } != UNSUPPORTED
    }

    /// Turns a failed open / header read into the most specific error.
    fn classify(&self, kind: ArchiveKind, code: c_int, opening: bool) -> ArchiveError {
        let source = self.error(code);
        // SAFETY: `raw` is valid and not in the fatal state (checked first).
        let encrypted = !self.fatal && unsafe { (self.api.has_encrypted_entries)(self.raw) } > 0;
        if encrypted || source.message.to_ascii_lowercase().contains("encrypt") {
            ArchiveError::Locked {
                format: kind.label(),
            }
        } else if opening {
            ArchiveError::NotSystemFormat {
                format: kind.label(),
                source,
            }
        } else {
            ArchiveError::CorruptSystem { source }
        }
    }

    fn next(&mut self, kind: ArchiveKind) -> Result<Option<Header>, ArchiveError> {
        if self.fatal {
            return Err(ArchiveError::CorruptSystem {
                source: self.error(ARCHIVE_FATAL),
            });
        }
        let mut entry = std::ptr::null_mut();
        // SAFETY: `raw` is open and not fatal; `entry` receives a pointer owned by the handle.
        let status = unsafe { (self.api.next_header)(self.raw, &raw mut entry) };
        self.fatal |= status == ARCHIVE_FATAL;
        self.update_position();
        match status {
            ARCHIVE_EOF => return Ok(None),
            // A warning (e.g. a name that doesn't fit the ANSI code page) still gives a usable
            // entry; the wide name below is unaffected.
            ARCHIVE_OK | ARCHIVE_WARN if !entry.is_null() => {}
            // Failing on the first header means the format wasn't recognized after all.
            status => return Err(self.classify(kind, status, !self.started)),
        }
        // SAFETY: `entry` is valid until the next next_header call, and every string it returns
        // is NUL-terminated and copied out before then.
        Ok(Some(unsafe { self.header(entry) }))
    }

    /// Copies an entry's fields.
    ///
    /// # Safety
    /// `entry` must be the entry returned by the last successful `next_header` on this handle.
    unsafe fn header(&self, entry: *mut RawEntry) -> Header {
        let api = self.api;
        // SAFETY: `entry` is the current entry (the function contract); the wide and narrow
        // strings libarchive returns for it are NUL-terminated and owned by the entry.
        let wide = unsafe { (api.entry_pathname_w)(entry) };
        let name = if wide.is_null() {
            // No Unicode form: libarchive's bytes are in the ANSI code page, which
            // safe_relative_path decodes with the legacy decoder.
            // SAFETY: as above.
            let narrow = unsafe { (api.entry_pathname)(entry) };
            if narrow.is_null() {
                Vec::new()
            } else {
                // SAFETY: as above; non-null.
                unsafe { CStr::from_ptr(narrow) }.to_bytes().to_vec()
            }
        } else {
            let mut len = 0;
            // SAFETY: as above; every unit up to the terminating NUL is inside the name.
            while unsafe { wide.wrapping_add(len).read() } != 0 {
                len += 1;
            }
            // SAFETY: the `len` units before the NUL were just read.
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) }).into_bytes()
        };
        // SAFETY: as above.
        let hardlink_w = unsafe { (api.entry_hardlink_w)(entry) };
        // Asked only when there is no wide link name, as before.
        let hardlink = !hardlink_w.is_null() || {
            // SAFETY: as above.
            let narrow = unsafe { (api.entry_hardlink)(entry) };
            !narrow.is_null()
        };
        // SAFETY: as above.
        let filetype = unsafe { (api.entry_filetype)(entry) };
        let kind = match filetype & AE_IFMT {
            _ if hardlink => EntryType::Other,
            AE_IFREG => EntryType::File,
            AE_IFDIR => EntryType::Dir,
            _ => EntryType::Other,
        };
        // SAFETY: as above.
        let size = unsafe { (api.entry_size)(entry) };
        // SAFETY: as above.
        let encrypted = unsafe { (api.entry_is_encrypted)(entry) } != 0;
        // SAFETY: as above.
        let dated = unsafe { (api.entry_mtime_is_set)(entry) } != 0;
        // SAFETY: as above.
        let secs = unsafe { (api.entry_mtime)(entry) };
        // SAFETY: as above.
        let nanos = unsafe { (api.entry_mtime_nsec)(entry) };
        let modified = dated
            .then(|| dates::from_unix(secs, u32::try_from(nanos).unwrap_or(0)))
            .flatten();
        Header {
            name,
            size: u64::try_from(size).unwrap_or(0),
            kind,
            encrypted,
            modified,
        }
    }

    /// Decodes the rest of the current entry for nothing, where going on would do so anyway
    /// ([`reads_through`]): libarchive does it in one call, which neither stops nor says how far it
    /// is. What is wrong with the data is left for the next call to say.
    fn pass_over(&mut self, watch: Watch<'_>) {
        let mut buf = vec![0u8; BLOCK_SIZE];
        while !watch.cancel.load(Ordering::Relaxed) && self.read(&mut buf).is_ok_and(|n| n > 0) {
            (watch.tick)(self.position.load(Ordering::Relaxed));
        }
    }

    fn update_position(&self) {
        if self.fatal {
            return;
        }
        // SAFETY: `raw` is valid and not fatal; -1 is the raw (compressed) end of the filters.
        let bytes = unsafe { (self.api.filter_bytes)(self.raw, -1) };
        self.position
            .store(u64::try_from(bytes).unwrap_or(0), Ordering::Relaxed);
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.fatal {
            return Err(io::Error::other(self.error(ARCHIVE_FATAL)));
        }
        // SAFETY: `buf` is valid for `buf.len()` writable bytes; libarchive writes at most that.
        let n = unsafe { (self.api.read_data)(self.raw, buf.as_mut_ptr().cast(), buf.len()) };
        let Ok(n) = usize::try_from(n) else {
            let code = c_int::try_from(n).unwrap_or(ARCHIVE_FATAL);
            self.fatal |= code == ARCHIVE_FATAL;
            return Err(io::Error::other(self.error(code)));
        };
        self.update_position();
        Ok(n)
    }
}

fn volumes_for(kind: ArchiveKind, path: &Path) -> Vec<PathBuf> {
    if kind == ArchiveKind::Rar {
        rar_volumes(path)
    } else {
        vec![path.to_path_buf()]
    }
}

/// The size of all the files there are to read, which progress is measured against.
pub(super) fn size(kind: ArchiveKind, path: &Path) -> u64 {
    volumes_for(kind, path)
        .iter()
        .filter_map(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .sum()
}

/// Lists entries, stopping at item `max` (a solid RAR has to decode to skip, so the rest is not
/// read just for totals).
pub(super) fn list(
    api: &'static Api,
    kind: ArchiveKind,
    path: &Path,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let watch = Watch {
        cancel: &AtomicBool::new(false),
        tick: &|_| {},
    };
    shortlist(max, false, decode_legacy, |each| {
        let items: Each<'_> = &mut |found: Found<'_>| {
            if found.kind == FoundKind::Link {
                ControlFlow::Continue(())
            } else {
                each(found)
            }
        };
        scan(api, kind, path, watch, decode_legacy, items)
    })
}

/// Goes through the entries.
pub(super) fn scan(
    api: &'static Api,
    kind: ArchiveKind,
    path: &Path,
    watch: Watch<'_>,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    each: Each<'_>,
) -> Result<(), ArchiveError> {
    let volumes = volumes_for(kind, path);
    let mut reader = Reader::open(api, kind, &volumes, decode_legacy)?;
    let reads_through = reads_through(kind, &volumes);
    let mut index = 0;
    while let Some(header) = reader.next(kind)? {
        (watch.tick)(reader.position.load(Ordering::Relaxed));
        let found = Found {
            index,
            name: &header.name,
            kind: match header.kind {
                EntryType::File => FoundKind::File,
                EntryType::Dir => FoundKind::Folder,
                EntryType::Other => FoundKind::Link,
            },
            size: if header.kind == EntryType::Dir {
                0
            } else {
                header.size
            },
            packed: None,
            modified: header.modified,
            encrypted: header.encrypted,
            crc32: None,
            method: None,
        };
        if each(found).is_break() {
            break;
        }
        if reads_through && !header.encrypted {
            reader.pass_over(watch);
        }
        // Going on would decode what is left of the entry.
        if watch.cancel.load(Ordering::Relaxed) {
            break;
        }
        index += 1;
    }
    Ok(())
}

/// Whether getting to the next entry means decoding this one, whatever is made of it.
fn reads_through(kind: ArchiveKind, volumes: &[PathBuf]) -> bool {
    kind != ArchiveKind::Rar
        || volumes
            .first()
            .is_some_and(|first| rar_sums::is_solid(first))
}

/// Takes entries out with the shared rules; progress is compressed bytes read out of all volumes.
pub(super) fn extract(
    api: &'static Api,
    kind: ArchiveKind,
    archive: &Path,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let volumes = volumes_for(kind, archive);
    let total = size(kind, archive);
    let mut reader = Reader::open(api, kind, &volumes, opts.decode_legacy)?;
    // The DLL passes on a file that doesn't match its checksum without a word.
    let stated = (kind == ArchiveKind::Rar).then(|| rar_sums::read(&volumes));
    let locked = matches!(stated, Some(Stated::Locked));
    let sums = stated.and_then(Stated::sums);
    let known = sums.as_ref().map(|sums| |size, crc| sums.has(size, crc));
    let dest = places.dest;
    let reads_through = reads_through(kind, &volumes);
    let mut summary = ExtractSummary::default();
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    (opts.progress)(progress);
    for index in 0..places.end() {
        // Asked first: going on may decode what is left of an entry.
        if cancelled(opts) {
            summary.cancelled = true;
            return Ok(summary);
        }
        let Some(header) = reader.next(kind)? else {
            break;
        };
        progress.done = reader.position.load(Ordering::Relaxed).min(total);
        (opts.progress)(progress);
        let rel = match places.place(index, &header.name, opts.decode_legacy) {
            Place::At(rel) => rel,
            Place::Skip => {
                if reads_through && !header.encrypted {
                    let tick = |done: u64| {
                        (opts.progress)(ExtractProgress {
                            done: done.min(total),
                            ..progress
                        });
                    };
                    reader.pass_over(Watch {
                        cancel: opts.cancel,
                        tick: &tick,
                    });
                }
                continue;
            }
            Place::Unsafe => {
                summary.skipped_unsafe += 1;
                continue;
            }
        };
        match header.kind {
            EntryType::Dir => {
                dest.make_folder(&rel)?;
                places.date_folder(rel, header.modified);
                summary.dirs += 1;
            }
            EntryType::File => {
                // Of an archive with both kinds of files, only a DLL that knows encryption can say
                // which this is.
                if header.encrypted || (locked && !reader.knows_encryption()) {
                    return Err(ArchiveError::Locked {
                        format: kind.label(),
                    });
                }
                let position = Arc::clone(&reader.position);
                let mut on_bytes = |_: u64| {
                    progress.done = position.load(Ordering::Relaxed).min(total);
                    (opts.progress)(progress);
                };
                let modified = header.modified;
                match &known {
                    Some(known) => {
                        let file = Verified::new(&mut reader, known);
                        dest.write(&rel, file, None, modified, &mut on_bytes, opts)
                    }
                    None => dest.write(&rel, &mut reader, None, modified, &mut on_bytes, opts),
                }?
                .count(&mut summary);
                progress.files = summary.files;
            }
            EntryType::Other => summary.skipped_unsafe += 1,
        }
    }
    places.set_folder_dates();
    summary.cancelled = cancelled(opts);
    if !summary.cancelled {
        // The position stops short of the end (trailing headers are never read).
        progress.done = total;
        (opts.progress)(progress);
    }
    Ok(summary)
}
